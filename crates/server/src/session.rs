//! What one client asks for, and what it gets.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::Ordering;
use std::time::Duration;

use quarry::db::Watch;
use quarry::sql::ast::{ObjectKind, Statement};
use quarry::sql::parse;
use quarry::{Connection, Error, ErrorKind, Field, Outcome, Prepared, Result, Row, Type, Value};

use crate::copy::{self, Copy, Receiver};
use crate::courtesy::{Courtesy, courtesy};
use crate::types::{TEXT_FORMAT, oid, read, type_of, write};
use crate::wire::{Fields, Out, read_message};

/// How long a change waits for another client to finish its own.
const PATIENCE: Duration = Duration::from_secs(5);
/// Answers are sent once this much has gathered.
const ENOUGH: usize = 64 << 10;

struct Stored {
    /// None if there was nothing but a comment.
    prepared: Option<Prepared>,
    /// What to report instead of running it.
    ignore: Option<&'static str>,
    /// A `COPY`, which is not for the engine.
    copy: Option<Copy>,
    /// The types that the client named, by number.
    sent: Vec<i32>,
    wanted: Vec<Option<Type>>,
    fields: Option<Vec<Field>>,
}

/// A statement with its values, ready to run.
struct Portal {
    statement: String,
    values: Vec<Value>,
    formats: Vec<i16>,
    /// The rows that nobody has fetched yet, once it has run.
    rest: Option<std::vec::IntoIter<Row>>,
}

pub struct Session {
    connection: Connection,
    out: Out,
    statements: HashMap<String, Stored>,
    portals: HashMap<String, Portal>,
    /// The rows of a `COPY` that is under way.
    receiver: Option<Receiver>,
}

fn unknown(what: &str, name: &str) -> Error {
    Error::new(ErrorKind::Name, format!("there is no {what} '{name}'"))
}

fn malformed(error: io::Error) -> Error {
    Error::new(ErrorKind::Syntax, error.to_string())
}

impl Session {
    pub fn new(mut connection: Connection) -> Self {
        connection.patience = PATIENCE;
        let out = Out::default();
        Self {
            connection,
            out,
            statements: HashMap::new(),
            portals: HashMap::new(),
            receiver: None,
        }
    }

    pub fn serve(
        &mut self,
        input: &mut impl Read,
        output: &mut impl Write,
        (number, secret): (i32, i32),
    ) -> io::Result<()> {
        self.out.message(b'R', |m| m.i32(0));
        let version = concat!("16.0 (Quarry ", env!("CARGO_PKG_VERSION"), ")");
        for (name, value) in [
            ("server_version", version),
            ("server_encoding", "UTF8"),
            ("client_encoding", "UTF8"),
            ("DateStyle", "ISO, YMD"),
            ("TimeZone", "UTC"),
            ("integer_datetimes", "on"),
            ("standard_conforming_strings", "on"),
        ] {
            self.out.message(b'S', |m| {
                m.text(name);
                m.text(value);
            });
        }
        self.out.message(b'K', |m| {
            m.i32(number);
            m.i32(secret);
        });
        self.ready();
        self.send(output)?;
        // After an error in a batch, the rest of the batch is passed over.
        let mut skip = false;
        // Whether the COPY under way came as a simple query.
        let mut plain = false;
        while let Some((letter, body)) = read_message(input)? {
            if self.receiver.is_some() {
                match self.receive(letter, &body) {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(error) => {
                        self.report(&error, "");
                        skip = !plain;
                    }
                }
                if plain {
                    self.ready();
                }
                self.send(output)?;
                continue;
            }
            match letter {
                b'X' => return Ok(()),
                b'S' => {
                    skip = false;
                    self.ready();
                }
                b'H' => {}
                _ if skip => continue,
                b'Q' => {
                    self.connection.interrupt.store(false, Ordering::Relaxed);
                    let sql = Fields(&body).text()?;
                    if let Err(error) = self.simple(sql, output)? {
                        self.report(&error, sql);
                    }
                    plain = self.receiver.is_some();
                    if !plain {
                        self.ready();
                    }
                }
                _ => {
                    if let Err(error) = self.extended(letter, &body, output)? {
                        let sql = match letter {
                            b'P' => Fields(&body).text().and_then(|_| {
                                let mut fields = Fields(&body);
                                fields.text()?;
                                fields.text()
                            }),
                            _ => Ok(""),
                        };
                        self.report(&error, sql.unwrap_or_default());
                        skip = true;
                    }
                    if self.receiver.is_some() {
                        plain = false;
                    } else if self.out.0.len() < ENOUGH {
                        continue;
                    }
                }
            }
            self.send(output)?;
        }
        Ok(())
    }

