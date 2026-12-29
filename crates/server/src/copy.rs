//! `COPY`: many rows at once, as a stream of lines.
//!
//! <https://www.postgresql.org/docs/current/sql-copy.html>

use std::borrow::Cow;
use std::iter::Peekable;
use std::vec::IntoIter;

use quarry::db::Watch;
use quarry::sql::ast::Ident;
use quarry::sql::lexer::{Token, TokenKind, tokenize};
use quarry::{Connection, Error, ErrorKind, Outcome, Prepared, Result, Row, Type, Value};

use crate::types::{BINARY_FORMAT, TEXT_FORMAT, read, write};
use crate::wire::{Fields, Out};

/// A line that is longer probably has a quotation mark that is never closed.
const LONGEST: usize = 64 << 20;

const SIGNATURE: &[u8] = b"PGCOPY\n\xff\r\n\0";

/// How many rows are added at a time.
const TOGETHER: usize = 1000;

/// What to undo if a row is refused in the middle of a transaction.
const MARK: &str = "\"the start of COPY\"";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Format {
    Text,
    Csv,
    Binary,
}

#[derive(Clone, Debug)]
struct Options {
    format: Format,
    delimiter: u8,
    null: String,
    quote: u8,
    escape: u8,
    header: bool,
    /// The names in the header must be those of the columns.
    matching: bool,
}

/// A `COPY` statement.
#[derive(Clone, Debug)]
pub struct Copy {
    /// A table, or a query in parentheses.
    source: String,
    /// The name of the table alone.
    table: Option<String>,
    columns: Option<Vec<String>>,
    pub incoming: bool,
    options: Options,
}

fn syntax(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Syntax, message)
}

struct Words<'a>(Peekable<IntoIter<Token<'a>>>);

impl<'a> Words<'a> {
    fn next(&mut self) -> Token<'a> {
        self.0.next_if(|t| t.kind != TokenKind::End).unwrap_or(Token {
            kind: TokenKind::End,
            text: "".into(),
            span: self.0.peek().map_or(quarry::error::Span::new(0, 0), |t| t.span),
        })
    }

    fn word(&mut self, word: &str) -> bool {
        let is = |t: &Token<'_>| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(word);
        self.0.next_if(is).is_some()
    }

    fn symbol(&mut self, symbol: &'static str) -> bool {
        self.0.next_if(|t| t.kind == TokenKind::Symbol(symbol)).is_some()
    }

    fn expect(&mut self, symbol: &'static str) -> Result<()> {
        if self.symbol(symbol) {
            return Ok(());
        }
        let token = self.next();
        Err(syntax(format!("expected '{symbol}' in this COPY")).at(token.span))
    }

    fn name(&mut self) -> Result<String> {
        let token = self.next();
        match token.kind {
            TokenKind::Word => Ok(token.text.to_lowercase()),
            TokenKind::Quoted => Ok(token.text.into_owned()),
            _ => Err(syntax("expected a name in this COPY").at(token.span)),
        }
    }

    fn text(&mut self) -> Result<String> {
        let token = self.next();
        match token.kind {
            TokenKind::Text => Ok(token.text.into_owned()),
            _ => Err(syntax("expected a text in quotes in this COPY").at(token.span)),
        }
    }

    /// A single character that can stand between others.
    fn mark(&mut self) -> Result<u8> {
        let span = self.0.peek().map(|t| t.span);
        match self.text()?.as_bytes() {
            [mark] if mark.is_ascii() && !matches!(mark, b'\n' | b'\r' | b'\\' | b'.') => Ok(*mark),
            [b'\\'] => Ok(b'\\'),
            _ => {
                let error = syntax("COPY needs a single ASCII character here");
                Err(span.map_or(error.clone(), |span| error.at(span)))
            }
        }
    }

    /// Whether an option is on. Its name alone turns it on.
    fn on(&mut self) -> bool {
        if self.word("false") || self.word("off") {
            return false;
        }
        let _ = self.word("true") || self.word("on");
        true
    }
}

