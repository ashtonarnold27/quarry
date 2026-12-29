//! How values become bytes.
//!
//! There are two encodings with different goals:
//!
//! * A **record** is compact. It holds the columns of a row.
//! * A **key** sorts. Comparing two keys byte by byte gives the same answer as
//!   comparing the values, so the B+tree never needs to know about types.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::array::{Array, Element};
use crate::decimal::Decimal;
use crate::error::{Error, Result, err};
use crate::time::{self, Interval};
use crate::value::{Type, Value};

pub fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub fn varint_len(value: u64) -> usize {
    (64 - (value | 1).leading_zeros() as usize).div_ceil(7)
}

#[inline]
pub fn read_varint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    // Most numbers are short.
    if let Some(&byte) = bytes.get(*at)
        && byte < 0x80
    {
        *at += 1;
        return Ok(u64::from(byte));
    }
    read_long_varint(bytes, at)
}

fn read_long_varint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at).ok_or_else(|| err!(Corrupt, "a number is cut short"))?;
        *at += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(err!(Corrupt, "a number is too long"))
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

const NULL: u8 = 0;
const INTEGER: u8 = 1;
const REAL: u8 = 2;
const TEXT: u8 = 3;
const FALSE: u8 = 4;
const TRUE: u8 = 5;
const DATE: u8 = 6;
const DECIMAL: u8 = 7;
const TIMESTAMP: u8 = 8;
const INTERVAL: u8 = 9;
/// The number of bytes that follow, the type, and the items as in a record.
const ARRAY: u8 = 10;
/// Added to the scale of a decimal number whose mantissa takes 12 bytes.
const LONG_MANTISSA: u8 = 32;
/// Texts up to this length keep their length in the tag.
const SHORT_TEXT: u8 = 16;

/// Appends a row: the number of columns, then each value behind a tag.
pub fn encode_record<'a>(out: &mut Vec<u8>, values: impl ExactSizeIterator<Item = &'a Value>) {
    put_varint(out, values.len() as u64);
    for value in values {
        match value {
            Value::Null => out.push(NULL),
            Value::Integer(i) => {
                out.push(INTEGER);
                put_varint(out, zigzag(*i));
            }
            Value::Real(r) => {
                out.push(REAL);
                out.extend_from_slice(&r.to_le_bytes());
            }
            Value::Decimal(d) => {
                out.push(DECIMAL);
                let scale = d.scale() as u8;
                match i64::try_from(d.mantissa()) {
                    Ok(mantissa) => {
                        out.push(scale);
                        put_varint(out, zigzag(mantissa));
                    }
                    Err(_) => {
                        out.push(LONG_MANTISSA + scale);
                        out.extend_from_slice(&d.mantissa().to_le_bytes()[..12]);
                    }
                }
            }
            Value::Text(text) => {
                if text.len() < usize::from(u8::MAX - SHORT_TEXT) {
                    out.push(SHORT_TEXT + text.len() as u8);
                } else {
                    out.push(TEXT);
                    put_varint(out, text.len() as u64);
                }
                out.extend_from_slice(text.as_bytes());
            }
            Value::Boolean(b) => out.push(if *b { TRUE } else { FALSE }),
            Value::Date(d) => {
                out.push(DATE);
                put_varint(out, zigzag(i64::from(*d)));
            }
            // Eight bytes are no longer than what a time of today would need.
            Value::Timestamp(t) => {
                out.push(TIMESTAMP);
                out.extend_from_slice(&t.to_le_bytes());
            }
            Value::Interval(i) => {
                out.push(INTERVAL);
                out.extend_from_slice(&i.months.to_le_bytes());
                out.extend_from_slice(&i.days.to_le_bytes());
                out.extend_from_slice(&i.micros.to_le_bytes());
            }
            Value::Array(array) => {
                let mut items = vec![array.of as u8];
                encode_record(&mut items, array.items.iter());
                out.push(ARRAY);
                put_varint(out, items.len() as u64);
                out.extend_from_slice(&items);
            }
        }
    }
}

