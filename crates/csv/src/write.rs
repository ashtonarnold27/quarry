//! Writes rows as RFC 4180 says.

use quarry::{Field, Row, Value};

/// A header and one line for each row. Nothing between two commas means `NULL`,
/// and an empty text has quotes.
pub fn write(fields: &[Field], rows: &[Row]) -> String {
    let mut out = String::new();
    line(&mut out, fields.iter().map(|field| Some(&*field.name)));
    for row in rows {
        let text = |value: &Value| (!value.is_null()).then(|| value.to_string());
        let cells: Vec<_> = row.iter().map(text).collect();
        line(&mut out, cells.iter().map(|cell| cell.as_deref()));
    }
    out
}

fn line<'a>(out: &mut String, cells: impl Iterator<Item = Option<&'a str>>) {
    let start = out.len();
    for (i, cell) in cells.enumerate() {
        if i > 0 {
            out.push(',');
        }
        let Some(text) = cell else { continue };
        let special = |c: char| matches!(c, ',' | '"' | '\n' | '\r' | ';' | '\t' | '|');
        if text.is_empty() || text.contains(special) || text.trim() != text {
            out.push('"');
            out.push_str(&text.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(text);
        }
    }
    // Readers pass over blank lines, so a lone NULL has to become an empty text.
    if out.len() == start {
        out.push_str("\"\"");
    }
    out.push_str("\r\n");
}
