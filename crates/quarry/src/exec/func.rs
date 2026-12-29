//! The built-in functions.

use std::sync::Arc;

use super::eval::Env;
use crate::date;
use crate::decimal::{Decimal, MAX_DIGITS};
use crate::error::{Error, Result, err, fail};
use crate::time::{self, Interval, weekday};
use crate::value::{Type, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    Abs,
    Ceil,
    Coalesce,
    DateTrunc,
    Day,
    DayOfWeek,
    DayOfYear,
    Epoch,
    Exp,
    Floor,
    Greatest,
    Hour,
    Instr,
    Least,
    Left,
    Length,
    Ln,
    Lower,
    Lpad,
    Ltrim,
    Minute,
    Month,
    Now,
    Nullif,
    Numeric,
    Power,
    Quarter,
    Raise,
    Random,
    Repeat,
    Replace,
    Reverse,
    Right,
    Round,
    Rpad,
    Rtrim,
    Second,
    Sign,
    SplitPart,
    Sqrt,
    StartsWith,
    Substr,
    ToChar,
    Trim,
    Trunc,
    TypeOf,
    Upper,
    Week,
    Weekday,
    Year,
}

/// What a function takes: a list of types, of which the last `optional` may be
/// left out. `Any` stands for one type that all such arguments share.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    Is(Type),
    /// Any number, unchanged.
    Number,
    /// A real or a decimal number, unchanged. An integer becomes a real.
    Fraction,
    /// A date, a time or an interval, unchanged.
    Moment,
    Any,
}

pub struct Signature {
    pub function: Function,
    pub name: &'static str,
    pub args: &'static [Arg],
    pub optional: usize,
    /// The last argument can be repeated.
    pub variadic: bool,
    pub about: &'static str,
}

const TEXT: Arg = Arg::Is(Type::Text);
const INTEGER: Arg = Arg::Is(Type::Integer);
const REAL: Arg = Arg::Is(Type::Real);

macro_rules! functions {
    ($($function:ident $name:literal [$($arg:expr),*] $optional:literal $variadic:literal $about:literal;)*) => {
        &[$(Signature {
            function: Function::$function,
            name: $name,
            args: &[$($arg),*],
            optional: $optional,
            variadic: $variadic,
            about: $about,
        }),*]
    };
}