fn decode_array(bytes: &[u8]) -> Result<Value> {
    let (of, items) = bytes.split_first().ok_or_else(|| err!(Corrupt, "an array has no type"))?;
    let of = Element::ALL.into_iter().find(|element| *element as u8 == *of);
    let of = of.ok_or_else(|| err!(Corrupt, "an array has an unknown type"))?;
    let mut at = 0;
    let count = read_varint(items, &mut at)? as usize;
    let mut values = Vec::with_capacity(count.min(items.len()));
    for _ in 0..count {
        let value = match read_raw(items, &mut at)? {
            Raw::Array(_) => None,
            raw => Some(raw.value()?),
        };
        match value.filter(|value| value.type_of().is_none_or(|ty| ty == of.ty())) {
            Some(value) => values.push(value),
            None => return Err(err!(Corrupt, "an array has an item of another type")),
        }
    }
    Ok(Array::value(of, values))
}

fn take<'a>(bytes: &'a [u8], at: &mut usize, len: usize) -> Result<&'a [u8]> {
    let slice = at.checked_add(len).and_then(|end| bytes.get(*at..end));
    let slice = slice.ok_or_else(|| err!(Corrupt, "a value is cut short"))?;
    *at += len;
    Ok(slice)
}

fn utf8(bytes: &[u8]) -> Result<Arc<str>> {
    std::str::from_utf8(bytes).map(Arc::from).map_err(|_| err!(Corrupt, "a text is not UTF-8"))
}

/// A value as it lies in a record. Looking at one allocates nothing.
#[derive(Clone, Copy)]
pub enum Raw<'a> {
    Null,
    Integer(i64),
    Real(f64),
    Decimal(Decimal),
    Text(&'a [u8]),
    Boolean(bool),
    Date(i32),
    Timestamp(i64),
    Interval(Interval),
    Array(&'a [u8]),
    /// An array that is not in a record.
    Whole(&'a Value),
}

impl<'a> Raw<'a> {
    pub fn of(value: &'a Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Integer(i) => Self::Integer(*i),
            Value::Real(r) => Self::Real(*r),
            Value::Decimal(d) => Self::Decimal(*d),
            Value::Text(text) => Self::Text(text.as_bytes()),
            Value::Boolean(b) => Self::Boolean(*b),
            Value::Date(d) => Self::Date(*d),
            Value::Timestamp(t) => Self::Timestamp(*t),
            Value::Interval(i) => Self::Interval(*i),
            Value::Array(_) => Self::Whole(value),
        }
    }

    fn value(self) -> Result<Value> {
        Ok(match self {
            Self::Null => Value::Null,
            Self::Integer(i) => Value::Integer(i),
            Self::Real(r) => Value::Real(r),
            Self::Decimal(d) => Value::Decimal(d),
            Self::Text(raw) => Value::Text(utf8(raw)?),
            Self::Boolean(b) => Value::Boolean(b),
            Self::Date(d) => Value::Date(d),
            Self::Timestamp(t) => Value::Timestamp(t),
            Self::Interval(i) => Value::Interval(i),
            Self::Array(raw) => decode_array(raw)?,
            Self::Whole(value) => value.clone(),
        })
    }

    /// Compares as SQL does: with `NULL` there is no answer.
    #[inline]
    pub fn compare(self, other: Raw) -> Option<Ordering> {
        match (self, other) {
            (Self::Null, _) | (_, Raw::Null) => None,
            (Self::Integer(a), Raw::Integer(b)) => Some(a.cmp(&b)),
            (Self::Date(a), Raw::Date(b)) => Some(a.cmp(&b)),
            (Self::Timestamp(a), Raw::Timestamp(b)) => Some(a.cmp(&b)),
            (Self::Real(a), Raw::Real(b)) => a.partial_cmp(&b),
            (Self::Decimal(a), Raw::Decimal(b)) => Some(a.cmp(&b)),
            // The bytes of UTF-8 sort as the characters do.
            (Self::Text(a), Raw::Text(b)) => Some(<[u8]>::cmp(a, b)),
            _ => self.value().ok()?.compare(&other.value().ok()?),
        }
    }
}

#[inline]
fn read_raw<'a>(bytes: &'a [u8], at: &mut usize) -> Result<Raw<'a>> {
    let tag = take(bytes, at, 1)?[0];
    Ok(match tag {
        NULL => Raw::Null,
        INTEGER => Raw::Integer(unzigzag(read_varint(bytes, at)?)),
        REAL => {
            let raw = take(bytes, at, 8)?;
            Raw::Real(f64::from_le_bytes(raw.try_into().expect("eight bytes")))
        }
        DECIMAL => {
            let head = take(bytes, at, 1)?[0];
            let mantissa = if head < LONG_MANTISSA {
                unzigzag(read_varint(bytes, at)?).into()
            } else {
                let mut wide = [0; 16];
                wide[4..].copy_from_slice(take(bytes, at, 12)?);
                i128::from_le_bytes(wide) >> 32
            };
            let number = Decimal::exact(mantissa, (head % LONG_MANTISSA).into());
            Raw::Decimal(number.ok_or_else(|| err!(Corrupt, "a number is too long"))?)
        }
        FALSE => Raw::Boolean(false),
        TRUE => Raw::Boolean(true),
        DATE => Raw::Date(unzigzag(read_varint(bytes, at)?) as i32),
        TIMESTAMP => {
            let time = i64::from_le_bytes(take(bytes, at, 8)?.try_into().expect("eight bytes"));
            Raw::Timestamp(time.clamp(time::MIN, time::MAX))
        }
        INTERVAL => {
            let mut four = || {
                let raw = take(bytes, at, 4)?.try_into().expect("four bytes");
                Ok::<i32, Error>(i32::from_le_bytes(raw))
            };
            let (months, days) = (four()?, four()?);
            let micros = take(bytes, at, 8)?.try_into().expect("eight bytes");
            Raw::Interval(Interval { months, days, micros: i64::from_le_bytes(micros) })
        }
        ARRAY => {
            let len = read_varint(bytes, at)? as usize;
            Raw::Array(take(bytes, at, len)?)
        }
        TEXT | SHORT_TEXT.. => {
            let len = if tag == TEXT {
                read_varint(bytes, at)? as usize
            } else {
                usize::from(tag - SHORT_TEXT)
            };
            Raw::Text(take(bytes, at, len)?)
        }
        _ => return Err(err!(Corrupt, "unknown value tag {tag}")),
    })
}

