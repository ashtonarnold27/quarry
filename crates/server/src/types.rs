//! The types of Quarry, as PostgreSQL numbers and writes them.

use std::io::Write;

use quarry::array::{self, Array, Element};
use quarry::exec::eval::cast;
use quarry::{Error, ErrorKind, Result, Type, Value, date, decimal::Decimal, time, time::Interval};

use crate::wire::Out;

/// PostgreSQL counts days from 2000-01-01.
const EPOCH: i32 = 10_957;

/// The sign of a negative decimal number.
const MINUS: i16 = 0x4000;

pub const TEXT_FORMAT: i16 = 0;
pub const BINARY_FORMAT: i16 = 1;

/// The number of a type, and how many bytes a value takes.
pub fn oid(ty: Option<Type>) -> (i32, i16) {
    match ty {
        Some(Type::Integer) => (20, 8),
        Some(Type::Real) => (701, 8),
        Some(Type::Decimal) => (1700, -1),
        Some(Type::Boolean) => (16, 1),
        Some(Type::Date) => (1082, 4),
        Some(Type::Timestamp) => (1114, 8),
        Some(Type::Interval) => (1186, 16),
        Some(Type::Array(of)) => (oid_of_array(of), -1),
        Some(Type::Text) | None => (25, -1),
    }
}

fn oid_of_array(of: Element) -> i32 {
    match of {
        Element::Integer => 1016,
        Element::Real => 1022,
        Element::Decimal => 1231,
        Element::Text => 1009,
        Element::Boolean => 1000,
        Element::Date => 1182,
        Element::Timestamp => 1115,
        Element::Interval => 1187,
    }
}

/// The type behind a number, or none if the client leaves the choice to us.
pub fn type_of(oid: i32) -> Result<Option<Type>> {
    Ok(Some(match oid {
        20 | 21 | 23 | 26 => Type::Integer,
        700 | 701 => Type::Real,
        1700 => Type::Decimal,
        16 => Type::Boolean,
        1082 => Type::Date,
        // Times with a zone come in UTC, and that is how they stay.
        1114 | 1184 => Type::Timestamp,
        1186 => Type::Interval,
        1005 | 1007 | 1016 | 1028 => Type::Array(Element::Integer),
        1021 | 1022 => Type::Array(Element::Real),
        1231 => Type::Array(Element::Decimal),
        1000 => Type::Array(Element::Boolean),
        1182 => Type::Array(Element::Date),
        1115 | 1185 => Type::Array(Element::Timestamp),
        1187 => Type::Array(Element::Interval),
        1002 | 1003 | 1009 | 1014 | 1015 => Type::Array(Element::Text),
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
        (Type::Real, _) => Value::Real(f64::from_be_bytes(bytes.try_into().map_err(|_| wrong())?)),
        (Type::Decimal, _) => Value::Decimal(read_decimal(bytes).ok_or_else(wrong)?),
        (Type::Boolean, [b]) => Value::Boolean(*b != 0),
        (Type::Date, [a, b, c, d]) => {
            let days = i32::from_be_bytes([*a, *b, *c, *d]);
            Value::Date(days.checked_add(EPOCH).ok_or_else(wrong)?)
        }
        (Type::Timestamp, _) => {
            let micros = i64::from_be_bytes(bytes.try_into().map_err(|_| wrong())?);
            let time = time::checked(micros.checked_add(time::from_day(EPOCH)));
            Value::Timestamp(time.ok_or_else(wrong)?)
        }
        (Type::Interval, _) if bytes.len() == 16 => {
            let four = |at: usize| i32::from_be_bytes(bytes[at..at + 4].try_into().expect("four"));
            let micros = i64::from_be_bytes(bytes[..8].try_into().expect("eight bytes"));
            Value::Interval(Interval { months: four(12), days: four(8), micros })
        }
        (Type::Text, _) => {
            return parse(
                std::str::from_utf8(bytes).map_err(|_| wrong())?,
                wanted.unwrap_or(Type::Text),
            );
        }
        (Type::Array(of), _) => read_array(bytes, of).ok_or_else(wrong)?,
        _ => return Err(wrong()),
    };
    // The engine keeps such numbers out of its tables.
    if matches!(value, Value::Real(r) if !r.is_finite()) {
        return Err(wrong());
    }
    Ok(value)
}

/// An array as bytes: the number of dimensions, whether there is a `NULL`, the
/// type of the items, the length and first place of each dimension, and then
/// each item after its length.
fn read_array(bytes: &[u8], of: Element) -> Option<Value> {
    let mut rest = bytes;
    let mut next = || {
        let (four, after) = rest.split_first_chunk()?;
        rest = after;
        Some(i32::from_be_bytes(*four))
    };
    let (dimensions, _, sent) = (next()?, next()?, next()?);
    if dimensions == 0 {
        return Some(Array::value(of, Vec::new()));
    }
    let count = next().filter(|_| dimensions == 1)?;
    next()?;
    let mut items = Vec::new();
    for _ in 0..count {
        let (four, after) = rest.split_first_chunk()?;
        let len = i32::from_be_bytes(*four);
        if len == -1 {
            rest = after;
            items.push(Value::Null);
            continue;
        }
        let (item, after) = after.split_at_checked(usize::try_from(len).ok()?)?;
        rest = after;
        let item = read(item, BINARY_FORMAT, sent, Some(of.ty())).ok()?;
        items.push(cast(&item, of.ty()).ok()?);
    }
    rest.is_empty().then(|| Array::value(of, items))
}

fn write_array(out: &mut Vec<u8>, array: &Array) {
    let mut number = |n: i32| out.extend(n.to_be_bytes());
    number(i32::from(!array.items.is_empty()));
    number(array.items.iter().any(Value::is_null).into());
    number(oid(Some(array.of.ty())).0);
    if array.items.is_empty() {
        return;
    }
    number(array.items.len() as i32);
    number(1);
    for item in &array.items {
        let start = out.len();
        out.extend([0; 4]);
        write_bytes(out, item);
        let len = if item.is_null() { -1 } else { (out.len() - start - 4) as i32 };
        out[start..start + 4].copy_from_slice(&len.to_be_bytes());
    }
}

fn parse(text: &str, ty: Type) -> Result<Value> {
    let word = text.trim();
    let value = match ty {
        Type::Text => Some(Value::text(text)),
        Type::Integer => word.parse().ok().map(Value::Integer),
        Type::Real => word.parse().ok().filter(|r: &f64| r.is_finite()).map(Value::Real),
        Type::Decimal => Decimal::parse(word).map(Value::Decimal),
        Type::Date => date::parse(word).map(Value::Date),
        Type::Timestamp => {
            // The zone of a client that works in UTC.
            time::parse(word.strip_suffix("+00").unwrap_or(word)).map(Value::Timestamp)
        }
        Type::Interval => Interval::parse(word).map(Value::Interval),
        Type::Array(of) => {
            let parts = array::split(text)
                .ok_or_else(|| Error::new(ErrorKind::Type, format!("'{text}' is not an array")))?;
            let items = parts.into_iter().map(|part| match part {
                Some(part) => parse(&part, of.ty()),
                None => Ok(Value::Null),
            });
            Some(Array::value(of, items.collect::<Result<_>>()?))
        }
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
            return write_text(out, value);
        }
        write_bytes(out, value);
    });
}

