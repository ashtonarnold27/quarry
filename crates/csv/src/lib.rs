//! Turns CSV files into tables: finds the delimiter, the header, a type for
//! every column and the primary key. And turns results into CSV files.

mod read;
mod write;

use std::collections::HashSet;

use quarry::decimal::Decimal;
use quarry::sql::ast::Ident;
use quarry::{Connection, Error, ErrorKind, Outcome, Result, Row, Type, Value, date, time};

use read::{Cell, Record, read};
pub use write::write;

/// Whole numbers up to here fit a `REAL` without a loss.
const EXACT: u64 = 1 << 53;

/// What a file turned into.
#[derive(Debug, PartialEq)]
pub struct Import {
    pub table: String,
    pub columns: usize,
    pub rows: u64,
}

fn fail<T>(message: String) -> Result<T> {
    Err(Error::new(ErrorKind::Runtime, message))
}

/// A cell as a value of this type, if it can be one without losing anything.
fn value(text: &str, ty: Type) -> Option<Value> {
    // A leading zero belongs to a code, such as 01067 for a part of Dresden.
    let digits = text.strip_prefix('-').unwrap_or(text);
    let is_number = digits.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && !(digits.starts_with('0') && digits[1..].starts_with(|c: char| c.is_ascii_digit()));
    match ty {
        Type::Integer if is_number => text.parse().ok().map(Value::Integer),
        Type::Real if is_number => {
            let real: f64 = text.parse().ok()?;
            let is_whole = digits.bytes().all(|b| b.is_ascii_digit());
            let is_exact = !is_whole || digits.parse().is_ok_and(|n: u64| n <= EXACT);
            (real.is_finite() && is_exact).then_some(Value::Real(real))
        }
        Type::Decimal if is_number => Decimal::parse(text).map(Value::Decimal),
        Type::Boolean if text.eq_ignore_ascii_case("true") => Some(Value::Boolean(true)),
        Type::Boolean if text.eq_ignore_ascii_case("false") => Some(Value::Boolean(false)),
        Type::Date => date::parse(text).map(Value::Date),
        Type::Timestamp => time::parse(text).map(Value::Timestamp),
        Type::Text => Some(Value::text(text)),
        _ => None,
    }
}