    fn send(&mut self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.out.0)?;
        self.out.0.clear();
        output.flush()
    }

    fn ready(&mut self) {
        let state = if self.connection.in_transaction() {
            b'T'
        } else {
            // They do not outlive their transaction.
            self.portals.clear();
            b'I'
        };
        self.out.message(b'Z', |m| m.0.push(state));
    }

    /// Takes a message in the middle of a `COPY`, and says whether it was the
    /// last one.
    fn receive(&mut self, letter: u8, body: &[u8]) -> Result<bool> {
        let Some(mut receiver) = self.receiver.take() else { return Ok(true) };
        let error = match letter {
            b'd' => match receiver.take(&mut self.connection, body) {
                Ok(()) => {
                    self.receiver = Some(receiver);
                    return Ok(false);
                }
                Err(error) => error,
            },
            b'c' => {
                let count = receiver.finish(&mut self.connection)?;
                self.complete(&format!("COPY {count}"));
                return Ok(true);
            }
            // Some clients send these too early.
            b'H' | b'S' => {
                self.receiver = Some(receiver);
                return Ok(false);
            }
            b'f' => {
                let reason = Fields(body).text().unwrap_or("no reason was given");
                let message = format!("the client ended COPY: {reason}");
                Error::new(ErrorKind::Interrupted, message)
            }
            _ => Error::new(ErrorKind::Unsupported, "this message does not belong in a COPY"),
        };
        receiver.undo(&mut self.connection);
        Err(error)
    }

    /// Runs a `COPY`, or only begins it if the rows come from the client.
    fn copy(&mut self, copy: &Copy, output: &mut impl Write) -> io::Result<Result<()>> {
        if copy.incoming {
            let receiver = copy.receive(&mut self.connection, &mut self.out);
            return Ok(receiver
                .map(|receiver| self.receiver = Some(receiver))
                .map_err(Error::anywhere));
        }
        let sent = copy.send(&mut self.connection, &mut self.out, |out| {
            if out.0.len() >= ENOUGH {
                output.write_all(&out.0)?;
                out.0.clear();
            }
            Ok(())
        })?;
        Ok(sent.map(|count| self.complete(&format!("COPY {count}"))).map_err(Error::anywhere))
    }

    /// Runs a text with any number of statements.
    fn simple(&mut self, sql: &str, output: &mut impl Write) -> io::Result<Result<()>> {
        match copy::parse(sql) {
            Ok(Some(copy)) => return self.copy(&copy, output),
            Ok(None) => {}
            Err(error) => return Ok(Err(error)),
        }
        let courtesy = courtesy(sql);
        let sql = match &courtesy {
            Some(Courtesy::Ignore(tag)) => {
                self.complete(tag);
                return Ok(Ok(()));
            }
            Some(Courtesy::Instead(other)) => other,
            None => sql,
        };
        match self.connection.run_again(sql) {
            Ok(Some(outcome)) => {
                let word = sql.trim_ascii_start()[..6].to_uppercase();
                let count = match outcome {
                    Outcome::Rows { fields, rows } => {
                        self.write_rows(&fields, &rows, output)?;
                        rows.len() as u64
                    }
                    Outcome::Changed(count) => count,
                    Outcome::Done(_) => 0,
                };
                self.complete(&format!("{word} {count}"));
                return Ok(Ok(()));
            }
            Ok(None) => {}
            Err(error) => return Ok(Err(error)),
        }
        let statements = match parse(sql) {
            Ok(statements) => statements,
            Err(error) => return Ok(Err(error)),
        };
        if statements.is_empty() {
            self.out.message(b'I', |_| {});
        }
        // Several statements in one message succeed or fail together.
        let together = statements.len() > 1
            && !self.connection.in_transaction()
            && statements.iter().all(|(s, _)| !stands_alone(s));
        if together && let Err(error) = self.run(&Statement::Begin { immediate: false }, &[]) {
            return Ok(Err(error));
        }
        for (statement, _) in &statements {
            match self.run(statement, &[]) {
                Ok(Outcome::Rows { fields, rows }) => {
                    self.write_rows(&fields, &rows, output)?;
                    self.complete(&tag(statement, rows.len() as u64));
                }
                Ok(Outcome::Changed(count)) => self.complete(&tag(statement, count)),
                Ok(Outcome::Done(_)) => self.complete(&tag(statement, 0)),
                Err(error) => {
                    if together {
                        // The first error is the one worth telling.
                        let _ = self.run(&Statement::Rollback { to: None }, &[]);
                    }
                    return Ok(Err(error));
                }
            }
        }
        if together {
            return Ok(self.run(&Statement::Commit, &[]).map(drop));
        }
        Ok(Ok(()))
    }

    fn write_rows(
        &mut self,
        fields: &[Field],
        rows: &[Row],
        output: &mut impl Write,
    ) -> io::Result<()> {
        self.describe_rows(fields, &[]);
        for row in rows {
            self.write_row(row, fields, &[]);
            if self.out.0.len() >= ENOUGH {
                self.send(output)?;
            }
        }
        Ok(())
    }

    fn run(&mut self, statement: &Statement, values: &[Value]) -> Result<Outcome> {
        Ok(self.connection.run(statement, values, Watch::default())?.0)
    }

    /// The steps of the extended protocol, which most drivers use: read a
    /// statement, give it values, run it.
    fn extended(
        &mut self,
        letter: u8,
        body: &[u8],
        output: &mut impl Write,
    ) -> io::Result<Result<()>> {
        if letter == b'E'
            && let Ok(name) = Fields(body).text()
            && let Some(portal) = self.portals.get(name)
            && let Some(statement) = self.statements.get(&portal.statement)
            && let Some(copy) = statement.copy.clone()
        {
            self.connection.interrupt.store(false, Ordering::Relaxed);
            return self.copy(&copy, output);
        }
        Ok(self.step(letter, body))
    }

    fn step(&mut self, letter: u8, body: &[u8]) -> Result<()> {
        let mut fields = Fields(body);
        match letter {
            b'P' => self.parse(&mut fields),
            b'B' => self.bind(&mut fields),
            b'D' => {
                let kind = fields.byte().map_err(malformed)?;
                self.describe(kind, fields.text().map_err(malformed)?)
            }
            b'E' => {
                let name = fields.text().map_err(malformed)?;
                self.execute(name, fields.i32().map_err(malformed)?)
            }
            b'C' => {
                let kind = fields.byte().map_err(malformed)?;
                let name = fields.text().map_err(malformed)?;
                if kind == b'S' {
                    self.statements.remove(name);
                } else {
                    self.portals.remove(name);
                }
                self.out.message(b'3', |_| {});
                Ok(())
            }
            // The rest of a COPY that was refused.
            b'd' | b'c' | b'f' => Ok(()),
            _ => Err(Error::new(ErrorKind::Unsupported, "this message is not supported")),
        }
    }

    fn parse(&mut self, fields: &mut Fields) -> Result<()> {
        let name = fields.text().map_err(malformed)?;
        let sql = fields.text().map_err(malformed)?;
        let sent = fields.list(Fields::i32).map_err(malformed)?;
        if !name.is_empty() && self.statements.contains_key(name) {
            let message = format!("there is a statement '{name}' already");
            return Err(Error::new(ErrorKind::Name, message));
        }
        let mut statement = Stored {
            prepared: None,
            ignore: None,
            copy: None,
            sent,
            wanted: Vec::new(),
            fields: None,
        };
        let courtesy = courtesy(sql);
        let sql = match &courtesy {
            Some(Courtesy::Ignore(tag)) => {
                statement.ignore = Some(tag);
                ""
            }
            Some(Courtesy::Instead(other)) => other,
            None => sql,
        };
        statement.copy = copy::parse(sql)?;
        if statement.copy.is_none() && !parse(sql)?.is_empty() {
            let prepared = self.connection.prepare(sql)?;
            let named: Vec<_> =
                statement.sent.iter().map(|sent| type_of(*sent)).collect::<Result<_>>()?;
            let description = self.connection.describe_for(&prepared, &named)?;
            statement.wanted = description.params;
            statement.fields = description.fields;
            statement.prepared = Some(prepared);
        }
        // The client may know of more parameters than the statement uses.
        let count = statement.wanted.len().max(statement.sent.len());
        statement.wanted.resize(count, None);
        for (wanted, sent) in statement.wanted.iter_mut().zip(&statement.sent) {
            *wanted = wanted.or(type_of(*sent)?);
        }
        self.statements.insert(name.into(), statement);
        self.out.message(b'1', |_| {});
        Ok(())
    }

    fn bind(&mut self, fields: &mut Fields) -> Result<()> {
        let portal = fields.text().map_err(malformed)?;
        let name = fields.text().map_err(malformed)?;
        let statement = self.statements.get(name).ok_or_else(|| unknown("statement", name))?;
        let formats = fields.list(Fields::i16).map_err(malformed)?;
        let sent = fields.list(Fields::value).map_err(malformed)?;
        if sent.len() != statement.wanted.len() {
            let (found, wanted) = (sent.len(), statement.wanted.len());
            let message = format!("the statement has {wanted} parameters, and {found} came");
            return Err(Error::new(ErrorKind::Type, message));
        }
        let values = sent.iter().enumerate().map(|(i, bytes)| match bytes {
            None => Ok(Value::Null),
            Some(bytes) => {
                let named = statement.sent.get(i).copied().unwrap_or(0);
                read(bytes, format_of(&formats, i), named, statement.wanted[i])
            }
        });
        let bound = Portal {
            statement: name.into(),
            values: values.collect::<Result<_>>()?,
            formats: fields.list(Fields::i16).map_err(malformed)?,
            rest: None,
        };
        self.portals.insert(portal.into(), bound);
        self.out.message(b'2', |_| {});
        Ok(())
    }

    fn describe(&mut self, kind: u8, name: &str) -> Result<()> {
        let (name, formats) = if kind == b'S' {
            (name, Vec::new())
        } else {
            let portal = self.portals.get(name).ok_or_else(|| unknown("portal", name))?;
            (&*portal.statement, portal.formats.clone())
        };
        let statement = self.statements.get(name).ok_or_else(|| unknown("statement", name))?;
        if kind == b'S' {
            self.out.message(b't', |m| {
                m.i16(statement.wanted.len() as i16);
                statement.wanted.iter().for_each(|ty| m.i32(oid(*ty).0));
            });
        }
        match statement.fields.clone() {
            Some(fields) => self.describe_rows(&fields, &formats),
            None => self.out.message(b'n', |_| {}),
        }
        Ok(())
    }

    /// Runs a portal, or goes on with one. `most` limits the rows, and 0 means
    /// all of them.
    fn execute(&mut self, name: &str, most: i32) -> Result<()> {
        let portal = self.portals.get_mut(name).ok_or_else(|| unknown("portal", name))?;
        let statement = self
            .statements
            .get_mut(&portal.statement)
            .ok_or_else(|| unknown("statement", &portal.statement))?;
        if let Some(tag) = statement.ignore {
            self.complete(tag);
            return Ok(());
        }
        let Some(prepared) = &mut statement.prepared else {
            self.out.message(b'I', |_| {});
            return Ok(());
        };
        let fields = statement.fields.clone().unwrap_or_default();
        let formats = portal.formats.clone();
        let mut rest = match portal.rest.take() {
            Some(rest) => rest,
            None => {
                self.connection.interrupt.store(false, Ordering::Relaxed);
                match self.connection.run_prepared(prepared, &portal.values)? {
                    Outcome::Rows { rows, .. } => rows.into_iter(),
                    Outcome::Changed(count) => {
                        let tag = tag(prepared.statement(), count);
                        self.complete(&tag);
                        return Ok(());
                    }
                    Outcome::Done(_) => {
                        let tag = tag(prepared.statement(), 0);
                        self.complete(&tag);
                        return Ok(());
                    }
                }
            }
        };
        let most = usize::try_from(most).ok().filter(|n| *n > 0).unwrap_or(usize::MAX);
        let mut count = 0;
        for row in rest.by_ref().take(most) {
            self.write_row(&row, &fields, &formats);
            count += 1;
        }
        if rest.len() > 0 {
            self.out.message(b's', |_| {});
            self.portals.get_mut(name).expect("it was there").rest = Some(rest);
            return Ok(());
        }
        let statement = &self.portals[name].statement;
        let prepared = self.statements[statement].prepared.as_ref().expect("it just ran");
        let tag = tag(prepared.statement(), count);
        self.portals.get_mut(name).expect("it was there").rest = Some(rest);
        self.complete(&tag);
        Ok(())
    }

    fn describe_rows(&mut self, fields: &[Field], formats: &[i16]) {
        self.out.message(b'T', |m| {
            m.i16(fields.len() as i16);
            for (i, field) in fields.iter().enumerate() {
                let (oid, size) = oid(field.ty);
                m.text(&field.name);
                // It belongs to no table that the client could look up.
                m.i32(0);
                m.i16(0);
                m.i32(oid);
                m.i16(size);
                m.i32(-1);
                m.i16(format_of(formats, i));
            }
        });
    }

    fn write_row(&mut self, row: &[Value], fields: &[Field], formats: &[i16]) {
        self.out.message(b'D', |m| {
            m.i16(row.len() as i16);
            for (i, value) in row.iter().enumerate() {
                // A column without a type was announced as a text.
                let ty = fields.get(i).and_then(|f| f.ty).or(Some(Type::Text));
                write(m, value, ty, format_of(formats, i));
            }
        });
    }

    fn complete(&mut self, tag: &str) {
        self.out.message(b'C', |m| m.text(tag));
    }

    fn report(&mut self, error: &Error, sql: &str) {
        self.out.message(b'E', |m| {
            let mut field = |letter, text: &str| {
                m.0.push(letter);
                m.text(text);
            };
            field(b'S', "ERROR");
            field(b'V', "ERROR");
            field(b'C', code(error));
            field(b'M', error.message());
            if let Some(hint) = error.hint_text() {
                field(b'H', hint);
            } else if sql.contains("pg_catalog") {
                field(b'H', "only the most common tables of PostgreSQL's catalog are there");
            }
            if let Some(before) = error.span().and_then(|span| sql.get(..span.start)) {
                // Counted in characters, from 1.
                field(b'P', &(before.chars().count() + 1).to_string());
            }
            m.0.push(0);
        });
    }
}