fn write_text(out: &mut Vec<u8>, value: &Value) {
    let done = match value {
        Value::Boolean(b) => write!(out, "{}", if *b { 't' } else { 'f' }),
        Value::Real(r) => write_real(out, *r),
        Value::Array(array) => {
            let item = |value: &Value| {
                let mut text = Vec::new();
                write_text(&mut text, value);
                String::from_utf8(text).expect("it was text before")
            };
            let mut text = String::new();
            array.write(&mut text, item).expect("a text can always grow");
            out.extend(text.as_bytes());
            Ok(())
        }
        other => write!(out, "{other}"),
    };
    done.expect("a list can always grow");
}

fn write_bytes(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => {}
        Value::Array(array) => write_array(out, array),
        Value::Integer(i) => out.extend(i.to_be_bytes()),
        Value::Real(r) => out.extend(r.to_be_bytes()),
        Value::Decimal(d) => write_decimal(out, *d),
        Value::Text(text) => out.extend(text.as_bytes()),
        Value::Boolean(b) => out.push(u8::from(*b)),
        Value::Date(d) => out.extend((d - EPOCH).to_be_bytes()),
        Value::Timestamp(t) => out.extend((t - time::from_day(EPOCH)).to_be_bytes()),
        Value::Interval(i) => {
            out.extend(i.micros.to_be_bytes());
            out.extend(i.days.to_be_bytes());
            out.extend(i.months.to_be_bytes());
        }
    }
}

/// PostgreSQL sends a decimal number as digits in base 10,000, without zeros at
/// either end, and the place of the first.
fn write_decimal(out: &mut Vec<u8>, number: Decimal) {
    let places = number.scale().div_ceil(4);
    let mut rest = number.mantissa().unsigned_abs() * 10u128.pow(places * 4 - number.scale());
    let mut digits = Vec::new();
    while rest > 0 {
        digits.push((rest % 10_000) as i16);
        rest /= 10_000;
    }
    let weight = if digits.is_empty() { 0 } else { digits.len() as i16 - places as i16 - 1 };
    let zeros = digits.iter().take_while(|digit| **digit == 0).count();
    let sign = if number.signum() < 0 { MINUS } else { 0 };
    let head = [(digits.len() - zeros) as i16, weight, sign, number.scale() as i16];
    head.iter().chain(digits[zeros..].iter().rev()).for_each(|n| out.extend(n.to_be_bytes()));
}

fn read_decimal(bytes: &[u8]) -> Option<Decimal> {
    let mut numbers = bytes.chunks(2).map(|two| two.try_into().map(i16::from_be_bytes).ok());
    let mut next = || numbers.next().flatten();
    let (count, weight, sign, scale) = (next()?, next()?, next()?, next()?);
    if ![0, MINUS].contains(&sign) {
        return None;
    }
    let mut number = Decimal::ZERO;
    for place in 0..count {
        let digit = next().filter(|digit| (0..10_000).contains(digit))?;
        let power = 4 * (i32::from(weight) - i32::from(place));
        number = number.plus(Decimal::parse(&format!("{digit}e{power}"))?)?;
    }
    let number = number.round(scale.into())?;
    Some(if sign == MINUS { number.negate() } else { number })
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
            Value::Decimal(Decimal::parse("12345.60").unwrap()),
            Value::Decimal(Decimal::parse("-0.000123").unwrap()),
            Value::Decimal(Decimal::parse("9999999999999999999999999999").unwrap()),
            Value::Decimal(Decimal::ZERO),
            Value::text("ä 'x'"),
            Value::Boolean(true),
            Value::Date(0),
            Value::Timestamp(time::parse("2024-02-29 18:30:00.25").unwrap()),
            Value::Timestamp(time::MIN),
            Value::Interval(Interval::parse("1 year -3 days 04:05:06").unwrap()),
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