/// Reads a statement, or gives none if it is not a `COPY`.
pub fn parse(sql: &str) -> Result<Option<Copy>> {
    let start = sql.trim_start();
    let is_copy = start.get(..4).is_some_and(|word| word.eq_ignore_ascii_case("copy"));
    if !is_copy || !start[4..].starts_with(|c: char| c.is_whitespace() || c == '(' || c == '"') {
        return Ok(None);
    }
    let mut tokens = tokenize(sql)?;
    tokens.retain(|t| t.kind != TokenKind::Comment);
    let mut words = Words(tokens.into_iter().peekable());
    words.next();

    let first = words.0.peek().map_or(0, |t| t.span.start);
    let (source, table, columns);
    if words.symbol("(") {
        let mut depth = 1;
        let mut end = first;
        while depth > 0 {
            let token = words.next();
            match token.kind {
                TokenKind::Symbol("(") => depth += 1,
                TokenKind::Symbol(")") => depth -= 1,
                TokenKind::End => return Err(syntax("this query never ends").at(token.span)),
                _ => {}
            }
            end = token.span.start;
        }
        (source, table, columns) = (sql[first + 1..end].to_string(), None, None);
    } else {
        let mut parts = vec![words.name()?];
        while words.symbol(".") {
            parts.push(words.name()?);
        }
        let mut names = None;
        if words.symbol("(") {
            let list = names.insert(Vec::new());
            loop {
                list.push(words.name()?);
                if !words.symbol(",") {
                    break;
                }
            }
            words.expect(")")?;
        }
        let quoted: Vec<_> = parts.iter().map(|part| ident(part)).collect();
        (source, table, columns) = (quoted.join("."), parts.pop(), names);
    }

    let incoming = words.word("from");
    if !incoming && !words.word("to") {
        return Err(syntax("expected FROM or TO in this COPY").at(words.next().span));
    }
    if incoming && table.is_none() {
        return Err(syntax("COPY can only fill a table"));
    }
    let end = if incoming { "stdin" } else { "stdout" };
    if !words.word(end) {
        let message = format!("COPY works only with {}", end.to_uppercase());
        return Err(Error::new(ErrorKind::Unsupported, message)
            .at(words.next().span)
            .hint("\\copy in psql reads and writes files on your side"));
    }
    let options = options(&mut words)?;
    words.symbol(";");
    let rest = words.next();
    if rest.kind != TokenKind::End {
        return Err(syntax("this does not belong in a COPY").at(rest.span));
    }
    Ok(Some(Copy { source, table, columns, incoming, options }))
}

