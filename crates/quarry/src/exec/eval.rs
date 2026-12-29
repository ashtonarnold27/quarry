//! Computes the value of an expression for one row.

use std::borrow::Cow;
use std::cmp::Ordering;

use super::func::{Function, MAX_TEXT, too_long};
use crate::array::{self, Array};
use crate::date;
use crate::decimal::Decimal;
use crate::error::{Result, err, fail};
use crate::plan::Scalar;
use crate::sql::ast::BinaryOp;
use crate::time;
use crate::value::{Type, Value};

/// What an expression may need besides its row.
pub trait Env {
    fn outer(&self, slot: usize) -> Value;
    fn subplan(&self, index: usize, row: &[Value]) -> Result<Value>;
    /// From 0 up to 1.
    fn random(&self) -> f64;
    /// Microseconds since 1970-01-01 when the transaction began.
    fn now(&self) -> i64;
}

/// For expressions that depend on nothing.
pub struct NoEnv;

impl Env for NoEnv {
    fn outer(&self, _: usize) -> Value {
        unreachable!("constants have no outer query")
    }

    fn subplan(&self, _: usize, _: &[Value]) -> Result<Value> {
        unreachable!("constants have no subqueries")
    }

    fn random(&self) -> f64 {
        unreachable!("random() is not constant")
    }

    fn now(&self) -> i64 {
        unreachable!("now() is not constant")
    }
}

fn boolean(value: Option<bool>) -> Value {
    value.map_or(Value::Null, Value::Boolean)
}

fn truth(value: &Value) -> Option<bool> {
    if let Value::Boolean(b) = value { Some(*b) } else { None }
}

impl Scalar {
    /// A reference where the value exists already, to save copying it.
    fn peek<'a>(&'a self, row: &'a [Value], env: &dyn Env) -> Result<Cow<'a, Value>> {
        match self {
            Self::Slot(slot) => Ok(Cow::Borrowed(&row[*slot])),
            Self::Const(value) => Ok(Cow::Borrowed(value)),
            _ => self.eval(row, env).map(Cow::Owned),
        }
    }

    pub fn is_true(&self, row: &[Value], env: &dyn Env) -> Result<bool> {
        Ok(self.eval(row, env)?.is_true())
    }