pub fn write_error(out: &mut Out, severity: &str, code: &str, message: &str) {
    out.message(b'E', |m| {
        for (letter, text) in [(b'S', severity), (b'C', code), (b'M', message)] {
            m.0.push(letter);
            m.text(text);
        }
        m.0.push(0);
    });
}

/// One format stands for all, and none means text.
fn format_of(formats: &[i16], i: usize) -> i16 {
    match formats {
        [] => TEXT_FORMAT,
        [all] => *all,
        each => each.get(i).copied().unwrap_or(TEXT_FORMAT),
    }
}

/// Statements that begin or end a transaction, or cannot be in one.
fn stands_alone(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Begin { .. }
            | Statement::Commit
            | Statement::Rollback { .. }
            | Statement::Savepoint(_)
            | Statement::Release(_)
            | Statement::Checkpoint
            | Statement::Vacuum
    )
}

/// What is said when a statement is done. Drivers read the number of rows from
/// it.
fn tag(statement: &Statement, count: u64) -> String {
    match statement {
        Statement::Query(_) => format!("SELECT {count}"),
        Statement::Insert(_) => format!("INSERT 0 {count}"),
        Statement::Update(_) => format!("UPDATE {count}"),
        Statement::Delete(_) => format!("DELETE {count}"),
        Statement::Merge(_) => format!("MERGE {count}"),
        other => match other {
            Statement::CreateTable(_) | Statement::CreateTableAs { .. } => "CREATE TABLE",
            Statement::CreateIndex(_) => "CREATE INDEX",
            Statement::CreateView(_) => "CREATE VIEW",
            Statement::CreateTrigger(_) => "CREATE TRIGGER",
            Statement::Drop { kind: ObjectKind::Table, .. } => "DROP TABLE",
            Statement::Drop { kind: ObjectKind::Index, .. } => "DROP INDEX",
            Statement::Drop { kind: ObjectKind::View, .. } => "DROP VIEW",
            Statement::Drop { kind: ObjectKind::Trigger, .. } => "DROP TRIGGER",
            Statement::AlterTable { .. } => "ALTER TABLE",
            Statement::Analyze(_) => "ANALYZE",
            Statement::Explain { .. } => "EXPLAIN",
            Statement::Suggest(_) => "SUGGEST",
            Statement::Begin { .. } => "BEGIN",
            Statement::Commit => "COMMIT",
            Statement::Rollback { .. } => "ROLLBACK",
            Statement::Savepoint(_) => "SAVEPOINT",
            Statement::Release(_) => "RELEASE",
            Statement::Checkpoint => "CHECKPOINT",
            _ => "VACUUM",
        }
        .into(),
    }
}