/// Options come in parentheses, or as a list of words as before PostgreSQL 9.
fn options(words: &mut Words<'_>) -> Result<Options> {
    words.word("with");
    let modern = words.symbol("(");
    let mut format = Format::Text;
    let (mut delimiter, mut null, mut quote, mut escape) = (None, None, None, None);
    let (mut header, mut matching) = (false, false);
    loop {
        let old_end = |t: &Token<'_>| matches!(t.kind, TokenKind::End | TokenKind::Symbol(";"));
        if !modern && words.0.peek().is_none_or(old_end) {
            break;
        }
        let start = words.0.peek().map(|t| t.span);
        let option = words.name()?;
        match &*option {
            "format" if modern => {
                let token = words.next();
                format = match &*token.text.to_lowercase() {
                    "text" => Format::Text,
                    "csv" => Format::Csv,
                    "binary" => Format::Binary,
                    _ => return Err(syntax("COPY knows text, csv and binary").at(token.span)),
                };
            }
            "csv" if !modern => format = Format::Csv,
            "binary" if !modern => format = Format::Binary,
            "header" => {
                matching = words.word("match");
                header = matching || words.on();
            }
            "delimiter" | "null" | "quote" | "escape" => {
                if !modern {
                    words.word("as");
                }
                match &*option {
                    "delimiter" => delimiter = Some(words.mark()?),
                    "null" => null = Some(words.text()?),
                    "quote" => quote = Some(words.mark()?),
                    _ => escape = Some(words.mark()?),
                }
            }
            // Neither changes the result here.
            "freeze" => drop(words.on()),
            "encoding" if start.is_some() => {
                let name = words.text()?.to_lowercase().replace('-', "");
                if !["utf8", "sql_ascii"].contains(&&*name) {
                    let message = "every text in Quarry is UTF-8";
                    return Err(Error::new(ErrorKind::Unsupported, message));
                }
            }
            _ => {
                let message = format!("COPY has no option '{option}' here");
                let error = Error::new(ErrorKind::Unsupported, message);
                return Err(start.map_or(error.clone(), |span| error.at(span)));
            }
        }
        if modern && !words.symbol(",") {
            words.expect(")")?;
            break;
        }
    }
    let csv = format == Format::Csv;
    if !csv && (quote.is_some() || escape.is_some()) {
        return Err(syntax("QUOTE and ESCAPE belong to the csv format"));
    }
    let quote = quote.unwrap_or(b'"');
    let options = Options {
        format,
        delimiter: delimiter.unwrap_or(if csv { b',' } else { b'\t' }),
        null: null.unwrap_or_else(|| if csv { String::new() } else { "\\N".into() }),
        quote,
        escape: escape.unwrap_or(quote),
        header,
        matching,
    };
    let same = csv && options.delimiter == quote;
    if same || options.null.bytes().any(|b| b == options.delimiter || b == b'\n' || b == b'\r') {
        return Err(syntax("the marks of this COPY cannot be told apart"));
    }
    Ok(options)
}

fn ident(name: &str) -> String {
    Ident::new(name).to_string()
}

fn list(names: &[String]) -> String {
    names.iter().map(|name| ident(name)).collect::<Vec<_>>().join(", ")
}

/// Tells the client that lines come next, in one of the two directions.
fn announce(out: &mut Out, letter: u8, options: &Options, columns: usize) {
    let format = if options.format == Format::Binary { BINARY_FORMAT } else { TEXT_FORMAT };
    out.message(letter, |m| {
        m.0.push(format as u8);
        m.i16(columns as i16);
        (0..columns).for_each(|_| m.i16(format));
    });
}

impl Copy {
    /// The columns to fill or to read: all that are not computed, if none are
    /// named.
    fn columns(&self, connection: &mut Connection) -> Result<Vec<String>> {
        if let Some(columns) = &self.columns {
            return Ok(columns.clone());
        }
        // This complains if there is no such table.
        let all = connection.prepare(&format!("SELECT * FROM {}", self.source))?;
        connection.describe_for(&all, &[])?;
        let table = Value::text(self.table.as_deref().unwrap_or_default());
        let sql = "SELECT column_name FROM information_schema.columns \
                   WHERE lower(table_name) = lower($1) AND is_generated = 'NEVER' \
                   ORDER BY ordinal_position";
        let mut columns = connection.prepare(sql)?;
        let rows = connection.run_prepared(&mut columns, &[table])?.rows();
        Ok(rows.iter().map(|row| row[0].to_string()).collect())
    }

    /// Sends the rows of a table or a query. `full` is called when much has
    /// gathered.
    pub fn send(
        &self,
        connection: &mut Connection,
        out: &mut Out,
        mut full: impl FnMut(&mut Out) -> std::io::Result<()>,
    ) -> std::io::Result<Result<u64>> {
        let sql = match self.table {
            None => Ok(self.source.clone()),
            Some(_) => self
                .columns(connection)
                .map(|columns| format!("SELECT {} FROM {}", list(&columns), self.source)),
        };
        let outcome = sql.and_then(|sql| {
            let statement = quarry::sql::parse_one(&sql)?;
            Ok(connection.run(&statement, &[], Watch::default())?.0)
        });
        let (fields, rows) = match outcome {
            Ok(Outcome::Rows { fields, rows }) => (fields, rows),
            Ok(_) => return Ok(Err(syntax("COPY needs a query that gives rows"))),
            Err(error) => return Ok(Err(error)),
        };
        announce(out, b'H', &self.options, fields.len());
        let binary = self.options.format == Format::Binary;
        if binary {
            out.message(b'd', |m| {
                m.0.extend(SIGNATURE);
                m.i32(0);
                m.i32(0);
            });
        } else if self.options.header {
            let names: Row = fields.iter().map(|field| Value::text(&*field.name)).collect();
            out.message(b'd', |m| self.write_line(m, &names, |_| Some(Type::Text)));
        }
        for row in &rows {
            out.message(b'd', |m| {
                if binary {
                    m.i16(row.len() as i16);
                    for (value, field) in row.iter().zip(&fields) {
                        write(m, value, field.ty, BINARY_FORMAT);
                    }
                } else {
                    self.write_line(m, row, |i| fields[i].ty);
                }
            });
            full(out)?;
        }
        if binary {
            out.message(b'd', |m| m.i16(-1));
        }
        out.message(b'c', |_| {});
        Ok(Ok(rows.len() as u64))
    }

