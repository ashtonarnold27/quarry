//! Holds Quarry against SQLite.

pub mod generate;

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
    let mut statement = sqlite.prepare(sql)?;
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

/// SQLite has no dates and no booleans, so they become text and numbers.
pub fn plain(rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    let one = |value| match value {
        Value::Boolean(b) => Value::Integer(b.into()),
        Value::Date(_) => Value::text(value.to_string()),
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