pub const FUNCTIONS: &[Signature] = functions! {
    Abs "abs" [Arg::Number] 0 false "The number without its sign";
    Ceil "ceil" [Arg::Fraction] 0 false "The next whole number up";
    Coalesce "coalesce" [Arg::Any] 0 true "The first argument that is not NULL";
    DateTrunc "date_trunc" [TEXT, Arg::Moment] 0 false "The start of the 'minute', 'hour', 'day', 'week', 'month', 'quarter' or 'year'";
    Day "day" [Arg::Moment] 0 false "The day of the month";
    DayOfWeek "dow" [Arg::Moment] 0 false "The day of the week, from 0 for Sunday to 6";
    DayOfYear "doy" [Arg::Moment] 0 false "The day of the year, from 1";
    Epoch "epoch" [Arg::Moment] 0 false "The seconds since 1970-01-01, or the seconds of an interval";
    Exp "exp" [REAL] 0 false "e raised to a power";
    Floor "floor" [Arg::Fraction] 0 false "The next whole number down";
    Greatest "greatest" [Arg::Any] 0 true "The largest argument, ignoring NULL";
    Hour "hour" [Arg::Moment] 0 false "The hour, from 0 to 23";
    Instr "instr" [TEXT, TEXT] 0 false "Where the second text begins in the first, or 0";
    Least "least" [Arg::Any] 0 true "The smallest argument, ignoring NULL";
    Left "left" [TEXT, INTEGER] 0 false "So many characters from the start, or all but so many if the number is negative";
    Length "length" [TEXT] 0 false "The number of characters";
    Ln "ln" [REAL] 0 false "The natural logarithm";
    Lower "lower" [TEXT] 0 false "The text in lower case";
    Lpad "lpad" [TEXT, INTEGER, TEXT] 1 false "The text filled up at the start to a length";
    Ltrim "ltrim" [TEXT, TEXT] 1 false "The text without spaces, or other characters, at the start";
    Minute "minute" [Arg::Moment] 0 false "The minute, from 0 to 59";
    Month "month" [Arg::Moment] 0 false "The month, from 1 to 12";
    Now "now" [] 0 false "The date and time in UTC when the transaction began";
    Nullif "nullif" [Arg::Any, Arg::Any] 0 false "NULL if both are equal, otherwise the first";
    Numeric "numeric" [Arg::Is(Type::Decimal), INTEGER, INTEGER] 0 false "The number with so many decimal places, or an error if it has more digits than allowed, as for NUMERIC(10, 2)";
    Power "power" [REAL, REAL] 0 false "The first number raised to the second";
    Quarter "quarter" [Arg::Moment] 0 false "The quarter, from 1 to 4";
    Raise "raise" [TEXT] 0 false "Ends the statement with this error";
    Random "random" [] 0 false "A random number from 0 up to 1";
    Repeat "repeat" [TEXT, INTEGER] 0 false "The text several times over";
    Replace "replace" [TEXT, TEXT, TEXT] 0 false "The first text with the second changed to the third";
    Reverse "reverse" [TEXT] 0 false "The text backwards";
    Right "right" [TEXT, INTEGER] 0 false "So many characters from the end, or all but so many if the number is negative";
    Round "round" [Arg::Fraction, INTEGER] 1 false "The number rounded to some decimal places";
    Rpad "rpad" [TEXT, INTEGER, TEXT] 1 false "The text filled up at the end to a length";
    Rtrim "rtrim" [TEXT, TEXT] 1 false "The text without spaces, or other characters, at the end";
    Second "second" [Arg::Moment] 0 false "The seconds of the minute, with six decimal places";
    Sign "sign" [Arg::Number] 0 false "-1, 0 or 1";
    SplitPart "split_part" [TEXT, TEXT, INTEGER] 0 false "One of the parts between separators, counted from 1";
    Sqrt "sqrt" [REAL] 0 false "The square root";
    StartsWith "starts_with" [TEXT, TEXT] 0 false "Whether the first text begins with the second";
    Substr "substr" [TEXT, INTEGER, INTEGER] 1 false "Characters from a position, which counts from 1, and how many";
    ToChar "to_char" [Arg::Moment, TEXT] 0 false "The time in a pattern such as 'DD Mon YYYY HH24:MI'";
    Trim "trim" [TEXT, TEXT] 1 false "The text without spaces, or other characters, at either end";
    Trunc "trunc" [Arg::Fraction] 0 false "The number without its decimal places";
    TypeOf "typeof" [Arg::Any] 0 false "The name of the type";
    Upper "upper" [TEXT] 0 false "The text in upper case";
    Week "week" [Arg::Moment] 0 false "The week of the year, which starts on Monday";
    Weekday "weekday" [Arg::Moment] 0 false "The day of the week, from 1 for Monday to 7";
    Year "year" [Arg::Moment] 0 false "The year";
};

/// Other names for the same functions.
const ALIASES: [(&str, &str); 9] = [
    ("btrim", "trim"),
    ("ceiling", "ceil"),
    ("char_length", "length"),
    ("ifnull", "coalesce"),
    ("isodow", "weekday"),
    ("len", "length"),
    ("pow", "power"),
    ("strpos", "instr"),
    ("substring", "substr"),
];

pub fn find(name: &str) -> Option<&'static Signature> {
    let name = ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name, |(_, name)| name);
    FUNCTIONS.iter().find(|s| s.name == name)
}

pub const MAX_TEXT: usize = 1 << 20;

fn number(value: f64) -> Result<Value> {
    if value.is_finite() {
        Ok(Value::Real(value + 0.0))
    } else {
        Err(err!(Runtime, "the result is out of range"))
    }
}

