//! `quarry [file] [sql …]`: a shell for Quarry databases.

use std::io::{BufRead, IsTerminal, Write};
use std::net::ToSocketAddrs;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use quarry::db::Watch;
use quarry::sql::parse;
use quarry::{Connection, Database, Outcome, Type, Value};
use quarry_server::Server;

const HELP: &str = "\
Usage: quarry [FILE] [SQL ...]
       quarry serve FILE [ADDRESS]

Without a file the database lives in memory. Without SQL, statements are read
from the terminal; each ends with a semicolon.

With serve, programs that speak the PostgreSQL protocol can use the database,
at 127.0.0.1:5433 unless you say otherwise. There are no passwords, so only
addresses of this machine are allowed. FILE can be :memory:.

.tables                list tables and views
.schema [NAME]         show how they were created
.import FILE [TABLE]   turn a CSV file into a table
.export FILE QUERY     write what a query gives as a CSV file
.check                 verify every page, tree and index
.timer on|off          show how long statements take
.quit                  leave";

struct Shell {
    connection: Connection,
    timer: bool,
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    if matches!(args.peek().map(String::as_str), Some("-h" | "--help")) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.peek().is_some_and(|arg| arg == "serve") {
        args.next();
        let Some(path) = args.next() else {
            eprintln!("say which file to serve, or :memory:");
            return ExitCode::FAILURE;
        };
        return serve(open(Some(path)), args.next().as_deref().unwrap_or("127.0.0.1:5433"));
    }
    let database = open(args.next());
    let mut shell = Shell { connection: database.connect(), timer: false };
    let mut given = args.peekable();
    if given.peek().is_some() {
        let all_ran = given.all(|sql| shell.run(&sql));
        return if all_ran { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let interactive = std::io::stdin().is_terminal();
    let ok = shell.read(interactive);
    if ok || interactive { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn open(path: Option<String>) -> Database {
    match path {
        Some(path) if path != ":memory:" => Database::open(&path).unwrap_or_else(|error| {
            eprintln!("{path}: {}", error.render(""));
            std::process::exit(1)
        }),
        _ => Database::in_memory(),
    }
}

fn serve(database: Database, address: &str) -> ExitCode {
    let listening = address.to_socket_addrs().and_then(|found| {
        let found: Vec<_> = found.collect();
        if !found.iter().all(|address| address.ip().is_loopback()) {
            let message = "only addresses of this machine are allowed, as there are no passwords";
            return Err(std::io::Error::other(message));
        }
        Server::new(database).listen(&found)
    });
    match listening {
        Ok((address, serve)) => {
            let (host, port) = (address.ip(), address.port());
            println!("Listening. Connect with: psql -h {host} -p {port}");
            serve();
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{address}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Whether the text ends in the middle of a trigger, whose statements end with
/// a semicolon too.
fn in_trigger(sql: &str) -> bool {
    let words = sql.to_lowercase().replace(';', " ; ");
    let words: Vec<_> = words.split_whitespace().collect();
    let begins = words.windows(2).rposition(|pair| pair == ["create", "trigger"]);
    begins.is_some_and(|at| !words[at..].windows(3).any(|end| end == [";", "end", ";"]))
}

impl Shell {
    /// Reads statements until the input ends. From a script, stops at the first
    /// error.
    fn read(&mut self, interactive: bool) -> bool {
        if interactive {
            println!("Quarry {}. Type .help for help.", env!("CARGO_PKG_VERSION"));
        }
        let mut sql = String::new();
        let mut lines = std::io::stdin().lock().lines();
        loop {
            if interactive {
                let open = if self.connection.in_transaction() { "*" } else { "" };
                print!(
                    "{}",
                    if sql.is_empty() { format!("quarry{open}> ") } else { "   ...> ".into() }
                );
                let _ = std::io::stdout().flush();
            }
            let Some(Ok(line)) = lines.next() else {
                return sql.trim().is_empty() || self.run(&sql);
            };
            if sql.is_empty() && line.starts_with('.') {
                if line.trim() == ".quit" {
                    return true;
                }
                self.command(line.trim());
                continue;
            }
            sql.push_str(&line);
            sql.push('\n');
            if sql.trim().is_empty() {
                sql.clear();
            } else if line.trim_end().ends_with(';') && !in_trigger(&sql) {
                let ok = self.run(&std::mem::take(&mut sql));
                if !ok && !interactive {
                    return false;
                }
            }
        }
    }

    fn command(&mut self, line: &str) {
        let (name, arg) = line.split_once(' ').unwrap_or((line, ""));
        match (name, arg.trim()) {
            (".tables", _) => drop(self.run("SELECT name, kind, columns FROM quarry_tables")),
            (".schema", "") => drop(self.run("SELECT sql FROM quarry_tables")),
            (".schema", table) => {
                let name = Value::text(table).to_sql();
                self.run(&format!("SELECT sql FROM quarry_tables WHERE name = {name}"));
            }
            (".import", arg) => self.import(arg),
            (".export", arg) => self.export(arg),
            (".check", _) => match self.connection.database().check() {
                Ok(rows) => println!("All {rows} rows and every page are in order."),
                Err(error) => eprintln!("{}", error.render("")),
            },
            (".timer", "on") => self.timer = true,
            (".timer", "off") => self.timer = false,
            (".help", _) => println!("{HELP}"),
            _ => eprintln!("There is no {line}. Type .help for help."),
        }
    }

    fn import(&mut self, arg: &str) {
        // A path may hold spaces, the name of a table does not.
        let (path, table) = match arg.rsplit_once(' ') {
            Some((path, table)) if !Path::new(arg).exists() => (path, Some(table)),
            _ => (arg, None),
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => return eprintln!("{path}: {error}"),
        };
        let table = match table {
            Some(table) => Ok(table.to_owned()),
            None => quarry_csv::table_name(&mut self.connection, path),
        };
        match table.and_then(|table| quarry_csv::load(&mut self.connection, &table, &text)) {
            Ok(quarry_csv::Import { table, rows: 1, .. }) => println!("1 row is now in {table}"),
            Ok(import) => println!("{} rows are now in {}", import.rows, import.table),
            Err(error) => eprintln!("{path}: {}", error.render("")),
        }
    }

    fn export(&mut self, arg: &str) {
        let Some((path, sql)) = arg.split_once(' ') else {
            return eprintln!("Say what to write: .export FILE SELECT ...");
        };
        match self.connection.execute(sql) {
            Ok(outcomes) => match outcomes.last() {
                Some(Outcome::Rows { fields, rows }) => {
                    match std::fs::write(path, quarry_csv::write(fields, rows)) {
                        Ok(()) => println!("{} rows are now in {path}", rows.len()),
                        Err(error) => eprintln!("{path}: {error}"),
                    }
                }
                _ => eprintln!("That gives no rows."),
            },
            Err(error) => eprintln!("{}", error.render(sql)),
        }
    }

    fn run(&mut self, sql: &str) -> bool {
        let start = Instant::now();
        let clock = || start.elapsed().as_secs_f64() * 1000.0;
        let mut run = || {
            for (statement, _) in parse(sql)? {
                let before = clock();
                // Only EXPLAIN ANALYZE needs measurements.
                let explains = matches!(statement, quarry::sql::ast::Statement::Explain { .. });
                let watch = Watch { clock: explains.then_some(&clock), trace: 0 };
                let (outcome, _) = self.connection.run(&statement, &[], watch)?;
                show(&outcome);
                if self.timer {
                    println!("{:.3} ms", clock() - before);
                }
            }
            Ok(())
        };
        let result: quarry::Result<()> = run();
        if let Err(error) = &result {
            eprintln!("{}", error.render(sql));
        }
        result.is_ok()
    }
}

fn show(outcome: &Outcome) {
    match outcome {
        Outcome::Done(message) => println!("{message}"),
        Outcome::Changed(count) => {
            println!("{count} row{} changed", if *count == 1 { "" } else { "s" });
        }
        Outcome::Rows { fields, rows } => {
            let cell = |value: &Value| match value {
                Value::Null => "NULL".to_owned(),
                other => other.to_string(),
            };
            let cells: Vec<Vec<String>> =
                rows.iter().map(|row| row.iter().map(cell).collect()).collect();
            // A plan is already laid out.
            if matches!(&fields[..], [only] if only.name == "plan") {
                cells.iter().for_each(|row| println!("{}", row[0]));
                return;
            }
            let width = |i: usize| {
                let widest = cells.iter().map(|row| row[i].chars().count()).max();
                widest.unwrap_or(0).max(fields[i].name.chars().count())
            };
            let widths: Vec<_> = (0..fields.len()).map(width).collect();
            let line = |cells: &mut dyn Iterator<Item = String>| {
                println!("{}", cells.collect::<Vec<_>>().join("  ").trim_end());
            };
            line(&mut fields.iter().zip(&widths).map(|(f, w)| format!("{:<w$}", f.name)));
            line(&mut widths.iter().map(|w| "─".repeat(*w)));
            for row in &cells {
                line(&mut row.iter().zip(&widths).zip(fields).map(|((cell, w), field)| {
                    if matches!(field.ty, Some(Type::Integer | Type::Real | Type::Decimal)) {
                        format!("{cell:>w$}")
                    } else {
                        format!("{cell:<w$}")
                    }
                }));
            }
            println!("({} row{})", rows.len(), if rows.len() == 1 { "" } else { "s" });
        }
    }
}