    pub fn eval(&self, row: &[Value], env: &dyn Env) -> Result<Value> {
        match self {
            Self::Const(value) => Ok(value.clone()),
            Self::Slot(slot) => Ok(row[*slot].clone()),
            Self::Param(index, _) => unreachable!("parameter ${} was not filled in", index + 1),
            Self::Outer(slot) => Ok(env.outer(*slot)),
            Self::Column(id) => unreachable!("column {id} was not resolved"),
            Self::Subquery(_) => unreachable!("the subquery has no plan"),
            Self::SubPlan(index) => env.subplan(*index, row),
            Self::Binary { op: BinaryOp::And, left, right } => {
                let left = truth(&*left.peek(row, env)?);
                if left == Some(false) {
                    return Ok(Value::Boolean(false));
                }
                Ok(boolean(match (left, truth(&*right.peek(row, env)?)) {
                    (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                }))
            }
            Self::Binary { op: BinaryOp::Or, left, right } => {
                let left = truth(&*left.peek(row, env)?);
                if left == Some(true) {
                    return Ok(Value::Boolean(true));
                }
                Ok(boolean(match (left, truth(&*right.peek(row, env)?)) {
                    (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                }))
            }
            Self::Binary { op, left, right } => {
                binary(*op, &*left.peek(row, env)?, &*right.peek(row, env)?)
            }
            Self::Not(expr) => Ok(boolean(truth(&*expr.peek(row, env)?).map(|b| !b))),
            Self::Negate(expr) => match &*expr.peek(row, env)? {
                Value::Integer(i) => Ok(Value::Integer(i.checked_neg().ok_or_else(overflow)?)),
                Value::Real(r) => Ok(Value::Real(0.0 - r)),
                Value::Decimal(d) => Ok(Value::Decimal(d.negate())),
                Value::Interval(i) => i.negate().map(Value::Interval).ok_or_else(too_far),
                _ => Ok(Value::Null),
            },
            Self::IsNull(expr) => Ok(Value::Boolean(expr.peek(row, env)?.is_null())),
            Self::Like { expr, pattern, ignore_case } => {
                match (&*expr.peek(row, env)?, &*pattern.peek(row, env)?) {
                    (Value::Text(text), Value::Text(pattern)) => {
                        Ok(Value::Boolean(if *ignore_case {
                            like(&text.to_lowercase(), &pattern.to_lowercase())
                        } else {
                            like(text, pattern)
                        }))
                    }
                    _ => Ok(Value::Null),
                }
            }
            Self::InList { expr, list } => {
                let value = expr.peek(row, env)?;
                let mut unknown = value.is_null();
                for item in list {
                    match value.compare(&*item.peek(row, env)?) {
                        Some(Ordering::Equal) => return Ok(Value::Boolean(true)),
                        Some(_) => {}
                        None => unknown = true,
                    }
                }
                Ok(boolean(if unknown { None } else { Some(false) }))
            }
            Self::Case { branches, otherwise } => {
                for (when, then) in branches {
                    if when.is_true(row, env)? {
                        return then.eval(row, env);
                    }
                }
                otherwise.eval(row, env)
            }
            Self::Cast(expr, ty) => cast(&*expr.peek(row, env)?, *ty),
            Self::Call(Function::Coalesce, args) => {
                for arg in args {
                    let value = arg.eval(row, env)?;
                    if !value.is_null() {
                        return Ok(value);
                    }
                }
                Ok(Value::Null)
            }
            Self::Call(function, args) => {
                let args: Result<Vec<_>> = args.iter().map(|a| a.eval(row, env)).collect();
                function.call(&args?, env)
            }
        }
    }
}

fn overflow() -> crate::error::Error {
    err!(Runtime, "integer overflow")
}

fn day(value: Option<i64>) -> Result<Value> {
    let limits = i64::from(date::MIN)..=i64::from(date::MAX);
    match value.filter(|day| limits.contains(day)) {
        Some(day) => Ok(Value::Date(day as i32)),
        None => fail!(Runtime, "the date is out of range"),
    }
}

pub fn too_far() -> crate::error::Error {
    err!(Runtime, "the interval is out of range")
}

fn moment(value: Option<i64>) -> Result<Value> {
    value.map(Value::Timestamp).ok_or_else(|| err!(Runtime, "the time is out of range"))
}

/// Every operator except `AND` and `OR`, which may skip their right side.
fn binary(op: BinaryOp, left: &Value, right: &Value) -> Result<Value> {
    use BinaryOp::*;
    match op {
        IsDistinct => return Ok(Value::Boolean(left != right)),
        IsNotDistinct => return Ok(Value::Boolean(left == right)),
        _ => {}
    }
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    let order = || left.cmp(right);
    let result = match op {
        Eq => order().is_eq(),
        NotEq => order().is_ne(),
        Less => order().is_lt(),
        LessEq => order().is_le(),
        Greater => order().is_gt(),
        GreaterEq => order().is_ge(),
        Concat => {
            let text = format!("{left}{right}");
            if text.len() > MAX_TEXT {
                fail!(Runtime, "the joined text would be too long");
            }
            return Ok(Value::text(text));
        }
        _ => return arithmetic(op, left, right),
    };
    Ok(Value::Boolean(result))
}

fn arithmetic(op: BinaryOp, left: &Value, right: &Value) -> Result<Value> {
    use BinaryOp::*;
    let zero = || err!(Runtime, "division by zero");
    match (left, right) {
        (Value::Integer(a), Value::Integer(b)) => {
            if *b == 0 && matches!(op, Divide | Modulo) {
                return Err(zero());
            }
            let result = match op {
                Add => a.checked_add(*b),
                Subtract => a.checked_sub(*b),
                Multiply => a.checked_mul(*b),
                Divide => a.checked_div(*b),
                // The remainder of the smallest integer and -1 is 0, although
                // the quotient does not fit.
                _ => Some(a.wrapping_rem(*b)),
            };
            result.map(Value::Integer).ok_or_else(overflow)
        }
        (Value::Real(a), Value::Real(b)) => {
            if *b == 0.0 && matches!(op, Divide | Modulo) {
                return Err(zero());
            }
            let result = match op {
                Add => a + b,
                Subtract => a - b,
                Multiply => a * b,
                Divide => a / b,
                _ => a % b,
            };
            if !result.is_finite() {
                fail!(Runtime, "the result is out of range");
            }
            Ok(Value::Real(result + 0.0))
        }
        (Value::Decimal(a), Value::Decimal(b)) => {
            if b.is_zero() && matches!(op, Divide | Modulo) {
                return Err(zero());
            }
            let result = match op {
                Add => a.plus(*b),
                Subtract => a.minus(*b),
                Multiply => a.times(*b),
                Divide => a.over(*b),
                _ => a.remainder(*b),
            };
            result.map(Value::Decimal).ok_or_else(too_long)
        }
        (Value::Timestamp(a), Value::Interval(b)) if op == Add => moment(b.after(*a)),
        (Value::Interval(a), Value::Timestamp(b)) if op == Add => moment(a.after(*b)),
        (Value::Timestamp(a), Value::Interval(b)) => {
            moment(b.negate().ok_or_else(too_far)?.after(*a))
        }
        (Value::Timestamp(a), Value::Timestamp(b)) => {
            Ok(Value::Interval(time::Interval::between(*b, *a)))
        }
        (Value::Interval(a), Value::Interval(b)) => {
            let b = if op == Add { Some(*b) } else { b.negate() };
            b.and_then(|b| a.plus(b)).map(Value::Interval).ok_or_else(too_far)
        }
        (Value::Interval(a), Value::Real(b)) | (Value::Real(b), Value::Interval(a)) => {
            if op == Divide && *b == 0.0 {
                return Err(zero());
            }
            let result = if op == Divide { a.over(*b) } else { a.times(*b) };
            result.map(Value::Interval).ok_or_else(too_far)
        }
        (Value::Date(a), Value::Integer(b)) if op == Add => day(i64::from(*a).checked_add(*b)),
        (Value::Integer(a), Value::Date(b)) if op == Add => day(i64::from(*b).checked_add(*a)),
        (Value::Date(a), Value::Integer(b)) => day(i64::from(*a).checked_sub(*b)),
        (Value::Date(a), Value::Date(b)) => Ok(Value::Integer(i64::from(*a) - i64::from(*b))),
        _ => fail!(Type, "cannot compute {left} {} {right}", op.symbol()),
    }
}

pub fn cast(value: &Value, to: Type) -> Result<Value> {
    let wrong = || err!(Runtime, "'{value}' cannot be read as {to}");
    Ok(match (value, to) {
        (Value::Null, _) => Value::Null,
        (Value::Integer(i), Type::Real) => Value::Real(*i as f64),
        (Value::Real(r), Type::Integer) => {
            let rounded = r.round();
            // Both limits are exact as reals, unlike the largest integer.
            if !(-(2f64.powi(63))..2f64.powi(63)).contains(&rounded) {
                return Err(overflow());
            }
            Value::Integer(rounded as i64)
        }
        (Value::Decimal(d), Type::Integer) => Value::Integer(d.to_integer().ok_or_else(overflow)?),
        (Value::Decimal(d), Type::Real) => Value::Real(d.to_real()),
        (Value::Integer(i), Type::Decimal) => Value::Decimal((*i).into()),
        (Value::Real(r), Type::Decimal) => {
            Value::Decimal(Decimal::from_real(*r).ok_or_else(too_long)?)
        }
        (Value::Text(text), Type::Decimal) => {
            Value::Decimal(Decimal::parse(text).ok_or_else(wrong)?)
        }
        (Value::Boolean(b), Type::Integer) => Value::Integer(i64::from(*b)),
        (Value::Integer(i), Type::Boolean) => Value::Boolean(*i != 0),
        (Value::Text(text), Type::Integer) => {
            Value::Integer(text.trim().parse().map_err(|_| wrong())?)
        }
        (Value::Text(text), Type::Real) => {
            let real: f64 = text.trim().parse().map_err(|_| wrong())?;
            if !real.is_finite() {
                return Err(wrong());
            }
            Value::Real(real + 0.0)
        }
        (Value::Text(text), Type::Timestamp) => {
            Value::Timestamp(time::parse(text).ok_or_else(wrong)?)
        }
        (Value::Text(text), Type::Interval) => {
            Value::Interval(time::Interval::parse(text).ok_or_else(wrong)?)
        }
        (Value::Date(day), Type::Timestamp) => Value::Timestamp(time::from_day(*day)),
        (Value::Timestamp(at), Type::Date) => Value::Date(time::split(*at).0),
        (Value::Text(text), Type::Date) if text.contains(':') => {
            Value::Date(time::split(time::parse(text).ok_or_else(wrong)?).0)
        }
        (Value::Text(text), Type::Date) => Value::Date(date::parse(text).ok_or_else(wrong)?),
        (Value::Text(text), Type::Boolean) => match text.trim().to_lowercase().as_str() {
            "true" | "t" | "yes" | "1" => Value::Boolean(true),
            "false" | "f" | "no" | "0" => Value::Boolean(false),
            _ => return Err(wrong()),
        },
        (_, Type::Text) => {
            if matches!(value, Value::Text(_)) {
                value.clone()
            } else {
                Value::text(value.to_string())
            }
        }
        _ if value.type_of() == Some(to) => value.clone(),
        (Value::Text(text), Type::Array(of)) => {
            let parts = array::split(text)
                .ok_or_else(|| wrong().hint("arrays are written as ARRAY[1, 2] or '{1,2}'"))?;
            let item = |part: Option<String>| match part {
                Some(text) => cast(&Value::text(text), of.ty()),
                None => Ok(Value::Null),
            };
            Array::value(of, parts.into_iter().map(item).collect::<Result<_>>()?)
        }
        (Value::Array(array), Type::Array(of)) => {
            let items = array.items.iter().map(|item| cast(item, of.ty()));
            Array::value(of, items.collect::<Result<_>>()?)
        }
        _ => fail!(Type, "{value} cannot become {to}"),
    })
}

/// Whether a cast between two types can ever work.
pub fn can_cast(from: Type, to: Type) -> bool {
    use Type::*;
    from == to
        || from == Text
        || to == Text
        || from.is_numeric() && to.is_numeric()
        || matches!(
            (from, to),
            (Integer, Boolean) | (Boolean, Integer) | (Date, Timestamp) | (Timestamp, Date)
        )
        || matches!((from, to), (Array(from), Array(to)) if can_cast(from.ty(), to.ty()))
}

/// Matches a pattern where `%` is any text and `_` any character. A backslash
/// takes away the meaning of the next character.
///
/// On a mismatch it goes back only to the last `%`, because if a match exists
/// at all, one exists in which every earlier `%` is as short as it was found.
pub fn like(text: &str, pattern: &str) -> bool {
    if pattern.bytes().any(|b| b == b'_' || b == b'\\') {
        like_by_characters(text, pattern)
    } else {
        like_by_parts(text.as_bytes(), pattern.as_bytes())
    }
}

/// The same for a text that nobody has looked at yet.
pub fn like_bytes(text: &[u8], pattern: &str) -> Result<bool> {
    if pattern.bytes().any(|b| b == b'_' || b == b'\\') {
        let text = std::str::from_utf8(text);
        let text = text.map_err(|_| err!(Corrupt, "a text is not valid UTF-8"))?;
        Ok(like_by_characters(text, pattern))
    } else {
        Ok(like_by_parts(text, pattern.as_bytes()))
    }
}

/// Without `_` the parts between the `%` must follow one another. In UTF-8 no
/// character looks like a piece of another, so bytes will do.
fn like_by_parts(mut text: &[u8], pattern: &[u8]) -> bool {
    let mut parts = pattern.split(|b| *b == b'%');
    let first = parts.next().unwrap_or_default();
    let Some(rest) = text.strip_prefix(first) else { return false };
    text = rest;
    let Some(last) = parts.next_back() else { return text.is_empty() };
    let Some(middle) = text.strip_suffix(last) else { return false };
    text = middle;
    parts.all(|part| match find(text, part) {
        Some(at) => {
            text = &text[at + part.len()..];
            true
        }
        None => false,
    })
}

fn find(text: &[u8], part: &[u8]) -> Option<usize> {
    let [first, .., last] = part else {
        return match part {
            [] => Some(0),
            [one] => text.iter().position(|b| b == one),
            _ => unreachable!("covered above"),
        };
    };
    // Two bytes tell nearly all places apart, so the rest is rarely compared.
    let ends = text.get(part.len() - 1..)?;
    let mut places = text.iter().zip(ends).enumerate();
    places.find_map(|(at, (a, b))| {
        (a == first && b == last && text[at..at + part.len()] == *part).then_some(at)
    })
}

fn like_by_characters(text: &str, pattern: &str) -> bool {
    let (mut text, mut pattern) = (text.chars(), pattern.chars());
    let mut retry: Option<(std::str::Chars, std::str::Chars)> = None;
    loop {
        let before = text.clone();
        let matched = match pattern.next() {
            None => text.next().is_none(),
            Some('%') => {
                retry = Some((before, pattern.clone()));
                continue;
            }
            Some('_') => text.next().is_some(),
            Some('\\') => {
                let literal = pattern.next().unwrap_or('\\');
                text.next() == Some(literal)
            }
            Some(c) => text.next() == Some(c),
        };
        if matched {
            if text.as_str().is_empty() && pattern.as_str().is_empty() {
                return true;
            }
            continue;
        }
        let Some((from, rest)) = &mut retry else { return false };
        if from.next().is_none() {
            return false;
        }
        text = from.clone();
        pattern = rest.clone();
    }
}

/// The fixed text that a pattern starts with, and whether `%` alone follows.
pub fn like_prefix(pattern: &str) -> (String, bool) {
    let mut prefix = String::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => return (prefix, chars.as_str().is_empty()),
            '_' => return (prefix, false),
            '\\' => prefix.push(chars.next().unwrap_or('\\')),
            c => prefix.push(c),
        }
    }
    (prefix, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition of LIKE, written for clarity and not for speed.
    fn slow_like(text: &[char], pattern: &[char]) -> bool {
        match pattern {
            [] => text.is_empty(),
            ['%', rest @ ..] => (0..=text.len()).any(|i| slow_like(&text[i..], rest)),
            ['_', rest @ ..] => !text.is_empty() && slow_like(&text[1..], rest),
            [c, rest @ ..] => text.first() == Some(c) && slow_like(&text[1..], rest),
        }
    }

    #[test]
    fn like_agrees_with_its_definition() {
        let words = |alphabet: &[char], longest: u32| -> Vec<Vec<char>> {
            let mut all = vec![vec![]];
            let mut last = all.clone();
            for _ in 0..longest {
                last = last
                    .iter()
                    .flat_map(|w| alphabet.iter().map(move |c| [&w[..], &[*c]].concat()))
                    .collect();
                all.extend(last.clone());
            }
            all
        };
        let texts = words(&['a', 'b'], 5);
        for pattern in words(&['a', 'b', '%', '_'], 4) {
            let p: String = pattern.iter().collect();
            for text in &texts {
                let t: String = text.iter().collect();
                let expected = slow_like(text, &pattern);
                assert_eq!(like(&t, &p), expected, "{t} LIKE {p}");
                assert_eq!(like_by_characters(&t, &p), expected, "{t} LIKE {p}");
                assert_eq!(like_bytes(t.as_bytes(), &p).unwrap(), expected, "{t} LIKE {p}");
            }
        }
        assert!(like("50%", "50\\%") && !like("505", "50\\%"));
        assert!(like("", "") && like("", "%") && !like("", "_"));
    }

    #[test]
    fn arithmetic_never_wraps_around() {
        let max = Value::Integer(i64::MAX);
        let one = Value::Integer(1);
        assert!(binary(BinaryOp::Add, &max, &one).is_err());
        let min = Value::Integer(i64::MIN);
        let minus = Value::Integer(-1);
        assert!(binary(BinaryOp::Divide, &min, &minus).is_err());
        assert_eq!(binary(BinaryOp::Modulo, &min, &minus).unwrap(), Value::Integer(0));
        assert!(cast(&Value::Real(9.3e18), Type::Integer).is_err());
        assert_eq!(cast(&Value::Real(2.5), Type::Integer).unwrap(), Value::Integer(3));
    }
}