    fn write_line(&self, out: &mut Out, row: &Row, ty: impl Fn(usize) -> Option<Type>) {
        let Options { delimiter, null, quote, escape, .. } = &self.options;
        let mut field = Out::default();
        for (i, value) in row.iter().enumerate() {
            if i > 0 {
                out.0.push(*delimiter);
            }
            if value.is_null() {
                out.0.extend(null.as_bytes());
                continue;
            }
            field.0.clear();
            write(&mut field, value, ty(i), TEXT_FORMAT);
            // The length in front is not needed.
            let text = &field.0[4..];
            if self.options.format == Format::Csv {
                let special = |b: &u8| [*delimiter, *quote, b'\n', b'\r'].contains(b);
                if !text.iter().any(special)
                    && text != null.as_bytes()
                    && (text != b"\\." || row.len() > 1)
                {
                    out.0.extend(text);
                    continue;
                }
                out.0.push(*quote);
                for b in text {
                    if b == quote || b == escape {
                        out.0.push(*escape);
                    }
                    out.0.push(*b);
                }
                out.0.push(*quote);
                continue;
            }
            for b in text {
                let letter = match b {
                    b'\n' => b'n',
                    b'\r' => b'r',
                    b'\t' => b't',
                    8 => b'b',
                    11 => b'v',
                    12 => b'f',
                    b if *b == b'\\' || b == delimiter => *b,
                    b => {
                        out.0.push(*b);
                        continue;
                    }
                };
                out.0.extend([b'\\', letter]);
            }
        }
        out.0.push(b'\n');
    }

    /// Gets ready for the rows that the client is about to send.
    pub fn receive(&self, connection: &mut Connection, out: &mut Out) -> Result<Receiver> {
        let columns = self.columns(connection)?;
        let places: Vec<String> = (1..=columns.len()).map(|n| format!("${n}")).collect();
        let (into, places) = (list(&columns), places.join(", "));
        let insert = format!("INSERT INTO {} ({into}) VALUES ({places})", self.source);
        let insert = connection.prepare(&insert)?;
        let types = connection.describe_for(&insert, &[])?.params;
        let nested = connection.in_transaction();
        connection.execute(&if nested { format!("SAVEPOINT {MARK}") } else { "BEGIN".into() })?;
        announce(out, b'G', &self.options, columns.len());
        Ok(Receiver {
            insert,
            types,
            nested,
            state: State {
                header: self.options.header && self.options.format != Format::Binary,
                options: self.options.clone(),
                columns,
                waiting: Vec::new(),
                scanned: 0,
                quoted: false,
                line: 0,
                over: false,
            },
            rows: Vec::new(),
            lines: Vec::new(),
            count: 0,
        })
    }
}

/// Takes the rows that a client sends. All of them are added, or none.
pub struct Receiver {
    insert: Prepared,
    types: Vec<Option<Type>>,
    /// Whether it is part of a transaction that began before.
    nested: bool,
    state: State,
    /// Rows that are added together soon, and the lines that they come from.
    rows: Vec<Row>,
    lines: Vec<u64>,
    count: u64,
}

