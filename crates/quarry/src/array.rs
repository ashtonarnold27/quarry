//! Arrays: lists of values of one type, as PostgreSQL has them, but not nested.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use crate::value::{Type, Value};

/// The type of what an array holds. An array cannot hold arrays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Element {
    Integer,
    Real,
    Decimal,
    Text,
    Boolean,
    Date,
    Timestamp,
    Interval,
}

impl Element {
    pub const ALL: [Self; 8] = [
        Self::Integer,
        Self::Real,
        Self::Decimal,
        Self::Text,
        Self::Boolean,
        Self::Date,
        Self::Timestamp,
        Self::Interval,
    ];

    pub fn ty(self) -> Type {
        match self {
            Self::Integer => Type::Integer,
            Self::Real => Type::Real,
            Self::Decimal => Type::Decimal,
            Self::Text => Type::Text,
            Self::Boolean => Type::Boolean,
            Self::Date => Type::Date,
            Self::Timestamp => Type::Timestamp,
            Self::Interval => Type::Interval,
        }
    }

    pub fn of(ty: Type) -> Option<Self> {
        Self::ALL.into_iter().find(|element| element.ty() == ty)
    }
}

#[derive(Debug)]
pub struct Array {
    pub of: Element,
    pub items: Vec<Value>,
}

impl Array {
    pub fn value(of: Element, items: Vec<Value>) -> Value {
        Value::Array(Arc::new(Self { of, items }))
    }

    /// Compares item by item. A `NULL` comes after all others here, as in
    /// PostgreSQL.
    pub fn order(&self, other: &Self) -> Ordering {
        let pairs = self.items.iter().zip(&other.items);
        let mut orders = pairs.map(|(a, b)| a.is_null().cmp(&b.is_null()).then_with(|| a.cmp(b)));
        orders
            .find(|order| order.is_ne())
            .unwrap_or_else(|| self.items.len().cmp(&other.items.len()))
    }

    /// The place of the first such value, where `NULL` equals `NULL`.
    pub fn position(&self, value: &Value) -> Option<usize> {
        self.items.iter().position(|item| item == value)
    }

    /// Writes it as PostgreSQL does, such as `{1,2,NULL}`.
    pub fn write<W: fmt::Write>(
        &self,
        out: &mut W,
        mut item: impl FnMut(&Value) -> String,
    ) -> fmt::Result {
        out.write_char('{')?;
        for (i, value) in self.items.iter().enumerate() {
            if i > 0 {
                out.write_char(',')?;
            }
            if value.is_null() {
                out.write_str("NULL")?;
                continue;
            }
            let text = item(value);
            let special = |c: char| {
                c.is_ascii_whitespace() || matches!(c, '{' | '}' | ',' | '"' | '\\' | '\x0b')
            };
            if text.is_empty() || text.eq_ignore_ascii_case("null") || text.contains(special) {
                let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
                write!(out, "\"{escaped}\"")?;
            } else {
                out.write_str(&text)?;
            }
        }
        out.write_char('}')
    }
}

impl fmt::Display for Array {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(f, Value::to_string)
    }
}

/// Reads `{a,"b c",NULL}` into its parts, with none for each `NULL`.
pub fn split(text: &str) -> Option<Vec<Option<String>>> {
    let blank = |c: char| c.is_ascii_whitespace() || c == '\x0b';
    let inner = text.trim_matches(blank).strip_prefix('{')?;
    let mut rest = inner.trim_start_matches(blank).chars();
    let mut items = Vec::new();
    if rest.as_str().starts_with('}') {
        return (rest.as_str() == "}").then_some(items);
    }
    loop {
        rest = rest.as_str().trim_start_matches(blank).chars();
        let mut item = String::new();
        // How much of it stands even if it is blank, since it was escaped.
        let mut firm = 0;
        let quoted = rest.as_str().starts_with('"');
        let end = if quoted {
            rest.next();
            loop {
                match rest.next()? {
                    '"' => break,
                    '\\' => item.push(rest.next()?),
                    c => item.push(c),
                }
            }
            rest = rest.as_str().trim_start_matches(blank).chars();
            rest.next()?
        } else {
            loop {
                match rest.next()? {
                    end @ (',' | '}') => break end,
                    '{' | '"' => return None,
                    '\\' => {
                        item.push(rest.next()?);
                        firm = item.len();
                    }
                    c => item.push(c),
                }
            }
        };
        if !quoted {
            let len = item.trim_end_matches(blank).len().max(firm);
            item.truncate(len);
            if item.is_empty() {
                return None;
            }
        }
        let is_null = !quoted && firm == 0 && item.eq_ignore_ascii_case("null");
        items.push((!is_null).then_some(item));
        match end {
            ',' => {}
            '}' => return rest.as_str().is_empty().then_some(items),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays_are_read_as_they_are_written() {
        let texts = ["", "a", "a b", " ", "null", "{", "}", ",", "\"", "\\", "é\n"];
        let items = texts.into_iter().map(Value::text).chain([Value::Null]).collect();
        let Value::Array(array) = Array::value(Element::Text, items) else { unreachable!() };
        let read = split(&array.to_string()).unwrap();
        let read: Vec<_> = read.into_iter().map(|t| t.map_or(Value::Null, Value::text)).collect();
        assert_eq!(read, array.items);
    }

    #[test]
    fn only_whole_arrays_are_read() {
        let some = |items: &[&str]| Some(items.iter().map(|i| Some(i.to_string())).collect());
        assert_eq!(split(" { } "), some(&[]));
        assert_eq!(split("{ a b , \"c\" , d\\ }"), some(&["a b", "c", "d "]));
        for wrong in
            ["", "a", "{", "{a", "{a,}", "{,a}", "{a}}", "{{a}}", "{\"a\"b}", "{a\"b\"}", "{a\\"]
        {
            assert_eq!(split(wrong), None, "{wrong}");
        }
    }
}
