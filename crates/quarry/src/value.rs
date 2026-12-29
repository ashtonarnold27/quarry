//! SQL values and their types.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::array::{Array, Element};
use crate::date;
use crate::decimal::Decimal;
use crate::time::{self, Interval};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Integer,
    Real,
    Decimal,
    Text,
    Boolean,
    Date,
    Timestamp,
    Interval,
    Array(Element),
}

impl Type {
    pub fn name(self) -> &'static str {
        match self {
            Self::Integer => "INTEGER",
            Self::Real => "REAL",
            Self::Decimal => "NUMERIC",
            Self::Text => "TEXT",
            Self::Boolean => "BOOLEAN",
            Self::Date => "DATE",
            Self::Timestamp => "TIMESTAMP",
            Self::Interval => "INTERVAL",
            Self::Array(Element::Integer) => "INTEGER[]",
            Self::Array(Element::Real) => "REAL[]",
            Self::Array(Element::Decimal) => "NUMERIC[]",
            Self::Array(Element::Text) => "TEXT[]",
            Self::Array(Element::Boolean) => "BOOLEAN[]",
            Self::Array(Element::Date) => "DATE[]",
            Self::Array(Element::Timestamp) => "TIMESTAMP[]",
            Self::Array(Element::Interval) => "INTERVAL[]",
        }
    }

    /// The type of an array of these, if there can be one.
    pub fn array(self) -> Option<Self> {
        Element::of(self).map(Self::Array)
    }

    pub fn is_numeric(self) -> bool {
        matches!(self, Self::Integer | Self::Real | Self::Decimal)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One value. Text is shared, so that copying a row never copies its strings.
#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Null,
    Integer(i64),
    Real(f64),
    Decimal(Decimal),
    Text(Arc<str>),
    Boolean(bool),
    /// Days since 1970-01-01.
    Date(i32),
    /// Microseconds since 1970-01-01.
    Timestamp(i64),
    Interval(Interval),
    Array(Arc<Array>),
}

pub type Row = Vec<Value>;

impl Value {
    pub fn text(text: impl Into<Arc<str>>) -> Self {
        Self::Text(text.into())
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn is_true(&self) -> bool {
        matches!(self, Self::Boolean(true))
    }

    /// The type, or none for `NULL`.
    pub fn type_of(&self) -> Option<Type> {
        Some(match self {
            Self::Null => return None,
            Self::Integer(_) => Type::Integer,
            Self::Real(_) => Type::Real,
            Self::Decimal(_) => Type::Decimal,
            Self::Text(_) => Type::Text,
            Self::Boolean(_) => Type::Boolean,
            Self::Date(_) => Type::Date,
            Self::Timestamp(_) => Type::Timestamp,
            Self::Interval(_) => Type::Interval,
            Self::Array(array) => Type::Array(array.of),
        })
    }

    /// Compares as SQL does: anything compared with `NULL` is unknown.
    pub fn compare(&self, other: &Self) -> Option<Ordering> {
        if self.is_null() || other.is_null() { None } else { Some(self.cmp(other)) }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Null => 0,
            Self::Boolean(_) => 1,
            Self::Integer(_) | Self::Real(_) | Self::Decimal(_) => 2,
            Self::Date(_) => 3,
            Self::Text(_) => 4,
            Self::Timestamp(_) => 5,
            Self::Interval(_) => 6,
            Self::Array(_) => 7,
        }
    }

    /// The value as a literal that the parser reads back.
    pub fn to_sql(&self) -> String {
        match self {
            Self::Text(text) => format!("'{}'", text.replace('\'', "''")),
            Self::Date(_) => format!("DATE '{self}'"),
            Self::Timestamp(_) => format!("TIMESTAMP '{self}'"),
            Self::Interval(_) => format!("INTERVAL '{self}'"),
            Self::Array(array) => {
                let text = array.to_string().replace('\'', "''");
                format!("CAST('{text}' AS {})", Type::Array(array.of))
            }
            Self::Null => "NULL".into(),
            Self::Boolean(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            // Without a point it would read back as an integer.
            Self::Decimal(d) if d.scale() == 0 && d.to_integer().is_some() => {
                format!("NUMERIC '{d}'")
            }
            // Without an exponent it would read back as a decimal number.
            Self::Real(r) => {
                let text = self.to_string();
                if text.contains('e') || r.is_infinite() { text } else { text + "e0" }
            }
            _ => self.to_string(),
        }
    }
}

/// The order of `ORDER BY` and of indexes: `NULL` first, then by value.
impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => a.cmp(b),
            (Self::Real(a), Self::Real(b)) => compare_reals(*a, *b),
            (Self::Integer(a), Self::Real(b)) => compare_reals(*a as f64, *b),
            (Self::Real(a), Self::Integer(b)) => compare_reals(*a, *b as f64),
            (Self::Decimal(a), Self::Decimal(b)) => a.cmp(b),
            (Self::Integer(a), Self::Decimal(b)) => Decimal::from(*a).cmp(b),
            (Self::Decimal(a), Self::Integer(b)) => a.cmp(&Decimal::from(*b)),
            (Self::Real(a), Self::Decimal(b)) => compare_reals(*a, b.to_real()),
            (Self::Decimal(a), Self::Real(b)) => compare_reals(a.to_real(), *b),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Boolean(a), Self::Boolean(b)) => a.cmp(b),
            (Self::Date(a), Self::Date(b)) => a.cmp(b),
            (Self::Timestamp(a), Self::Timestamp(b)) => a.cmp(b),
            (Self::Interval(a), Self::Interval(b)) => a.cmp(b),
            (Self::Array(a), Self::Array(b)) => a.order(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

/// Minus zero equals zero, and the engine never lets a NaN into a value.
fn compare_reals(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.total_cmp(&b))
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u8(self.rank());
        match self {
            Self::Null => {}
            // Numbers of different types can be equal, so they hash alike.
            Self::Integer(i) => state.write_u64((*i as f64 + 0.0).to_bits()),
            Self::Real(r) => state.write_u64((r + 0.0).to_bits()),
            Self::Decimal(d) => state.write_u64((d.to_real() + 0.0).to_bits()),
            Self::Text(text) => state.write(text.as_bytes()),
            Self::Boolean(b) => state.write_u8(u8::from(*b)),
            Self::Date(d) => state.write_i32(*d),
            Self::Timestamp(t) => state.write_i64(*t),
            Self::Interval(i) => state.write_u64(i.length() as u64),
            Self::Array(array) => array.items.hash(state),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("NULL"),
            Self::Integer(i) => write!(f, "{i}"),
            // Always with a point or an exponent, so that 1.0 stays a real.
            Self::Real(r) => write!(f, "{r:?}"),
            Self::Decimal(d) => write!(f, "{d}"),
            Self::Text(text) => f.write_str(text),
            Self::Boolean(b) => write!(f, "{b}"),
            Self::Date(d) => f.write_str(&date::format(*d)),
            Self::Timestamp(t) => f.write_str(&time::format(*t)),
            Self::Interval(i) => write!(f, "{i}"),
            Self::Array(array) => write!(f, "{array}"),
        }
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::Real(value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::text(value)
    }
}

// Rows are lists of these, so every byte here costs time in every query.
const _: () = assert!(size_of::<Value>() == 24);
