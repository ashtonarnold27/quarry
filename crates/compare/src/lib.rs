//! Holds Quarry against SQLite.

pub mod generate;
pub mod tpch;

use quarry::{Error, Value};
use rusqlite::types::ValueRef;
use rusqlite::{Connection as Sqlite, ErrorCode};

/// A SQLite database in memory that compares text as Quarry does.
pub fn sqlite() -> Sqlite {
    let sqlite = Sqlite::open_in_memory().expect("SQLite opens");
    sqlite.pragma_update(None, "case_sensitive_like", true).expect("it is known");
    sqlite.pragma_update(None, "foreign_keys", true).expect("it is known");
    sqlite
}

/// SQLite would make whole numbers of some decimal numbers, which divide
/// differently.
pub fn in_sqlite(statement: &str) -> String {
    statement.replace("r NUMERIC", "r REAL")
}

/// As [`sqlite_rows`], but gives up if the query takes too long.
pub fn sqlite_rows_soon(
    sqlite: &mut Sqlite,
    sql: &str,
) -> rusqlite::Result<Option<Vec<Vec<Value>>>> {
    let mut left = 3_000;
    let stop = move || {
        left -= 1;
        left == 0
    };
    sqlite.progress_handler(1_000, Some(stop))?;
    match sqlite_rows(sqlite, sql) {
        Err(e) if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) => Ok(None),
        result => result.map(Some),
    }
}

/// Runs a query. Gives the rows in their order.
pub fn sqlite_rows(sqlite: &Sqlite, sql: &str) -> rusqlite::Result<Vec<Vec<Value>>> {
    prepared_rows(&mut sqlite.prepare(sql)?)
}

/// Runs a query that SQLite has read and planned already.
pub fn prepared_rows(statement: &mut rusqlite::Statement) -> rusqlite::Result<Vec<Vec<Value>>> {
    let width = statement.column_count();
    let mut rows = statement.query([])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let value = |i| {
            Ok(match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(i) => Value::Integer(i),
                ValueRef::Real(r) => Value::Real(r),
                ValueRef::Text(t) => Value::text(String::from_utf8_lossy(t)),
                ValueRef::Blob(_) => unreachable!("no query makes blobs"),
            })
        };
        found.push((0..width).map(value).collect::<rusqlite::Result<_>>()?);
    }
    Ok(found)
}

/// SQLite has no dates, no booleans and no exact decimal numbers, so they become
/// text and other numbers.
pub fn plain(rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    let one = |value| match value {
        Value::Boolean(b) => Value::Integer(b.into()),
        Value::Decimal(d) => Value::Real(d.to_real()),
        Value::Date(_) | Value::Timestamp(_) => Value::text(value.to_string()),
        other => other,
    };
    rows.into_iter().map(|row| row.into_iter().map(one).collect()).collect()
}

fn same_value(a: &Value, b: &Value) -> bool {
    let number = |v: &Value| match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(r) => Some(*r),
        _ => None,
    };
    match (number(a), number(b)) {
        (Some(x), Some(y)) => (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0),
        _ => a == b,
    }
}

fn same_rows(a: &[Vec<Value>], b: &[Vec<Value>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| a.iter().zip(b).all(|(a, b)| same_value(a, b)))
}

/// Compares two results. Rows may come in any order, except that the columns in
/// `sorted_by` must have the same sequence of values.
pub fn compare(
    ours: &[Vec<Value>],
    theirs: &[Vec<Value>],
    sorted_by: &[usize],
) -> Result<(), String> {
    let keys = |rows: &[Vec<Value>]| -> Vec<Vec<Value>> {
        rows.iter().map(|r| sorted_by.iter().map(|&i| r[i].clone()).collect()).collect()
    };
    let sorted = |rows: &[Vec<Value>]| {
        let mut rows = rows.to_vec();
        rows.sort();
        rows
    };
    if !same_rows(&sorted(ours), &sorted(theirs)) {
        return Err("the rows differ".into());
    }
    if !same_rows(&keys(ours), &keys(theirs)) {
        return Err("the order differs".into());
    }
    Ok(())
}

pub fn show(rows: &[Vec<Value>]) -> String {
    let mut lines: Vec<_> = rows
        .iter()
        .take(12)
        .map(|row| row.iter().map(Value::to_sql).collect::<Vec<_>>().join(" | "))
        .collect();
    if rows.len() > 12 {
        lines.push(format!("… {} rows", rows.len()));
    }
    lines.join("\n")
}

/// Runs a query here. Gives the rows as SQLite would show them.
pub fn quarry_rows(
    connection: &mut quarry::Connection,
    sql: &str,
) -> Result<Vec<Vec<Value>>, Error> {
    connection.query(sql).map(plain)
}

/// Replaces plain numbers and texts after a comparison by parameters.
pub fn with_params(sql: &str) -> (String, Vec<Value>) {
    let (mut text, mut values) = (String::new(), Vec::new());
    let mut rest = sql;
    while let Some(at) = ["= ", "< ", "> "].iter().filter_map(|op| rest.find(op)).min() {
        let (before, after) = rest.split_at(at + 2);
        text.push_str(before);
        let quoted = after.strip_prefix('\'').and_then(|t| t.find('\'').map(|end| &t[..end]));
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let ends = after[digits..].starts_with([' ', ')']) || after.len() == digits;
        let (value, length) = match quoted {
            // Two quotes in a row stand for one inside the text.
            Some(t) if !after[t.len() + 2..].starts_with('\'') => (Value::text(t), t.len() + 2),
            None if digits > 0 && ends => match after[..digits].parse() {
                Ok(number) => (Value::Integer(number), digits),
                Err(_) => (Value::Null, 0),
            },
            _ => (Value::Null, 0),
        };
        if length > 0 {
            values.push(value);
            text.push_str(&format!("${}", values.len()));
        }
        rest = &after[length..];
    }
    text.push_str(rest);
    (text, values)
}