struct State {
    options: Options,
    columns: Vec<String>,
    /// The next line is the header.
    header: bool,
    /// What came after the last whole line.
    waiting: Vec<u8>,
    /// How much of it was searched for the end of the line.
    scanned: usize,
    /// Whether that search is inside quotation marks.
    quoted: bool,
    line: u64,
    /// The end was marked. What comes after it does not count.
    over: bool,
}

type Cells<'a> = Vec<Option<Cow<'a, [u8]>>>;

impl Receiver {
    /// Adds the rows in the next piece, which may end in the middle of one.
    pub fn take(&mut self, connection: &mut Connection, bytes: &[u8]) -> Result<()> {
        self.state.waiting.extend(bytes);
        self.go(connection, false)?;
        if self.state.waiting.len() > LONGEST {
            return Err(self.state.wrong("this line is too long, or a quotation mark is missing"));
        }
        Ok(())
    }

    /// Ends the transaction and says how many rows were added.
    pub fn finish(mut self, connection: &mut Connection) -> Result<u64> {
        let ended = self.go(connection, true).and_then(|()| {
            let end = if self.nested { format!("RELEASE {MARK}") } else { "COMMIT".into() };
            connection.execute(&end)
        });
        match ended {
            Ok(_) => Ok(self.count),
            Err(error) => {
                self.undo(connection);
                Err(error)
            }
        }
    }

    pub fn undo(self, connection: &mut Connection) {
        let sql = if self.nested {
            format!("ROLLBACK TO {MARK}; RELEASE {MARK}")
        } else {
            "ROLLBACK".into()
        };
        // The error that led here is the one worth telling.
        let _ = connection.execute(&sql);
    }

    fn go(&mut self, connection: &mut Connection, last: bool) -> Result<()> {
        let mut waiting = std::mem::take(&mut self.state.waiting);
        let mut start = 0;
        let mut read = Ok(());
        while !self.state.over {
            match self.state.next(&waiting[start..], last) {
                Ok(Some((cells, length))) => {
                    start += length;
                    let Some(cells) = cells else { continue };
                    match self.state.row(&cells, &self.types) {
                        Ok(row) => self.rows.push(row),
                        Err(error) => read = Err(error),
                    }
                    self.lines.push(self.state.line);
                }
                Ok(None) => break,
                Err(error) => read = Err(error),
            }
            if read.is_err() {
                break;
            }
            if self.rows.len() == TOGETHER {
                self.add(connection)?;
            }
        }
        waiting.drain(..start);
        self.state.waiting = waiting;
        // A mistake in an earlier line comes first.
        if last || read.is_err() {
            self.add(connection)?;
        }
        read
    }

    /// Adds the rows that have gathered.
    fn add(&mut self, connection: &mut Connection) -> Result<()> {
        let mut done = 0;
        let added = connection.insert_all(&mut self.insert, &self.rows, &mut done);
        self.count += added.map_err(|error| match self.lines.get(done) {
            Some(line) => Error::new(error.kind(), format!("line {line}: {}", error.message())),
            None => error,
        })?;
        self.rows.clear();
        self.lines.clear();
        Ok(())
    }
}

impl State {
    /// The values of a line.
    fn row(&self, cells: &Cells<'_>, types: &[Option<Type>]) -> Result<Row> {
        let binary = self.options.format == Format::Binary;
        let mut row = Row::with_capacity(cells.len());
        for (i, (cell, ty)) in cells.iter().zip(types).enumerate() {
            let value = match cell {
                None => Ok(Value::Null),
                Some(bytes) if binary => {
                    // Short numbers do not say so.
                    let short = *ty == Some(Type::Real) && bytes.len() == 4;
                    read(bytes, BINARY_FORMAT, if short { 700 } else { 0 }, *ty)
                }
                Some(bytes) => read(bytes, TEXT_FORMAT, 0, *ty),
            };
            let wrong =
                |error: Error| self.wrong(&format!("{}: {}", self.columns[i], error.message()));
            row.push(value.map_err(wrong)?);
        }
        Ok(row)
    }