impl Function {
    fn signature(self) -> &'static Signature {
        FUNCTIONS.iter().find(|s| s.function == self).expect("every function has a signature")
    }

    pub fn name(self) -> &'static str {
        self.signature().name
    }

    pub fn is_volatile(self) -> bool {
        matches!(self, Self::Random | Self::Raise)
    }

    /// Whether the result depends on nothing but the arguments.
    pub fn is_pure(self) -> bool {
        !self.is_volatile() && self != Self::Now
    }

    pub fn can_fail(self) -> bool {
        use Function::*;
        matches!(
            self,
            Abs | DateTrunc
                | Exp
                | Ln
                | Lpad
                | Numeric
                | Power
                | Raise
                | Repeat
                | Replace
                | Round
                | Rpad
                | SplitPart
                | Sqrt
        )
    }

    pub fn returns(self, args: &[Option<Type>]) -> Option<Type> {
        use Function::*;
        Some(match self {
            Abs | Coalesce | Greatest | Least | Nullif => {
                return args.iter().find_map(|t| *t);
            }
            Ceil | Floor | Round | Trunc => return args[0].or(Some(Type::Real)),
            // Whatever stands next to it decides.
            Raise => return None,
            Exp | Ln | Power | Random | Sqrt => Type::Real,
            Numeric => Type::Decimal,
            Day | DayOfWeek | DayOfYear | Hour | Instr | Length | Minute | Month | Quarter
            | Sign | Week | Weekday | Year => Type::Integer,
            Epoch | Second => Type::Decimal,
            Now => Type::Timestamp,
            Left | Lower | Lpad | Ltrim | Repeat | Replace | Reverse | Right | Rpad | Rtrim
            | SplitPart | Substr | ToChar | Trim | TypeOf | Upper => Type::Text,
            DateTrunc => args[1].unwrap_or(Type::Timestamp),
            StartsWith => Type::Boolean,
        })
    }

    /// Runs the function. The arguments have the types of its signature.
    pub fn call(self, args: &[Value], env: &dyn Env) -> Result<Value> {
        use Function::*;
        match self {
            // These do something useful with NULL.
            Greatest => return Ok(args.iter().max().cloned().unwrap_or_default()),
            Least => {
                let least = args.iter().filter(|v| !v.is_null()).min();
                return Ok(least.cloned().unwrap_or_default());
            }
            Nullif => {
                let equal = args[0].compare(&args[1]).is_some_and(|o| o.is_eq());
                return Ok(if equal { Value::Null } else { args[0].clone() });
            }
            TypeOf => {
                return Ok(Value::text(args[0].type_of().map_or("NULL", Type::name)));
            }
            Random => return Ok(Value::Real(env.random())),
            Now => return Ok(Value::Timestamp(env.now())),
            Raise => {
                let message = args[0].to_string();
                fail!(Constraint, "{message}")
            }
            _ => {}
        }
        if args.iter().any(Value::is_null) {
            return Ok(Value::Null);
        }
        match args {
            [Value::Integer(i)] => Ok(Value::Integer(match self {
                Abs => i.checked_abs().ok_or_else(|| err!(Runtime, "integer overflow"))?,
                _ => i.signum(),
            })),
            [Value::Real(r)] => self.of_real(*r),
            [Value::Decimal(d)] => self.of_decimal(*d),
            [Value::Decimal(d), Value::Integer(places)] => {
                d.round(*places).map(Value::Decimal).ok_or_else(too_long)
            }
            [Value::Decimal(d), Value::Integer(digits), Value::Integer(scale)] => {
                fit(*d, (*digits, *scale))
            }
            [Value::Real(r), Value::Integer(places)] => round(*r, *places),
            [Value::Real(base), Value::Real(exponent)] => number(base.powf(*exponent)),
            [Value::Text(text)] => Ok(self.of_text(text)),
            [Value::Date(day)] if self == Epoch => {
                Ok(Value::Decimal(Decimal::from(i64::from(*day) * 86_400)))
            }
            [Value::Date(_)] if matches!(self, Hour | Minute | Second) => {
                fail!(Runtime, "a date has no {}", self.name())
            }
            [Value::Date(day)] => Ok(self.of_time(*day, 0)),
            [Value::Timestamp(at)] => {
                let (day, clock) = time::split(*at);
                Ok(self.of_time(day, clock))
            }
            [Value::Interval(interval)] => self.of_interval(*interval),
            [Value::Text(unit), moment] if self == DateTrunc => truncate(unit, moment),
            [Value::Date(day), Value::Text(pattern)] => to_char(time::from_day(*day), pattern),
            [Value::Timestamp(at), Value::Text(pattern)] => to_char(*at, pattern),
            [Value::Text(a), Value::Text(b)] => Ok(match self {
                Trim | Ltrim | Rtrim => Value::text(self.trim(a, |c| b.contains(c))),
                StartsWith => Value::Boolean(a.starts_with(&**b)),
                _ => {
                    Value::Integer(a.find(&**b).map_or(0, |at| a[..at].chars().count() as i64 + 1))
                }
            }),
            [Value::Text(text), Value::Integer(start), rest @ ..] if self == Substr => {
                let count = rest.first().map(|v| if let Value::Integer(n) = v { *n } else { 0 });
                Ok(substring(text, *start, count))
            }
            [Value::Text(text), Value::Integer(count)] if matches!(self, Left | Right) => {
                let length = text.chars().count() as i64;
                let count = if *count < 0 { length + count.max(&-length) } else { *count };
                let skip = if self == Left { 0 } else { (length - count).max(0) };
                let kept = text.chars().skip(skip as usize).take(count as usize);
                Ok(Value::text(kept.collect::<String>()))
            }
            [Value::Text(text), Value::Integer(length), rest @ ..]
                if matches!(self, Lpad | Rpad) =>
            {
                let with = if let Some(Value::Text(with)) = rest.first() { with } else { " " };
                self.pad(text, *length, with)
            }
            [Value::Text(text), Value::Text(separator), Value::Integer(place)] => {
                if *place == 0 {
                    fail!(Runtime, "the parts count from 1");
                }
                let parts: Vec<&str> = match separator.is_empty() {
                    true => vec![text],
                    false => text.split(&**separator).collect(),
                };
                // Negative places count from the end.
                let at = if *place > 0 { place - 1 } else { parts.len() as i64 + place };
                let part = usize::try_from(at).ok().and_then(|at| parts.get(at));
                Ok(Value::text(part.copied().unwrap_or_default()))
            }
            [Value::Text(text), Value::Integer(times)] => {
                let times = (*times).max(0) as usize;
                if text.len().saturating_mul(times) > MAX_TEXT {
                    fail!(Runtime, "the repeated text would be too long");
                }
                Ok(Value::text(text.repeat(times)))
            }
            [Value::Text(text), Value::Text(from), Value::Text(to)] => {
                if from.is_empty() {
                    return Ok(args[0].clone());
                }
                let found = text.matches(&**from).count();
                if text.len() + found * to.len() > MAX_TEXT {
                    fail!(Runtime, "the replaced text would be too long");
                }
                Ok(Value::text(text.replace(&**from, to)))
            }
            _ => fail!(Type, "{} cannot be called like this", self.name()),
        }
    }

    fn trim(self, text: &str, drop: impl Fn(char) -> bool) -> &str {
        match self {
            Self::Ltrim => text.trim_start_matches(drop),
            Self::Rtrim => text.trim_end_matches(drop),
            _ => text.trim_matches(drop),
        }
    }

    fn pad(self, text: &str, length: i64, with: &str) -> Result<Value> {
        let length = usize::try_from(length).unwrap_or(0);
        if length > MAX_TEXT {
            fail!(Runtime, "the filled text would be too long");
        }
        let missing = length.saturating_sub(text.chars().count());
        let padding: String = with.chars().cycle().take(missing).collect();
        let kept: String = text.chars().take(length).collect();
        let whole = if self == Self::Lpad { padding + &kept } else { kept + &padding };
        Ok(Value::text(whole))
    }

    fn of_real(self, r: f64) -> Result<Value> {
        match self {
            Self::Abs => number(r.abs()),
            Self::Ceil => number(r.ceil()),
            Self::Floor => number(r.floor()),
            Self::Trunc => number(r.trunc()),
            Self::Exp => number(r.exp()),
            Self::Sign => Ok(Value::Integer(i64::from(r > 0.0) - i64::from(r < 0.0))),
            Self::Sqrt if r < 0.0 => fail!(Runtime, "{r:?} has no square root"),
            Self::Sqrt => number(r.sqrt()),
            Self::Ln if r <= 0.0 => fail!(Runtime, "{r:?} has no logarithm"),
            Self::Ln => number(r.ln()),
            _ => round(r, 0),
        }
    }

    fn of_decimal(self, d: Decimal) -> Result<Value> {
        let result = match self {
            Self::Abs => Some(d.abs()),
            Self::Ceil => d.ceil(),
            Self::Floor => d.floor(),
            Self::Trunc => Some(d.trunc()),
            Self::Sign => return Ok(Value::Integer(d.signum())),
            _ => d.round(0),
        };
        result.map(Value::Decimal).ok_or_else(too_long)
    }

    fn of_text(self, text: &Arc<str>) -> Value {
        match self {
            Self::Length => Value::Integer(text.chars().count() as i64),
            Self::Lower => Value::text(text.to_lowercase()),
            Self::Upper => Value::text(text.to_uppercase()),
            Self::Reverse => Value::text(text.chars().rev().collect::<String>()),
            _ => Value::text(self.trim(text, |c| c == ' ')),
        }
    }

    fn of_time(self, day: i32, clock: i64) -> Value {
        let (year, month, day_of_month) = date::to_ymd(day);
        Value::Integer(match self {
            Self::Year => year.into(),
            Self::Quarter => month.div_ceil(3).into(),
            Self::Month => month.into(),
            Self::Week => time::week(day).into(),
            Self::Day => day_of_month.into(),
            Self::DayOfYear => time::day_of_year(day).into(),
            Self::DayOfWeek => (weekday(day) % 7).into(),
            Self::Hour => clock / time::HOUR,
            Self::Minute => clock / time::MINUTE % 60,
            Self::Second => return seconds(i128::from(clock % time::MINUTE)),
            Self::Epoch => return seconds(i128::from(time::from_day(day) + clock)),
            _ => weekday(day).into(),
        })
    }

    fn of_interval(self, interval: Interval) -> Result<Value> {
        let Interval { months, days, micros } = interval;
        Ok(Value::Integer(match self {
            Self::Year => (months / 12).into(),
            Self::Quarter => (months % 12 / 3 + 1).into(),
            Self::Month => (months % 12).into(),
            Self::Day => days.into(),
            Self::Hour => micros / time::HOUR,
            Self::Minute => micros / time::MINUTE % 60,
            Self::Second => return Ok(seconds(i128::from(micros % time::MINUTE))),
            Self::Epoch => {
                // A year has 365.25 days here, and a month 30, as in PostgreSQL.
                let years = i128::from(months / 12) * i128::from(time::DAY) * 1461 / 4;
                let rest = Interval { months: months % 12, ..interval };
                return Ok(seconds(years + rest.length()));
            }
            _ => fail!(Runtime, "{}() needs a date or a time, not an interval", self.name()),
        }))
    }
}