/// Passes over a value in a record without looking at it. Most of a scan is
/// this, since few queries want every column.
#[inline]
fn skip_raw(bytes: &[u8], at: &mut usize) -> Result<()> {
    let cut_short = || err!(Corrupt, "a value is cut short");
    let tag = *bytes.get(*at).ok_or_else(cut_short)?;
    *at += 1;
    match tag {
        SHORT_TEXT.. => *at += usize::from(tag - SHORT_TEXT),
        DECIMAL if *bytes.get(*at).ok_or_else(cut_short)? >= LONG_MANTISSA => *at += 13,
        INTEGER | DATE | DECIMAL => {
            // The scale of a decimal number is one byte.
            *at += usize::from(tag == DECIMAL);
            while *bytes.get(*at).ok_or_else(cut_short)? >= 0x80 {
                *at += 1;
            }
            *at += 1;
        }
        REAL | TIMESTAMP => *at += 8,
        INTERVAL => *at += 16,
        NULL | FALSE | TRUE => {}
        TEXT | ARRAY => {
            let len = read_varint(bytes, at)? as usize;
            *at = at.checked_add(len).ok_or_else(cut_short)?;
        }
        _ => return Err(err!(Corrupt, "unknown value tag {tag}")),
    }
    // Whoever reads on from here finds out if this went past the end.
    Ok(())
}

pub fn decode_record(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut at = 0;
    let count = read_varint(bytes, &mut at)? as usize;
    let mut values = Vec::with_capacity(count.min(bytes.len()));
    for _ in 0..count {
        values.push(read_raw(bytes, &mut at)?.value()?);
    }
    Ok(values)
}

/// Reads the columns named in `wanted`, which must be in rising order.
///
/// Gives none for a column that was added to the table after the row was
/// written.
pub fn decode_columns(
    bytes: &[u8],
    wanted: &[usize],
    mut each: impl FnMut(usize, Option<Value>),
) -> Result<()> {
    let mut at = 0;
    let count = read_varint(bytes, &mut at)? as usize;
    let mut column = 0;
    for (slot, &want) in wanted.iter().enumerate() {
        while column < want.min(count) {
            skip_raw(bytes, &mut at)?;
            column += 1;
        }
        if want < count {
            each(slot, Some(read_raw(bytes, &mut at)?.value()?));
            column += 1;
        } else {
            each(slot, None);
        }
    }
    Ok(())
}