    fn wrong(&self, message: &str) -> Error {
        Error::new(ErrorKind::Type, format!("line {}: {message}", self.line))
    }

    /// Takes the next row off the front, if all of it is there, and says how
    /// long it was. It is none if the line held something else.
    fn next<'a>(
        &mut self,
        bytes: &'a [u8],
        last: bool,
    ) -> Result<Option<(Option<Cells<'a>>, usize)>> {
        if self.options.format == Format::Binary {
            return self.next_binary(bytes, last);
        }
        let Some((line, length)) = self.next_line(bytes, last)? else { return Ok(None) };
        self.line += 1;
        if line == b"\\." {
            self.over = true;
            return Ok(Some((None, length)));
        }
        let cells = self.split(line)?;
        let header = std::mem::take(&mut self.header);
        if header && !self.options.matching {
            return Ok(Some((None, length)));
        }
        self.count(cells.len())?;
        if header {
            let same = |(cell, name): (&Option<Cow<'_, [u8]>>, &String)| {
                cell.as_deref().is_some_and(|cell| cell == name.as_bytes())
            };
            if !cells.iter().zip(&self.columns).all(same) {
                return Err(self.wrong("the header does not name the columns of the table"));
            }
            return Ok(Some((None, length)));
        }
        Ok(Some((Some(cells), length)))
    }

    fn count(&self, found: usize) -> Result<()> {
        let wanted = self.columns.len();
        if found == wanted {
            return Ok(());
        }
        Err(self.wrong(&format!("{wanted} values are needed, and {found} came")))
    }

    /// Finds the end of a line, where one inside quotation marks or after a
    /// backslash does not count.
    fn next_line<'a>(&mut self, bytes: &'a [u8], last: bool) -> Result<Option<(&'a [u8], usize)>> {
        let Options { format, quote, escape, .. } = self.options;
        let mut at = self.scanned;
        while let Some(b) = bytes.get(at) {
            let passes = match format {
                Format::Csv if self.quoted => *b == escape && escape != quote,
                Format::Csv => false,
                _ => *b == b'\\',
            };
            if passes {
                if at + 1 == bytes.len() && !last {
                    // The next piece tells what follows.
                    break;
                }
                at += 2;
                continue;
            }
            if format == Format::Csv && *b == quote {
                self.quoted = !self.quoted;
            } else if *b == b'\n' && !self.quoted {
                self.scanned = 0;
                return Ok(Some((self.trimmed(&bytes[..at]), at + 1)));
            }
            at += 1;
        }
        if !last {
            self.scanned = at;
            return Ok(None);
        }
        if bytes.is_empty() {
            return Ok(None);
        }
        if self.quoted && (!self.header || self.options.matching) {
            self.line += 1;
            return Err(self.wrong("a quotation mark is missing"));
        }
        self.scanned = 0;
        Ok(Some((self.trimmed(bytes), bytes.len())))
    }

    /// Removes the end of a line from Windows, if it is one: a backslash before
    /// it makes it part of the text.
    fn trimmed<'a>(&self, line: &'a [u8]) -> &'a [u8] {
        let Some(short) = line.strip_suffix(b"\r") else { return line };
        let backslashes = short.iter().rev().take_while(|b| **b == b'\\').count();
        if self.options.format == Format::Text && backslashes % 2 == 1 { line } else { short }
    }

    fn split<'a>(&self, line: &'a [u8]) -> Result<Cells<'a>> {
        let Options { format, delimiter, null, quote, escape, .. } = &self.options;
        let mut cells = Vec::with_capacity(self.columns.len());
        let mut start = 0;
        loop {
            // Most cells hold nothing special, and are used as they are.
            let special = |b: &u8| match format {
                Format::Csv => b == quote,
                _ => *b == b'\\',
            };
            let rest = &line[start..];
            let end = rest.iter().position(|b| b == delimiter || special(b));
            let end = end.unwrap_or(rest.len());
            let plain = &rest[..end];
            if rest.get(end).is_none_or(|b| b == delimiter) {
                cells.push((plain != null.as_bytes()).then_some(Cow::Borrowed(plain)));
                start += end;
            } else {
                let (cell, length) = if *format == Format::Csv {
                    unquote(rest, *delimiter, *quote, *escape)
                } else {
                    unescape(rest, *delimiter)
                };
                let is_null = *format != Format::Csv && &rest[..length] == null.as_bytes();
                cells.push((!is_null).then_some(Cow::Owned(cell)));
                start += length;
            }
            if start == line.len() {
                return Ok(cells);
            }
            start += 1;
        }
    }

    fn next_binary<'a>(
        &mut self,
        bytes: &'a [u8],
        last: bool,
    ) -> Result<Option<(Option<Cells<'a>>, usize)>> {
        let mut fields = Fields(bytes);
        let whole = if self.line == 0 {
            (|| {
                let known = fields.bytes(SIGNATURE.len())? == SIGNATURE;
                fields.i32()?;
                let extra = usize::try_from(fields.i32()?).unwrap_or(usize::MAX);
                fields.bytes(extra)?;
                Ok::<_, std::io::Error>(known.then_some(None))
            })()
        } else {
            (|| {
                let count = fields.i16()?;
                if count < 0 {
                    self.over = true;
                    return Ok(Some(None));
                }
                let cells = (0..count).map(|_| Ok(fields.value()?.map(Cow::Borrowed)));
                Ok(Some(Some(cells.collect::<std::io::Result<Cells<'a>>>()?)))
            })()
        };
        match whole {
            Ok(Some(cells)) => {
                if let Some(cells) = &cells {
                    self.count(cells.len())?;
                }
                self.line += 1;
                Ok(Some((cells, bytes.len() - fields.0.len())))
            }
            Ok(None) => Err(self.wrong("this is not the binary format of COPY")),
            Err(_) if last => Err(self.wrong("the binary data ends too early")),
            Err(_) => Ok(None),
        }
    }
}

/// Reads a cell of a CSV file with quotation marks, up to the next delimiter.
fn unquote(rest: &[u8], delimiter: u8, quote: u8, escape: u8) -> (Vec<u8>, usize) {
    let mut cell = Vec::new();
    let mut quoted = false;
    let mut at = 0;
    while let Some(b) = rest.get(at) {
        let next = rest.get(at + 1).copied();
        if quoted && *b == escape && next.is_some_and(|n| n == quote || n == escape) {
            cell.extend(next);
            at += 1;
        } else if *b == quote {
            quoted = !quoted;
        } else if *b == delimiter && !quoted {
            break;
        } else {
            cell.push(*b);
        }
        at += 1;
    }
    (cell, at)
}

/// Reads a cell of the text format with backslashes, up to the next delimiter.
fn unescape(rest: &[u8], delimiter: u8) -> (Vec<u8>, usize) {
    let mut cell = Vec::new();
    let mut at = 0;
    while let Some(b) = rest.get(at).filter(|b| **b != delimiter) {
        at += 1;
        if *b != b'\\' {
            cell.push(*b);
            continue;
        }
        // PostgreSQL drops a backslash with nothing behind it too.
        let Some(letter) = rest.get(at) else { break };
        at += 1;
        // Up to three octal digits, or two hexadecimal ones after an x.
        let hex = rest.get(at).is_some_and(u8::is_ascii_hexdigit);
        let mut digits = |mut value: u32, base: u32, most: usize| {
            for _ in 0..most {
                let digit = rest.get(at).and_then(|b| char::from(*b).to_digit(base));
                let Some(digit) = digit else { break };
                value = value * base + digit;
                at += 1;
            }
            value as u8
        };
        cell.push(match letter {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'b' => 8,
            b'f' => 12,
            b'v' => 11,
            b'0'..=b'7' => digits(u32::from(letter - b'0'), 8, 2),
            b'x' if hex => digits(0, 16, 2),
            other => *other,
        });
    }
    (cell, at)
}
