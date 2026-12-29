//! The five types of Quarry, as PostgreSQL numbers and writes them.

use std::io::Write;

use quarry::{Error, ErrorKind, Result, Type, Value, date};

use crate::wire::Out;

/// PostgreSQL counts days from 2000-01-01.
const EPOCH: i32 = 10_957;

pub const TEXT_FORMAT: i16 = 0;

/// The number of a type, and how many bytes a value takes.
pub fn oid(ty: Option<Type>) -> (i32, i16) {
    match ty {
        Some(Type::Integer) => (20, 8),
        Some(Type::Real) => (701, 8),
        Some(Type::Boolean) => (16, 1),
        Some(Type::Date) => (1082, 4),
        Some(Type::Text) | None => (25, -1),
    }
}

/// The type behind a number, or none if the client leaves the choice to us.
pub fn type_of(oid: i32) -> Result<Option<Type>> {
    Ok(Some(match oid {
        20 | 21 | 23 => Type::Integer,
        700 | 701 | 1700 => Type::Real,
        16 => Type::Boolean,
        1082 => Type::Date,
        18 | 19 | 25 | 1042 | 1043 => Type::Text,
        0 | 705 => return Ok(None),
        other => {
            let message = format!("parameters of type {other} are not supported");
            return Err(Error::new(ErrorKind::Unsupported, message));
        }
    }))
}

/// Reads a parameter. `sent` is the type that the client named, and `wanted`
/// the one that the statement needs.
pub fn read(bytes: &[u8], format: i16, sent: i32, wanted: Option<Type>) -> Result<Value> {
    let named = type_of(sent)?;
    if format == TEXT_FORMAT {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error::new(ErrorKind::Type, "a parameter is not valid UTF-8"))?;
        return parse(text, wanted.or(named).unwrap_or(Type::Text));
    }
    let wrong =
        || Error::new(ErrorKind::Type, format!("a parameter of type {sent} makes no sense"));
    let ty = named.or(wanted).unwrap_or(Type::Text);
    let value = match (ty, bytes) {
        (Type::Integer, [a, b]) => Value::Integer(i64::from(i16::from_be_bytes([*a, *b]))),
        (Type::Integer, [a, b, c, d]) => {
            Value::Integer(i64::from(i32::from_be_bytes([*a, *b, *c, *d])))
        }
        (Type::Integer, _) => {
            Value::Integer(i64::from_be_bytes(bytes.try_into().map_err(|_| wrong())?))
        }
        (Type::Real, [a, b, c, d]) if sent == 700 => {
            Value::Real(f64::from(f32::from_be_bytes([*a, *b, *c, *d])))
        }
        (Type::Real, _) if sent != 1700 => {
            Value::Real(f64::from_be_bytes(bytes.try_into().map_err(|_| wrong())?))
        }
        (Type::Boolean, [b]) => Value::Boolean(*b != 0),
        (Type::Date, [a, b, c, d]) => {
            let days = i32::from_be_bytes([*a, *b, *c, *d]);
            Value::Date(days.checked_add(EPOCH).ok_or_else(wrong)?)
        }
        (Type::Text, _) => {
            return parse(
                std::str::from_utf8(bytes).map_err(|_| wrong())?,
                wanted.unwrap_or(Type::Text),
            );
        }
        _ => return Err(wrong()),
    };
    // The engine keeps such numbers out of its tables.
    if matches!(value, Value::Real(r) if !r.is_finite()) {
        return Err(wrong());
    }
    Ok(value)
}

