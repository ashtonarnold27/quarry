//! Points in time, as microseconds since 1970-01-01, and the intervals between
//! them. There are no time zones: a time is what a clock on the wall shows.
//!
//! An [`Interval`] keeps months, days and microseconds apart, as PostgreSQL
//! does, because a month has no fixed length.

use std::cmp::Ordering;
use std::fmt;

use crate::date::{self, from_ymd, to_ymd};
use crate::decimal::Decimal;

pub const SECOND: i64 = 1_000_000;
pub const MINUTE: i64 = 60 * SECOND;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

/// The times that `format` can write and `parse` can read back.
pub const MIN: i64 = date::MIN as i64 * DAY;
pub const MAX: i64 = (date::MAX as i64 + 1) * DAY - 1;

/// The day and the time since it began.
pub fn split(time: i64) -> (i32, i64) {
    (time.div_euclid(DAY) as i32, time.rem_euclid(DAY))
}

pub fn from_day(day: i32) -> i64 {
    i64::from(day) * DAY
}

pub fn checked(time: Option<i64>) -> Option<i64> {
    time.filter(|t| (MIN..=MAX).contains(t))
}

/// Writes `12:05:00.25` without zeros at the end.
fn write_clock(out: &mut impl fmt::Write, time: u64) -> fmt::Result {
    let (seconds, micros) = (time / SECOND as u64, time % SECOND as u64);
    write!(out, "{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)?;
    if micros > 0 {
        write!(out, ".{}", format!("{micros:06}").trim_end_matches('0'))?;
    }
    Ok(())
}

pub fn format(time: i64) -> String {
    let (day, clock) = split(time);
    let mut text = date::format(day) + " ";
    write_clock(&mut text, clock.unsigned_abs()).expect("a text can always grow");
    text
}

/// Reads `2024-02-29`, `2024-02-29 12:05` or `2024-02-29T12:05:00.25Z`.
pub fn parse(text: &str) -> Option<i64> {
    let text = text.trim();
    let Some((day, clock)) = text.split_once(['T', 't', ' ']) else {
        return date::parse(text).map(from_day);
    };
    let clock = clock.trim_start();
    let clock = clock.strip_suffix(['Z', 'z']).unwrap_or(clock);
    checked(from_day(date::parse(day)?).checked_add(parse_clock(clock, 24)?))
}

/// Reads `12:05`, `12:05:07` or `12:05:07.25`, with fewer than so many hours.
fn parse_clock(text: &str, limit: i64) -> Option<i64> {
    let mut parts = text.split(':');
    let number = |part: &str| {
        let is_short = (1..=9).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
        is_short.then(|| part.parse::<i64>().ok()).flatten()
    };
    let (hours, minutes) = (number(parts.next()?)?, number(parts.next()?)?);
    let (seconds, micros) = match parts.next() {
        Some(part) => {
            let (seconds, fraction) = part.split_once('.').unwrap_or((part, "0"));
            (number(seconds)?, micros(fraction)?)
        }
        None => (0, 0),
    };
    let is_real = parts.next().is_none() && hours < limit && minutes < 60 && seconds < 60;
    is_real.then_some(hours * HOUR + minutes * MINUTE + seconds * SECOND + micros)
}

/// The digits after a point, rounded to a millionth.
fn micros(fraction: &str) -> Option<i64> {
    if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digit = |place| i64::from(fraction.as_bytes().get(place).map_or(0, |b| b - b'0'));
    let whole = (0..6).fold(0, |sum, place| sum * 10 + digit(place));
    Some(whole + i64::from(digit(6) >= 5))
}

/// The first moment of a unit such as an hour or a year.
pub fn truncate(unit: &str, time: i64) -> Option<i64> {
    let (day, clock) = split(time);
    let unit_of_clock = match unit {
        "hour" => HOUR,
        "minute" => MINUTE,
        "second" => SECOND,
        "milliseconds" => 1_000,
        "microseconds" => 1,
        _ => return Some(from_day(truncate_day(unit, day)?)),
    };
    Some(from_day(day) + clock - clock % unit_of_clock)
}

pub fn truncate_day(unit: &str, day: i32) -> Option<i32> {
    let (year, month, _) = to_ymd(day);
    let month = match unit {
        "day" => return Some(day),
        "week" => return Some((day - weekday(day) + 1).max(date::MIN)),
        "month" => month,
        "quarter" => (month - 1) / 3 * 3 + 1,
        "year" => 1,
        _ => return None,
    };
    from_ymd(year, month, 1)
}

/// From 1 for Monday to 7. 1970-01-01 was a Thursday.
pub fn weekday(day: i32) -> i32 {
    (day + 3).rem_euclid(7) + 1
}

pub fn day_of_year(day: i32) -> i32 {
    let (year, ..) = to_ymd(day);
    day - from_ymd(year, 1, 1).expect("every year has a first day") + 1
}

/// The week of the year. It belongs to the year that its Thursday is in.
pub fn week(day: i32) -> i32 {
    (day_of_year(day - weekday(day) + 4) - 1) / 7 + 1
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Interval {
    pub months: i32,
    pub days: i32,
    pub micros: i64,
}

impl Interval {
    /// Its length if a month has 30 days, which is how intervals compare.
    pub fn length(self) -> i128 {
        let days = i128::from(self.months) * 30 + i128::from(self.days);
        days * i128::from(DAY) + i128::from(self.micros)
    }

    /// The interval of such a length, in days and less.
    pub fn from_length(length: i128) -> Option<Self> {
        let day = i128::from(DAY);
        let (days, micros) = (length / day, length % day);
        Some(Self { months: 0, days: days.try_into().ok()?, micros: micros as i64 })
    }

    /// From one time to another.
    pub fn between(from: i64, to: i64) -> Self {
        let micros = to - from;
        Self { months: 0, days: (micros / DAY) as i32, micros: micros % DAY }
    }

    pub fn plus(self, other: Self) -> Option<Self> {
        Some(Self {
            months: self.months.checked_add(other.months)?,
            days: self.days.checked_add(other.days)?,
            micros: self.micros.checked_add(other.micros)?,
        })
    }

    pub fn negate(self) -> Option<Self> {
        Some(Self {
            months: self.months.checked_neg()?,
            days: self.days.checked_neg()?,
            micros: self.micros.checked_neg()?,
        })
    }

    /// Multiplies. Parts of a month become days, and parts of a day hours.
    pub fn times(self, factor: f64) -> Option<Self> {
        Self::scaled(self, |part| part * factor)
    }

    pub fn over(self, divisor: f64) -> Option<Self> {
        Self::scaled(self, |part| part / divisor)
    }

    fn scaled(self, change: impl Fn(f64) -> f64) -> Option<Self> {
        // 0.1 months are 3 days, and not a hair less.
        let tidy = |x: f64| (x * 1e6).round() / 1e6;
        let (months, days) = (change(self.months.into()), change(self.days.into()));
        let days_left = tidy(months.fract() * 30.0);
        let mut seconds = tidy((days.fract() + days_left.fract()) * 86_400.0);
        let mut whole_days = days.trunc() + days_left.trunc();
        if seconds.abs() >= 86_400.0 {
            whole_days += (seconds / 86_400.0).trunc();
            seconds %= 86_400.0;
        }
        let micros = (change(self.micros as f64) + seconds * 1e6).round_ties_even();
        let small = |x: f64| (x.abs() < 2f64.powi(31)).then_some(x as i32);
        let fits = micros.abs() < 2f64.powi(63);
        Some(Self {
            months: small(months.trunc())?,
            days: small(whole_days)?,
            micros: fits.then_some(micros as i64)?,
        })
    }

    /// The time that comes so much later. A month after January 31 is the last
    /// day of February.
    pub fn after(self, time: i64) -> Option<i64> {
        let (mut day, clock) = split(time);
        if self.months != 0 {
            let (year, month, of_month) = to_ymd(day);
            let months = i64::from(year) * 12 + i64::from(month) - 1 + i64::from(self.months);
            let year = i32::try_from(months.div_euclid(12)).ok()?;
            let month = months.rem_euclid(12) as u32 + 1;
            day = from_ymd(year, month, of_month.min(date::days_in_month(year, month)))?;
        }
        let day = i64::from(day) + i64::from(self.days);
        checked(day.checked_mul(DAY)?.checked_add(clock)?.checked_add(self.micros))
    }

    /// Reads `1 year 2 months`, `-3 days 04:05`, `90 minutes` or `1.5 hours ago`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase();
        let (text, is_ago) = match text.strip_suffix(" ago") {
            Some(text) => (text, true),
            None => (&*text, false),
        };
        let mut total = Self::default();
        let mut rest = text;
        if rest.is_empty() {
            return None;
        }
        while !rest.is_empty() {
            let (number, after) = rest.split_at(
                rest.find(|c: char| c.is_whitespace() || c.is_alphabetic()).unwrap_or(rest.len()),
            );
            rest = after.trim_start();
            if number.contains(':') {
                let (sign, clock) = match number.strip_prefix('-') {
                    Some(clock) => (-1, clock),
                    None => (1, number.strip_prefix('+').unwrap_or(number)),
                };
                let micros = parse_clock(clock, i64::MAX)? * sign;
                total = total.plus(Self { micros, ..Self::default() })?;
                continue;
            }
            let end = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
            let (unit, after) = rest.split_at(end);
            rest = after.trim_start();
            total = total.plus(Self::part(number, unit)?)?;
        }
        if is_ago { total.negate() } else { Some(total) }
    }

    fn part(number: &str, unit: &str) -> Option<Self> {
        let unit = unit.strip_suffix('s').filter(|unit| unit.len() > 1).unwrap_or(unit);
        let (months, days, micros) = match unit {
            "microsecond" | "u" => (0, 0, 1),
            "millisecond" | "m" if unit != "m" => (0, 0, 1_000),
            "second" | "sec" | "s" | "" => (0, 0, SECOND),
            "minute" | "min" | "m" => (0, 0, MINUTE),
            "hour" | "hr" | "h" => (0, 0, HOUR),
            "day" | "d" => (0, 1, 0),
            "week" | "w" => (0, 7, 0),
            "month" | "mon" => (1, 0, 0),
            "year" | "yr" | "y" => (12, 0, 0),
            "decade" => (120, 0, 0),
            "century" | "centurie" => (1200, 0, 0),
            _ => return None,
        };
        let one = Self { months, days, micros };
        let number = Decimal::parse(number).filter(|_| !number.contains('e'))?;
        // A part of a second is exact, and more than a real could hold.
        if micros > 0 {
            let micros = number.times(Decimal::from(micros))?.to_integer()?;
            return Some(Self { micros, ..Self::default() });
        }
        one.times(number.to_real())
    }
}

impl Ord for Interval {
    fn cmp(&self, other: &Self) -> Ordering {
        self.length().cmp(&other.length())
    }
}

impl PartialOrd for Interval {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Interval {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Interval {}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (mut is_first, mut after_minus) = (true, false);
        for (count, name) in
            [(self.months / 12, "year"), (self.months % 12, "mon"), (self.days, "day")]
        {
            if count != 0 {
                let space = if is_first { "" } else { " " };
                let plus = if after_minus && count > 0 { "+" } else { "" };
                let s = if count == 1 { "" } else { "s" };
                write!(f, "{space}{plus}{count} {name}{s}")?;
                (is_first, after_minus) = (false, count < 0);
            }
        }
        if is_first || self.micros != 0 {
            let space = if is_first { "" } else { " " };
            let sign = match self.micros {
                ..0 => "-",
                _ if after_minus => "+",
                _ => "",
            };
            write!(f, "{space}{sign}")?;
            write_clock(f, self.micros.unsigned_abs())?;
        }
        Ok(())
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] =
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// Writes a time in a pattern such as `DD Mon YYYY, HH24:MI`.
pub fn to_char(time: i64, pattern: &str) -> String {
    let (day, clock) = split(time);
    let (year, month, of_month) = to_ymd(day);
    let hour = clock / HOUR;
    let half = if hour < 12 { "AM" } else { "PM" };
    let month_name = MONTHS[month as usize - 1];
    let day_name = DAYS[weekday(day) as usize - 1];
    let number = |value: i64, width: usize| (value.to_string(), width);
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(next) = rest.chars().next() {
        // Text in quotes stays as it is.
        if next == '"' {
            let (quoted, after) = rest[1..].split_once('"').unwrap_or((&rest[1..], ""));
            out.push_str(quoted);
            rest = after;
            continue;
        }
        let (fill, after) = match rest.strip_prefix("FM") {
            Some(after) => (false, after),
            None => (true, rest),
        };
        let twelve = (hour + 11) % 12 + 1;
        let fields: [(&str, (String, usize)); 26] = [
            ("YYYY", number(year.into(), 4)),
            ("YY", number((year % 100).into(), 2)),
            ("MONTH", (month_name.to_uppercase(), 9)),
            ("Month", (month_name.into(), 9)),
            ("month", (month_name.to_lowercase(), 9)),
            ("MON", (month_name[..3].to_uppercase(), 0)),
            ("Mon", (month_name[..3].into(), 0)),
            ("mon", (month_name[..3].to_lowercase(), 0)),
            ("MM", number(month.into(), 2)),
            ("MI", number(clock / MINUTE % 60, 2)),
            ("MS", number(clock % SECOND / 1_000, 3)),
            ("DAY", (day_name.to_uppercase(), 9)),
            ("Day", (day_name.into(), 9)),
            ("day", (day_name.to_lowercase(), 9)),
            ("DDD", number(day_of_year(day).into(), 3)),
            ("DD", number(of_month.into(), 2)),
            ("DY", (day_name[..3].to_uppercase(), 0)),
            ("Dy", (day_name[..3].into(), 0)),
            ("dy", (day_name[..3].to_lowercase(), 0)),
            ("HH24", number(hour, 2)),
            ("HH12", number(twelve, 2)),
            ("HH", number(twelve, 2)),
            ("SS", number(clock / SECOND % 60, 2)),
            ("US", number(clock % SECOND, 6)),
            ("IW", number(week(day).into(), 2)),
            ("Q", number(month.div_ceil(3).into(), 1)),
        ];
        if let Some((name, (value, width))) =
            fields.iter().find(|(name, _)| after.starts_with(name))
        {
            match fill {
                false => out.push_str(value),
                true if value.starts_with(|c: char| c.is_ascii_digit()) => {
                    out.push_str(&format!("{value:0>width$}"));
                }
                true => out.push_str(&format!("{value:width$}")),
            }
            rest = &after[name.len()..];
        } else if after.starts_with("AM") || after.starts_with("PM") {
            out.push_str(half);
            rest = &after[2..];
        } else if after.starts_with("am") || after.starts_with("pm") {
            out.push_str(&half.to_lowercase());
            rest = &after[2..];
        } else {
            out.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn t(text: &str) -> i64 {
        parse(text).unwrap_or_else(|| panic!("{text} is a time"))
    }

    fn i(text: &str) -> Interval {
        Interval::parse(text).unwrap_or_else(|| panic!("{text} is an interval"))
    }

    #[test]
    fn times_are_read_and_written() {
        for (text, expected) in [
            ("2024-02-29", "2024-02-29 00:00:00"),
            ("2024-02-29 12:05", "2024-02-29 12:05:00"),
            ("2024-02-29T12:05:07.250Z", "2024-02-29 12:05:07.25"),
            ("1969-12-31 23:59:59.9999996", "1970-01-01 00:00:00"),
        ] {
            assert_eq!(format(t(text)), expected);
        }
        for text in
            ["", "2024-02-30 12:00", "2024-02-29 24:00", "2024-02-29 12", "2024-02-29 1:2:3:4"]
        {
            assert_eq!(parse(text), None, "{text}");
        }
        assert_eq!(format(MIN), "0001-01-01 00:00:00");
        assert_eq!(format(MAX), "9999-12-31 23:59:59.999999");
    }

    #[test]
    fn intervals_are_read_and_written() {
        for (text, expected) in [
            ("1 year 2 months", "1 year 2 mons"),
            ("90 minutes", "01:30:00"),
            ("-3 days 04:05", "-3 days +04:05:00"),
            ("1.5 hours ago", "-01:30:00"),
            ("1.5 months", "1 mon 15 days"),
            ("2 weeks", "14 days"),
            ("0.1 s", "00:00:00.1"),
            ("7", "00:00:07"),
            ("0 days", "00:00:00"),
        ] {
            assert_eq!(i(text).to_string(), expected, "{text}");
        }
        for text in ["", "day", "1 fortnight", "1 2 days x", "1e3 days"] {
            assert_eq!(Interval::parse(text), None, "{text}");
        }
        assert_eq!(i("1 month"), i("30 days"));
        assert_eq!(i("10 days").times(0.25).unwrap().to_string(), "2 days 12:00:00");
    }

    #[test]
    fn months_end_where_they_must() {
        for (from, step, to) in [
            ("2024-01-31", "1 month", "2024-02-29 00:00:00"),
            ("2024-02-29", "1 year", "2025-02-28 00:00:00"),
            ("2024-03-31 10:00", "-1 month 2 hours", "2024-02-29 12:00:00"),
            ("2024-12-31 23:30", "45 minutes", "2025-01-01 00:15:00"),
        ] {
            assert_eq!(format(i(step).after(t(from)).unwrap()), to);
        }
        assert_eq!(i("1 day").after(MAX), None);
        assert_eq!(i("-1 year").after(MIN), None);
    }

    #[test]
    fn the_calendar_has_its_oddities() {
        // The last days of 2024 are in the first week of 2025.
        let day = |text| date::parse(text).unwrap();
        assert_eq!(week(day("2024-12-30")), 1);
        assert_eq!(week(day("2021-01-03")), 53);
        assert_eq!(day_of_year(day("2024-12-31")), 366);
        assert_eq!(weekday(day("2024-08-15")), 4);
        for (unit, first) in [
            ("minute", "2024-08-15 17:48:00"),
            ("hour", "2024-08-15 17:00:00"),
            ("week", "2024-08-12 00:00:00"),
            ("month", "2024-08-01 00:00:00"),
            ("quarter", "2024-07-01 00:00:00"),
            ("year", "2024-01-01 00:00:00"),
        ] {
            assert_eq!(format(truncate(unit, t("2024-08-15 17:48:09.5")).unwrap()), first);
        }
    }

    #[test]
    fn patterns_are_filled_in() {
        let time = t("2024-08-05 17:03:09.25");
        for (pattern, expected) in [
            ("YYYY-MM-DD HH24:MI:SS.MS", "2024-08-05 17:03:09.250"),
            ("FMDD Mon YY, HH12:MI am", "5 Aug 24, 05:03 pm"),
            ("FMDay \"in week\" IW, Q", "Monday in week 32, 3"),
            ("Month|", "August   |"),
        ] {
            assert_eq!(to_char(time, pattern), expected);
        }
    }

    proptest! {
        #[test]
        fn times_and_intervals_read_back(
            time in MIN..=MAX,
            (months, days, micros) in (-30_000..30_000i32, any::<i16>(), -(1i64 << 50)..1 << 50),
        ) {
            prop_assert_eq!(parse(&format(time)), Some(time));
            let interval = Interval { months, days: days.into(), micros };
            let back = i(&interval.to_string());
            prop_assert_eq!((back.months, back.days, back.micros), (months, days.into(), micros));
        }

        #[test]
        fn a_gap_leads_from_one_time_to_the_other(a in MIN..=MAX, b in MIN..=MAX) {
            prop_assert_eq!(Interval::between(a, b).after(a), Some(b));
        }
    }
}