/// The number that PostgreSQL has for a mistake. Programs decide by it what to
/// do, such as to try again.
fn code(error: &Error) -> &'static str {
    let message = error.message();
    let says = |part: &str| message.contains(part);
    match error.kind() {
        ErrorKind::Syntax => "42601",
        ErrorKind::Name if says("no table") => "42P01",
        ErrorKind::Name if says("no function") => "42883",
        ErrorKind::Name if says("no statement") => "26000",
        ErrorKind::Name if says("no portal") => "34000",
        ErrorKind::Name if says("already") => "42710",
        ErrorKind::Name => "42703",
        ErrorKind::Type => "42804",
        ErrorKind::Constraint if says("must be unique") => "23505",
        ErrorKind::Constraint if says("cannot be NULL") => "23502",
        ErrorKind::Constraint if says("CHECK") => "23514",
        ErrorKind::Constraint => "23503",
        ErrorKind::Transaction => "25000",
        ErrorKind::Busy => "55P03",
        ErrorKind::Conflict => "40001",
        ErrorKind::Io => "58030",
        ErrorKind::Corrupt => "XX001",
        ErrorKind::Runtime if says("division by zero") => "22012",
        ErrorKind::Runtime => "22000",
        ErrorKind::Interrupted => "57014",
        ErrorKind::Unsupported => "0A000",
    }
}