pub fn too_long() -> Error {
    err!(Runtime, "the number has more than {MAX_DIGITS} digits")
}

/// Gives a number the decimal places of a `NUMERIC(digits, scale)`.
pub fn fit(number: Decimal, (digits, scale): (i64, i64)) -> Result<Value> {
    let rounded = number.round(scale).ok_or_else(too_long)?;
    let whole = u32::try_from(digits - scale).unwrap_or(0).min(MAX_DIGITS);
    if rounded.trunc().mantissa().unsigned_abs() >= 10u128.pow(whole) {
        fail!(Runtime, "{number} does not fit NUMERIC({digits}, {scale})");
    }
    Ok(Value::Decimal(rounded))
}

fn seconds(micros: i128) -> Value {
    Value::Decimal(Decimal::exact(micros, 6).expect("a time is short enough"))
}

fn to_char(at: i64, pattern: &str) -> Result<Value> {
    // A name of nine letters can take the place of two.
    if pattern.len() > MAX_TEXT / 9 {
        fail!(Runtime, "the pattern is too long");
    }
    Ok(Value::text(time::to_char(at, pattern)))
}

fn round(value: f64, places: i64) -> Result<Value> {
    if places == 0 {
        return number(value.round());
    }
    let places = places.clamp(-300, 300) as i32;
    // Formatting rounds the exact binary value, where multiplying by a power
    // of ten would first add an error of its own.
    if places > 0 {
        let scale = 10f64.powi(places);
        let shifted = value * scale;
        // Halves go away from zero, also when the binary value is a hair off.
        let nudged = shifted + shifted.signum() * shifted.abs() * f64::EPSILON;
        return if shifted.abs() < 1e15 { number(nudged.round() / scale) } else { number(value) };
    }
    let scale = 10f64.powi(-places);
    number((value / scale).round() * scale)
}

