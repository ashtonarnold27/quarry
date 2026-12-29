//! Regular expressions against the answers that PostgreSQL 16 gave.
//!
//! Each line of `regex.txt` has a random pattern, options, a text, and the text
//! with every match written as `<first group,second group,whole>`. A `!` stands
//! for an error.

use std::time::{Duration, Instant};

use quarry::{Connection, Database, Outcome, Value};

fn answer(db: &mut Connection, sql: &str) -> Result<Value, String> {
    let outcomes = db.execute(sql).map_err(|error| error.to_string())?;
    let [Outcome::Rows { rows, .. }] = &outcomes[..] else { panic!("{sql}") };
    Ok(rows[0][0].clone())
}

fn replaced(
    db: &mut Connection,
    text: &str,
    pattern: &str,
    options: &str,
) -> Result<String, String> {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let (text, pattern, options) = (quote(text), quote(pattern), quote(options));
    let sql = format!("SELECT regexp_replace({text}, {pattern}, '<\\1,\\2,\\&>', {options})");
    answer(db, &sql).map(|value| value.to_string())
}

#[test]
fn agrees_with_postgres() {
    let mut db = Database::in_memory().connect();
    let plain = |field: &str| {
        let mut out = String::new();
        let mut chars = field.chars();
        while let Some(c) = chars.next() {
            out.push(match c {
                '\\' => match chars.next() {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    _ => '\\',
                },
                c => c,
            });
        }
        out
    };
    for line in include_str!("regex.txt").lines() {
        let fields: Vec<String> = line.split('\t').map(plain).collect();
        let [pattern, options, text, expected] = &fields[..] else { panic!("{line}") };
        let found = replaced(&mut db, text, pattern, &format!("{options}g"));
        match found {
            Ok(found) => assert_eq!(found, *expected, "{line}"),
            Err(error) => assert_eq!("!", expected, "{line}: {error}"),
        }
    }
}

/// Patterns that take a matcher that goes back and forth longer than anyone
/// can wait.
#[test]
fn no_pattern_takes_long() {
    let mut db = Database::in_memory().connect();
    let start = Instant::now();
    for pattern in
        ["(a*)*b", "(a|a)*b", "(a|aa)+$", "a{0,200}a{200}b", "(.*)(.*)(.*)(.*)x", "([a-z]+)*="]
    {
        let sql = format!("SELECT repeat('a', 200000) || '!' ~ '{pattern}'");
        assert_eq!(answer(&mut db, &sql), Ok(Value::Boolean(false)), "{pattern}");
    }
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
}