/// The narrowest type that all cells of a column fit.
fn type_of(records: &[Record<'_>], column: usize) -> Type {
    let mut choices = vec![Type::Integer, Type::Real, Type::Boolean, Type::Date, Type::Timestamp];
    let mut any = false;
    for cell in records.iter().filter_map(|r| r.cells.get(column)) {
        if cell.text.is_empty() {
            continue;
        }
        any = true;
        choices.retain(|ty| value(&cell.text, *ty).is_some());
        if choices.is_empty() {
            break;
        }
    }
    choices.first().copied().filter(|_| any).unwrap_or(Type::Text)
}

/// A header does not look like the rows below it. Where everything is text,
/// nothing can be told, and most files have one.
fn has_header(first: &Record<'_>, types: &[Type]) -> bool {
    let (mut like, mut unlike) = (0, 0);
    for (cell, ty) in first.cells.iter().zip(types) {
        if *ty == Type::Text || cell.text.is_empty() {
            continue;
        }
        let fits = value(&cell.text, *ty).is_some();
        *if fits { &mut like } else { &mut unlike } += 1;
    }
    if like + unlike > 0 {
        return unlike >= like;
    }
    let names: HashSet<_> = first.cells.iter().map(|c| &c.text).collect();
    names.len() == first.cells.len()
}

/// `Order ID` and `orderId` become `order_id`, which needs no quotes in SQL.
pub fn name_of(text: &str) -> String {
    let mut name = String::new();
    let mut last = ' ';
    for c in text.chars() {
        let starts_word = c.is_uppercase() && (last.is_lowercase() || last.is_ascii_digit());
        if (starts_word || !c.is_alphanumeric()) && !name.is_empty() && !name.ends_with('_') {
            name.push('_');
        }
        if c.is_alphanumeric() {
            name.extend(c.to_lowercase());
        }
        last = c;
    }
    let name = name.trim_end_matches('_');
    if name.starts_with(|c: char| c.is_ascii_digit()) { format!("_{name}") } else { name.into() }
}

/// The name, or the name with the first number that makes it a new one.
fn unused(name: &str, is_used: impl Fn(&str) -> bool) -> String {
    let mut names = std::iter::once(name.to_owned()).chain((2..).map(|n| format!("{name}_{n}")));
    names.find(|n| !is_used(n)).unwrap_or_default()
}

/// A name for the table of a file, which no other table has.
pub fn table_name(connection: &mut Connection, file: &str) -> Result<String> {
    let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let name = name_of(stem);
    let name = if name.is_empty() { "data" } else { &name };
    let taken = connection.query("SELECT name FROM quarry_tables")?;
    Ok(unused(name, |n| taken.iter().any(|row| row[0] == Value::text(n))))
}

fn ident(name: &str) -> String {
    Ident::new(name).to_string()
}

/// Creates a table and fills it with the rows of a file: all of them or, after
/// an error, none.
pub fn load(connection: &mut Connection, table: &str, text: &str) -> Result<Import> {
    let mut records = read(text)?;
    let Some(first) = records.first() else {
        return fail("the file is empty".into());
    };
    let width = first.cells.len();
    if let Some(record) = records.iter().find(|r| r.cells.len() > width) {
        let (line, cells) = (record.line, record.cells.len());
        return fail(format!("line {line} has {cells} cells, but the first line has {width}"));
    }
    let types: Vec<Type> = (0..width).map(|c| type_of(&records[1..], c)).collect();
    let header = has_header(first, &types).then(|| records.remove(0));
    let types = match header {
        Some(_) => types,
        None => (0..width).map(|c| type_of(&records, c)).collect(),
    };
    let mut names: Vec<String> = Vec::new();
    for column in 0..width {
        let given = header.as_ref().map(|h| name_of(&h.cells[column].text)).unwrap_or_default();
        let name = if given.is_empty() { format!("column_{}", column + 1) } else { given };
        names.push(unused(&name, |n| names.iter().any(|other| other == n)));
    }

    let to_value = |cell: &Cell<'_>, ty: Type| match ty {
        _ if cell.is_null() => Value::Null,
        // Nothing in quotes is still not a number.
        Type::Text => Value::text(&*cell.text),
        ty => value(&cell.text, ty).unwrap_or_default(),
    };
    let rows: Vec<Row> = records
        .iter()
        .map(|record| {
            let mut row: Row =
                record.cells.iter().zip(&types).map(|(c, ty)| to_value(c, *ty)).collect();
            // Spreadsheets leave out empty cells at the end.
            row.resize(width, Value::Null);
            row
        })
        .collect();
    drop(records);

    let is_key = |column: usize| {
        let mut seen = HashSet::new();
        names[column] == "id"
            && types[column] == Type::Integer
            && rows.iter().all(|row| !row[column].is_null() && seen.insert(&row[column]))
    };
    let columns: Vec<String> = (0..width)
        .map(|c| {
            let key = if is_key(c) { " PRIMARY KEY" } else { "" };
            format!("{} {}{key}", ident(&names[c]), types[c])
        })
        .collect();
    let create = format!("CREATE TABLE {} ({})", ident(table), columns.join(", "));
    let places: Vec<String> = (1..=width).map(|n| format!("${n}")).collect();
    let insert = format!("INSERT INTO {} VALUES ({})", ident(table), places.join(", "));

    if connection.in_transaction() {
        return Err(Error::new(ErrorKind::Transaction, "finish the open transaction first"));
    }
    connection.execute("BEGIN")?;
    let mut fill = || {
        connection.execute(&create)?;
        let mut insert = connection.prepare(&insert)?;
        let mut added = 0;
        for row in &rows {
            if let Outcome::Changed(n) = connection.run_prepared(&mut insert, row)? {
                added += n;
            }
        }
        connection.execute(&format!("ANALYZE {}; COMMIT", ident(table)))?;
        Ok(added)
    };
    match fill() {
        Ok(rows) => Ok(Import { table: table.into(), columns: width, rows }),
        Err(error) => {
            if connection.in_transaction() {
                connection.execute("ROLLBACK")?;
            }
            Err(error)
        }
    }
}
