//! Runs the scripts in `tests/sql`. Each is a list of statements, and below
//! each statement a line `----` and what it should give.
//!
//! `QUARRY_BLESS=1 cargo test --test sql` writes down what happens now.

use std::fmt::Write;
use std::fs;
use std::path::Path;

use quarry::{Database, Outcome};

fn show(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Done(message) => format!("{message}\n"),
        Outcome::Changed(1) => "1 row changed\n".into(),
        Outcome::Changed(count) => format!("{count} rows changed\n"),
        Outcome::Rows { fields, rows } => {
            let mut text = String::new();
            let names: Vec<_> = fields.iter().map(|f| f.name.clone()).collect();
            let _ = writeln!(text, "{}", names.join(" | "));
            for row in rows {
                let cells: Vec<_> = row
                    .iter()
                    .map(|v| if v.is_null() { "NULL".into() } else { v.to_string() })
                    .collect();
                let _ = writeln!(text, "{}", cells.join(" | "));
            }
            text
        }
    }
}

fn run(path: &Path) -> Result<(), String> {
    let script = fs::read_to_string(path).unwrap();
    let database = Database::in_memory();
    let mut connection = database.connect();
    let mut actual = String::new();
    for block in script.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let sql = block.split("\n----").next().unwrap().trim_matches('\n');
        let _ = write!(actual, "{sql}\n----\n");
        match connection.execute(sql) {
            Ok(outcomes) if outcomes.is_empty() => {}
            Ok(outcomes) => outcomes.iter().for_each(|o| actual.push_str(&show(o))),
            Err(error) => {
                let _ = writeln!(actual, "error: {error}");
                if let Some(hint) = error.hint_text() {
                    let _ = writeln!(actual, "hint: {hint}");
                }
            }
        }
        actual.push('\n');
    }
    database.check().map_err(|e| format!("{}: {e}", path.display()))?;
    let actual = actual.trim_end().to_owned() + "\n";
    if std::env::var_os("QUARRY_BLESS").is_some() {
        fs::write(path, actual).unwrap();
        return Ok(());
    }
    if actual == script {
        return Ok(());
    }
    let line = actual.lines().zip(script.lines()).position(|(a, b)| a != b);
    let line = line.unwrap_or(actual.lines().count().min(script.lines().count()));
    Err(format!(
        "{}:{}\n  expected {:?}\n  but got  {:?}",
        path.display(),
        line + 1,
        script.lines().nth(line),
        actual.lines().nth(line)
    ))
}

#[test]
fn scripts() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sql");
    let mut paths: Vec<_> =
        fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    assert!(!paths.is_empty());
    let failures: Vec<_> = paths.iter().filter_map(|path| run(path).err()).collect();
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