fn truncate(unit: &str, moment: &Value) -> Result<Value> {
    let unit = unit.to_lowercase();
    let first = match moment {
        Value::Timestamp(at) => time::truncate(&unit, *at).map(Value::Timestamp),
        // A day begins before all of its hours.
        Value::Date(day) => {
            let at = time::truncate(&unit, time::from_day(*day));
            at.map(|at| Value::Date(time::split(at).0))
        }
        _ => fail!(Runtime, "date_trunc() needs a date or a time, not an interval"),
    };
    first.ok_or_else(|| {
        err!(Runtime, "'{unit}' is not second, minute, hour, day, week, month, quarter or year")
    })
}

/// Positions count from 1. A start before the text shortens the result, as the
/// SQL standard says.
fn substring(text: &str, start: i64, count: Option<i64>) -> Value {
    let from = start.max(1);
    let end = count.map_or(i64::MAX, |n| start.saturating_add(n.max(0)));
    let kept = usize::try_from(end - from).unwrap_or(0);
    Value::text(text.chars().skip(from as usize - 1).take(kept).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::eval::NoEnv;

    #[test]
    fn functions_are_listed_in_order_and_found() {
        assert!(FUNCTIONS.is_sorted_by_key(|s| s.name));
        for signature in FUNCTIONS {
            assert_eq!(find(signature.name).unwrap().function, signature.function);
        }
        assert_eq!(find("substring").unwrap().function, Function::Substr);
    }

    #[test]
    fn rounding_goes_away_from_zero() {
        let round = |r: f64, n| Function::Round.call(&[r.into(), Value::Integer(n)], &NoEnv);
        for (value, places, expected) in [
            (2.5, 0, 3.0),
            (-2.5, 0, -3.0),
            (1.005, 2, 1.01),
            (1234.5678, 2, 1234.57),
            (1234.5678, -2, 1200.0),
            (0.1 + 0.2, 10, 0.3),
        ] {
            assert_eq!(round(value, places).unwrap(), Value::Real(expected));
        }
    }

    #[test]
    fn substrings_count_from_one() {
        let cases = [(1, Some(2), "hé"), (2, None, "éllo"), (-1, Some(3), "h"), (9, None, "")];
        for (start, count, expected) in cases {
            assert_eq!(substring("héllo", start, count), Value::text(expected));
        }
    }
}