/// Looks at columns, in rising order, until `check` says no. A column that was
/// added after the row was written comes as none.
pub fn check_columns<'a, T>(
    bytes: &'a [u8],
    checks: &[(usize, T)],
    mut check: impl FnMut(usize, &T, Option<Raw<'a>>) -> Result<bool>,
) -> Result<bool> {
    let mut at = 0;
    let count = read_varint(bytes, &mut at)? as usize;
    let (mut column, mut last) = (0, Raw::Null);
    for (want, test) in checks {
        while column < *want && column < count {
            skip_raw(bytes, &mut at)?;
            column += 1;
        }
        if column == *want && column < count {
            last = read_raw(bytes, &mut at)?;
            column += 1;
        }
        if !check(*want, test, (*want < count).then_some(last))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Appends a value so that keys sort as values do.
pub fn encode_key(out: &mut Vec<u8>, value: &Value) {
    if value.is_null() {
        out.push(0);
        return;
    }
    out.push(1);
    match value {
        Value::Null => {}
        // Flipping the sign bit puts negative numbers before positive ones.
        Value::Integer(i) => out.extend_from_slice(&rowid_key(*i)),
        Value::Real(r) => {
            // Bigger negative reals have bigger bits, so flip all of theirs.
            let bits = (r + 0.0).to_bits();
            let flipped = if bits >> 63 == 1 { !bits } else { bits ^ (1 << 63) };
            out.extend_from_slice(&flipped.to_be_bytes());
        }
        Value::Decimal(d) => out.extend_from_slice(&d.sort_key()),
        Value::Text(text) => {
            // A text ends with 00 00, and a 00 inside it becomes 00 FF, so "a"
            // sorts before "ab" whatever follows it in the key.
            for &byte in text.as_bytes() {
                out.push(byte);
                if byte == 0 {
                    out.push(0xFF);
                }
            }
            out.extend_from_slice(&[0, 0]);
        }
        Value::Boolean(b) => out.push(u8::from(*b)),
        Value::Date(d) => out.extend_from_slice(&((*d as u32) ^ (1 << 31)).to_be_bytes()),
        Value::Timestamp(t) => out.extend_from_slice(&rowid_key(*t)),
        // Equal intervals such as one day and 24 hours have the same key.
        Value::Interval(i) => {
            out.extend_from_slice(&(i.length() + (1 << 95)).to_be_bytes()[4..]);
        }
        // A 1 before each item, a 2 for each NULL and a 0 at the end, so that
        // the shorter of two arrays with the same beginning comes first.
        Value::Array(array) => {
            for item in &array.items {
                if item.is_null() {
                    out.push(2);
                } else {
                    encode_key(out, item);
                }
            }
            out.push(0);
        }
    }
}

/// The same, but with all bits flipped if the value is one that `falls`, so
/// that such keys sort the other way round.
pub fn encode_part(out: &mut Vec<u8>, value: &Value, falls: bool) {
    let start = out.len();
    encode_key(out, value);
    if falls {
        out[start..].iter_mut().for_each(|byte| *byte = !*byte);
    }
}

/// The inverse of `encode_key`.
pub fn decode_key(bytes: &[u8], at: &mut usize, ty: Type) -> Result<Value> {
    decode_part(bytes, at, ty, false)
}

/// The inverse of `encode_part`.
pub fn decode_part(bytes: &[u8], at: &mut usize, ty: Type, falls: bool) -> Result<Value> {
    let flip = if falls { 0xFF } else { 0 };
    if take(bytes, at, 1)?[0] ^ flip == 0 {
        return Ok(Value::Null);
    }
    let whole = if falls { u64::MAX } else { 0 };
    let mut eight = || {
        let bytes = take(bytes, at, 8)?.try_into().expect("eight bytes");
        Ok::<u64, Error>(u64::from_be_bytes(bytes) ^ whole)
    };
    Ok(match ty {
        Type::Integer => Value::Integer((eight()? ^ (1 << 63)) as i64),
        Type::Real => {
            let bits = eight()?;
            let bits = if bits >> 63 == 1 { bits ^ (1 << 63) } else { !bits };
            Value::Real(f64::from_bits(bits))
        }
        Type::Timestamp => Value::Timestamp((eight()? ^ (1 << 63)) as i64),
        Type::Interval => {
            let mut key = [0; 16];
            key[4..].copy_from_slice(take(bytes, at, 12)?);
            key[4..].iter_mut().for_each(|byte| *byte ^= flip);
            let interval = Interval::from_length(i128::from_be_bytes(key) - (1 << 95));
            Value::Interval(interval.ok_or_else(|| err!(Corrupt, "an interval is too long"))?)
        }
        Type::Decimal => {
            let mut key: [u8; 24] = take(bytes, at, 24)?.try_into().expect("24 bytes");
            key.iter_mut().for_each(|byte| *byte ^= flip);
            let number = Decimal::from_sort_key(key);
            Value::Decimal(number.ok_or_else(|| err!(Corrupt, "a number is too long"))?)
        }
        Type::Boolean => Value::Boolean(take(bytes, at, 1)?[0] ^ flip == 1),
        Type::Array(of) => {
            let mut items = Vec::new();
            loop {
                match take(bytes, at, 1)?[0] ^ flip {
                    0 => break,
                    2 => items.push(Value::Null),
                    _ => {
                        *at -= 1;
                        items.push(decode_part(bytes, at, of.ty(), falls)?);
                    }
                }
            }
            Array::value(of, items)
        }
        Type::Date => {
            let raw = u32::from_be_bytes(take(bytes, at, 4)?.try_into().expect("four bytes"));
            Value::Date((raw ^ whole as u32 ^ (1 << 31)) as i32)
        }
        Type::Text => {
            let mut text = Vec::new();
            loop {
                let byte = take(bytes, at, 1)?[0] ^ flip;
                if byte == 0 && take(bytes, at, 1)?[0] ^ flip == 0 {
                    break;
                }
                text.push(byte);
            }
            Value::Text(utf8(&text)?)
        }
    })
}

/// Passes over a value in a key.
pub fn skip_part(bytes: &[u8], at: &mut usize, ty: Type, falls: bool) -> Result<()> {
    let zero = if falls { 0xFF } else { 0 };
    if take(bytes, at, 1)?[0] == zero {
        return Ok(());
    }
    let len = match ty {
        Type::Integer | Type::Real | Type::Timestamp => 8,
        Type::Interval => 12,
        Type::Decimal => 24,
        Type::Date => 4,
        Type::Boolean => 1,
        Type::Array(of) => loop {
            match take(bytes, at, 1)?[0] ^ zero {
                0 => return Ok(()),
                2 => {}
                _ => {
                    *at -= 1;
                    skip_part(bytes, at, of.ty(), falls)?;
                }
            }
        },
        Type::Text => {
            // A pair 00 FF is a part of the text, and 00 00 is its end.
            loop {
                if take(bytes, at, 1)?[0] == zero && take(bytes, at, 1)?[0] == zero {
                    return Ok(());
                }
            }
        }
    };
    take(bytes, at, len).map(drop)
}

pub fn rowid_key(rowid: i64) -> [u8; 8] {
    ((rowid as u64) ^ (1 << 63)).to_be_bytes()
}

pub fn key_rowid(key: &[u8]) -> Result<i64> {
    let raw: [u8; 8] = key.try_into().map_err(|_| err!(Corrupt, "a row id is not 8 bytes"))?;
    Ok((u64::from_be_bytes(raw) ^ (1 << 63)) as i64)
}

/// The smallest key greater than every key that starts with `prefix`, or none
/// when there is no such key.
pub fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let last = prefix.iter().rposition(|&b| b != 0xFF)?;
    let mut end = prefix[..=last].to_vec();
    end[last] += 1;
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn value(ty: Type) -> BoxedStrategy<Value> {
        let some = match ty {
            Type::Integer => any::<i64>().prop_map(Value::Integer).boxed(),
            Type::Real => any::<f64>()
                .prop_filter("no NaN", |r| !r.is_nan())
                .prop_map(|r| Value::Real(r + 0.0))
                .boxed(),
            Type::Decimal => (any::<i128>(), 0..=28u32, 0..=28u32)
                .prop_map(|(n, digits, scale)| {
                    let mantissa = n % 10i128.pow(digits).max(1);
                    Value::Decimal(Decimal::exact(mantissa, scale).unwrap())
                })
                .boxed(),
            Type::Text => proptest::collection::vec(
                prop_oneof![Just('\0'), Just('a'), Just('b'), any::<char>()],
                0..12,
            )
            .prop_map(|c| Value::text(c.into_iter().collect::<String>()))
            .boxed(),
            Type::Boolean => any::<bool>().prop_map(Value::Boolean).boxed(),
            Type::Date => any::<i32>().prop_map(Value::Date).boxed(),
            Type::Timestamp => (time::MIN..=time::MAX).prop_map(Value::Timestamp).boxed(),
            Type::Interval => (any::<i16>(), any::<i16>(), any::<i32>())
                .prop_map(|(months, days, seconds)| {
                    let micros = i64::from(seconds) * time::SECOND;
                    let (months, days) = (months.into(), days.into());
                    Value::Interval(Interval { months, days, micros })
                })
                .boxed(),
            Type::Array(of) => proptest::collection::vec(value(of.ty()), 0..4)
                .prop_map(move |items| Array::value(of, items))
                .boxed(),
        };
        prop_oneof![1 => Just(Value::Null), 6 => some].boxed()
    }

    fn any_type() -> impl Strategy<Value = Type> {
        prop_oneof![
            Just(Type::Integer),
            Just(Type::Real),
            Just(Type::Decimal),
            Just(Type::Text),
            Just(Type::Boolean),
            Just(Type::Date),
            Just(Type::Timestamp),
            Just(Type::Interval),
            proptest::sample::select(&Element::ALL[..]).prop_map(Type::Array),
        ]
    }

    fn pair() -> impl Strategy<Value = (Type, [Value; 2], [Value; 2])> {
        any_type().prop_flat_map(|ty| (Just(ty), [value(ty), value(ty)], [value(ty), value(ty)]))
    }

    fn key(values: &[Value], falls: bool) -> Vec<u8> {
        let mut out = Vec::new();
        values.iter().for_each(|v| encode_part(&mut out, v, falls));
        out
    }

    proptest! {
        #[test]
        fn keys_sort_like_values((_, a, b) in pair()) {
            prop_assert_eq!(key(&a, false).cmp(&key(&b, false)), a.cmp(&b));
            prop_assert_eq!(key(&a, true).cmp(&key(&b, true)), b.cmp(&a));
        }

        #[test]
        fn keys_read_back((ty, a, _) in pair(), falls in any::<bool>()) {
            let bytes = key(&a, falls);
            let mut at = 0;
            prop_assert_eq!(&decode_part(&bytes, &mut at, ty, falls).unwrap(), &a[0]);
            prop_assert_eq!(&decode_part(&bytes, &mut at, ty, falls).unwrap(), &a[1]);
            prop_assert_eq!(at, bytes.len());
            at = 0;
            skip_part(&bytes, &mut at, ty, falls).unwrap();
            skip_part(&bytes, &mut at, ty, falls).unwrap();
            prop_assert_eq!(at, bytes.len());
        }

        #[test]
        fn records_read_back(row in proptest::collection::vec(any_type().prop_flat_map(value), 0..9)) {
            let mut bytes = Vec::new();
            encode_record(&mut bytes, row.iter());
            prop_assert_eq!(&decode_record(&bytes).unwrap(), &row);
            let wanted: Vec<usize> = (0..row.len() + 2).step_by(2).collect();
            let mut seen = Vec::new();
            decode_columns(&bytes, &wanted, |_, v| seen.push(v)).unwrap();
            let expected: Vec<_> = wanted.iter().map(|&i| row.get(i).cloned()).collect();
            prop_assert_eq!(seen, expected);
        }

        #[test]
        fn damaged_records_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..40)) {
            let _ = decode_record(&bytes);
        }

        #[test]
        fn varints_have_the_predicted_length(value in any::<u64>()) {
            let mut out = Vec::new();
            put_varint(&mut out, value);
            prop_assert_eq!(out.len(), varint_len(value));
            prop_assert_eq!(read_varint(&out, &mut 0).unwrap(), value);
        }
    }
}
