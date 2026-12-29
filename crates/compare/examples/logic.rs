//! Runs SQLite's collection of SQL logic tests, about 7 million queries that
//! agree in SQLite, PostgreSQL, MySQL, SQL Server and Oracle.
//!
//! `cargo run --release -p compare --example logic -- <file or folder>…`
//! shows what differs, by kind. With `--at-most 10` as the first words it fails
//! if more than 10 queries do. `docs/testing.md` says where to get the files.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use quarry::{Database, Value};

/// How many examples to show of each kind of difference.
const EXAMPLES: usize = 3;
const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Report {
    statements: u64,
    queries: u64,
    passed: u64,
    /// By kind: how many there are, and the first few.
    failures: BTreeMap<String, (u64, Vec<String>)>,
}

impl Report {
    fn fail(&mut self, kind: String, example: String) {
        let (count, examples) = self.failures.entry(kind).or_default();
        *count += 1;
        if examples.len() < EXAMPLES {
            examples.push(example);
        }
    }

    fn add(&mut self, other: Self) {
        self.statements += other.statements;
        self.queries += other.queries;
        self.passed += other.passed;
        for (kind, (count, examples)) in other.failures {
            let (total, shown) = self.failures.entry(kind).or_default();
            *total += count;
            shown.extend(examples);
            shown.truncate(EXAMPLES);
        }
    }
}

fn find(path: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            find(&entry?.path(), files)?;
        }
    } else {
        files.push(path.to_owned());
    }
    Ok(())
}

/// The message without its details, so that alike ones are counted together.
fn kind(message: &str) -> String {
    let line = message.lines().next().unwrap_or_default();
    let mut kind = String::new();
    for word in line.split(' ') {
        let is_detail = word.contains(|c: char| c.is_ascii_digit() || "\"'`(+*".contains(c));
        let _ = write!(kind, "{} ", if is_detail { "…" } else { word });
    }
    kind
}

/// The way the tests write a value: `I`, `R` or `T` says how to read it.
fn show(value: &Value, form: u8) -> String {
    match (form, value) {
        (_, Value::Null) => "NULL".into(),
        (b'I', Value::Real(x)) => format!("{}", *x as i64),
        (b'I', Value::Text(_)) => "0".into(),
        (b'R', Value::Integer(x)) => format!("{x}.000"),
        (b'R', Value::Real(x)) => format!("{x:.3}"),
        (_, Value::Text(text)) if text.is_empty() => "(empty)".into(),
        (_, Value::Boolean(truth)) => u8::from(*truth).to_string(),
        (_, value) => value.to_string(),
    }
}

fn run_file(path: &Path) -> std::io::Result<Report> {
    let text = std::fs::read_to_string(path)?;
    let database = Database::in_memory();
    let mut connection = database.connect();
    connection.patience = PATIENCE;
    let mut report = Report::default();
    for record in text.replace('\r', "").split("\n\n") {
        let mut lines =
            record.lines().skip_while(|line| line.is_empty() || line.starts_with('#')).peekable();
        let mut wanted = true;
        while let Some(line) = lines.next_if(|l| l.contains("if ") || l.starts_with('#')) {
            wanted &= !line.starts_with("onlyif");
        }
        let Some(head) = lines.next().filter(|_| wanted) else { continue };
        let words: Vec<_> = head.split_whitespace().collect();
        let mut sql = String::new();
        for line in lines.by_ref().take_while(|line| *line != "----") {
            sql.push_str(line);
            sql.push('\n');
        }
        match words[0] {
            // How long a result must be to be given as a hash.
            "hash-threshold" => {}
            "halt" => break,
            "statement" => {
                report.statements += 1;
                let result = connection.execute(&sql);
                match (result, words[1] == "ok") {
                    (Err(error), true) => {
                        report.fail(format!("statement: {}", kind(&error.to_string())), sql)
                    }
                    (Ok(_), false) => report.fail("statement: no error".into(), sql),
                    _ => {}
                }
            }
            "query" => {
                report.queries += 1;
                let forms = words[1].as_bytes();
                let rows = match connection.query(&sql) {
                    Ok(rows) => rows,
                    Err(error) => {
                        report.fail(kind(&error.to_string()), sql);
                        continue;
                    }
                };
                let mut rows: Vec<Vec<String>> = rows
                    .iter()
                    .map(|row| row.iter().zip(forms).map(|(v, form)| show(v, *form)).collect())
                    .collect();
                let sort = words.get(2).copied().unwrap_or("nosort");
                if sort == "rowsort" {
                    rows.sort();
                }
                let mut values: Vec<_> = rows.into_iter().flatten().collect();
                if sort == "valuesort" {
                    values.sort();
                }
                let expected: Vec<_> = lines.collect();
                let agrees = if expected.len() == 1 && expected[0].contains(" values hashing to ") {
                    let all: String = values.iter().map(|value| format!("{value}\n")).collect();
                    let hash = md5::compute(all);
                    expected[0] == format!("{} values hashing to {hash:x}", values.len())
                } else {
                    values == expected
                };
                if agrees {
                    report.passed += 1;
                } else {
                    values.truncate(8);
                    let expected = &expected[..expected.len().min(8)];
                    let name = path.display();
                    report.fail(
                        "other rows".into(),
                        format!("{name}\n{sql}{values:?}\n{expected:?}"),
                    );
                }
            }
            other => report.fail(format!("cannot read: {other}"), record.into()),
        }
    }
    Ok(report)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    let mut at_most = None;
    if args.first().is_some_and(|first| first == "--at-most") && args.len() > 1 {
        at_most = Some(args[1].parse::<u64>()?);
        args.drain(..2);
    }
    let mut files = Vec::new();
    for path in &args {
        find(Path::new(path), &mut files)?;
    }
    // Long ones first, so that all threads finish at about the same time.
    files.sort_by_key(|file| std::cmp::Reverse(file.metadata().map_or(0, |m| m.len())));
    let start = Instant::now();
    let (next, total) = (AtomicUsize::new(0), Mutex::new(Report::default()));
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
            scope.spawn(|| {
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let begun = Instant::now();
                    match run_file(file) {
                        Ok(report) => {
                            total.lock().unwrap_or_else(PoisonError::into_inner).add(report);
                        }
                        Err(error) => eprintln!("{}: {error}", file.display()),
                    }
                    if begun.elapsed() > PATIENCE {
                        eprintln!("{} took {:.0?}", file.display(), begun.elapsed());
                    }
                }
            });
        }
    });
    let report = total.into_inner().unwrap_or_else(PoisonError::into_inner);
    for (kind, (count, examples)) in &report.failures {
        println!("{count} × {kind}");
        for example in examples {
            println!("    {}", example.trim_end().replace('\n', "\n    "));
        }
    }
    println!(
        "{} files, {} statements, {} queries: {} agree, {} do not, in {:.0?}",
        files.len(),
        report.statements,
        report.queries,
        report.passed,
        report.queries - report.passed,
        start.elapsed()
    );
    if files.is_empty() || at_most.is_some_and(|most| report.queries - report.passed > most) {
        return Err("too many differ, or there was nothing to run".into());
    }
    Ok(())
}