fn parse(text: &str, ty: Type) -> Result<Value> {
    let word = text.trim();
    let value = match ty {
        Type::Text => Some(Value::text(text)),
        Type::Integer => word.parse().ok().map(Value::Integer),
        Type::Real => word.parse().ok().filter(|r: &f64| r.is_finite()).map(Value::Real),
        Type::Date => date::parse(word).map(Value::Date),
        Type::Boolean => match &*word.to_lowercase() {
            "t" | "true" | "y" | "yes" | "on" | "1" => Some(Value::Boolean(true)),
            "f" | "false" | "n" | "no" | "off" | "0" => Some(Value::Boolean(false)),
            _ => None,
        },
    };
    value.ok_or_else(|| Error::new(ErrorKind::Type, format!("'{text}' is not of type {ty}")))
}

/// Writes a value of a result, whose column has the type `ty`.
pub fn write(out: &mut Out, value: &Value, ty: Option<Type>, format: i16) {
    if value.is_null() {
        return out.i32(-1);
    }
    // Where a column mixes whole numbers and others, it was announced as reals.
    let real;
    let value = match (value, ty) {
        (Value::Integer(i), Some(Type::Real)) => {
            real = Value::Real(*i as f64);
            &real
        }
        _ => value,
    };
    out.value(|out| {
        let out = &mut out.0;
        if format == TEXT_FORMAT || value.type_of() != ty {
            let done = match value {
                Value::Boolean(b) => write!(out, "{}", if *b { 't' } else { 'f' }),
                Value::Real(r) => write_real(out, *r),
                other => write!(out, "{other}"),
            };
            return done.expect("a list can always grow");
        }
        match value {
            Value::Null => {}
            Value::Integer(i) => out.extend(i.to_be_bytes()),
            Value::Real(r) => out.extend(r.to_be_bytes()),
            Value::Text(text) => out.extend(text.as_bytes()),
            Value::Boolean(b) => out.push(u8::from(*b)),
            Value::Date(d) => out.extend((d - EPOCH).to_be_bytes()),
        }
    });
}

/// PostgreSQL leaves out a zero after the point, and has powers for numbers
/// that are very large or very small.
fn write_real(out: &mut Vec<u8>, real: f64) -> std::io::Result<()> {
    if real != 0.0 && !(1e-4..1e15).contains(&real.abs()) {
        let text = format!("{real:e}");
        let (digits, power) = text.split_once('e').expect("it was asked for");
        let sign = if power.starts_with('-') { '-' } else { '+' };
        return write!(out, "{digits}e{sign}{:0>2}", power.trim_start_matches('-'));
    }
    write!(out, "{real}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back_the_same_in_both_formats() {
        let values = [
            Value::Integer(-7),
            Value::Real(1e300),
            Value::Real(-2.5e-9),
            Value::Real(3.0),
            Value::text("ä 'x'"),
            Value::Boolean(true),
            Value::Date(0),
        ];
        for value in values {
            let ty = value.type_of();
            for format in [0, 1] {
                let mut out = Out::default();
                write(&mut out, &value, ty, format);
                let read = read(&out.0[4..], format, oid(ty).0, ty).unwrap();
                assert_eq!(read, value);
            }
        }
    }

    #[test]
    fn numbers_look_as_in_postgresql() {
        let shown = |r: f64| {
            let mut out = Vec::new();
            write_real(&mut out, r).unwrap();
            String::from_utf8(out).unwrap()
        };
        let numbers = [3.0, -0.5, 1e15, 1.5e300, 0.0001, 0.00001, 0.0];
        assert_eq!(numbers.map(shown), ["3", "-0.5", "1e+15", "1.5e+300", "0.0001", "1e-05", "0"]);
    }

    #[test]
    fn a_text_fits_what_the_statement_needs() {
        let read = |text: &str, wanted| read(text.as_bytes(), 0, 0, Some(wanted));
        assert_eq!(read("42", Type::Integer).unwrap(), Value::Integer(42));
        assert_eq!(read("42", Type::Text).unwrap(), Value::text("42"));
        assert_eq!(read("off", Type::Boolean).unwrap(), Value::Boolean(false));
        assert!(read("4x", Type::Integer).is_err());
        assert!(read("inf", Type::Real).is_err());
    }
}
