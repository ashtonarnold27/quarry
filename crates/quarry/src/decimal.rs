//! Exact decimal numbers of up to 28 digits, for money.
//!
//! A number is a whole mantissa and a scale: 12.50 is 1250 with a scale of 2.
//! The scale is a part of the number, since prices should show as they were
//! entered, but 12.50 and 12.5 are equal. A result that needs more than 28
//! digits loses digits after the point, rounded half away from zero, and one
//! whose whole part does not fit is an error.

use std::cmp::Ordering;
use std::fmt;

pub const MAX_DIGITS: u32 = 28;
/// Every mantissa is below this.
const LIMIT: i128 = 10i128.pow(MAX_DIGITS);
const HALF: u128 = 10u128.pow(MAX_DIGITS / 2);
/// How many decimal places a long division finds at a time.
const STEP: u32 = 9;

/// The mantissa and the scale share one number, which is stored in two halves
/// so that a [`crate::Value`] stays at 24 bytes.
#[derive(Clone, Copy)]
pub struct Decimal(u64, u64);

fn power(exponent: u32) -> i128 {
    10i128.pow(exponent)
}

/// How many digits a number has. Zero has none.
fn digits(number: u128) -> u32 {
    number.checked_ilog10().map_or(0, |log| log + 1)
}

/// Divides by a power of ten. Halves go away from zero.
fn shorten(mantissa: i128, by: u32) -> i128 {
    if by == 0 {
        return mantissa;
    }
    if by > 38 {
        return 0;
    }
    let unit = power(by);
    let (quotient, rest) = (mantissa / unit, mantissa % unit);
    if rest.abs() >= unit - rest.abs() { quotient + mantissa.signum() } else { quotient }
}

impl Decimal {
    pub const ZERO: Self = Self::pack(0, 0);

    const fn pack(mantissa: i128, scale: u32) -> Self {
        let both = (mantissa << 5 | scale as i128) as u128;
        Self((both >> 64) as u64, both as u64)
    }

    /// The number, if it fits just as it is.
    pub fn exact(mantissa: i128, scale: u32) -> Option<Self> {
        let fits = scale <= MAX_DIGITS && -LIMIT < mantissa && mantissa < LIMIT;
        fits.then(|| Self::pack(mantissa, scale))
    }

    /// The number with as many decimal places as fit, or none if its whole
    /// part is too long.
    fn fit(mut mantissa: i128, mut scale: u32) -> Option<Self> {
        // Rounding 9.99 up can add a digit, so this may take two rounds.
        while scale > MAX_DIGITS || mantissa.abs() >= LIMIT {
            let excess = digits(mantissa.unsigned_abs()).saturating_sub(MAX_DIGITS);
            let excess = excess.max(scale.saturating_sub(MAX_DIGITS)).max(1);
            if excess > scale {
                return None;
            }
            mantissa = shorten(mantissa, excess);
            scale -= excess;
        }
        Some(Self::pack(mantissa, scale))
    }

    fn both(self) -> i128 {
        (u128::from(self.0) << 64 | u128::from(self.1)) as i128
    }

    pub fn mantissa(self) -> i128 {
        self.both() >> 5
    }

    /// The number of decimal places.
    pub fn scale(self) -> u32 {
        (self.1 & 31) as u32
    }

    pub fn is_zero(self) -> bool {
        self.mantissa() == 0
    }

    pub fn signum(self) -> i64 {
        self.mantissa().signum() as i64
    }

    pub fn abs(self) -> Self {
        Self::pack(self.mantissa().abs(), self.scale())
    }

    pub fn negate(self) -> Self {
        Self::pack(-self.mantissa(), self.scale())
    }

    /// The same number without zeros at the end.
    pub fn normal(self) -> Self {
        let (mut mantissa, mut scale) = (self.mantissa(), self.scale());
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        Self::pack(mantissa, scale)
    }

    /// Both mantissas at the larger scale. Fails if one does not fit there.
    fn align(self, other: Self) -> Option<(i128, i128, u32)> {
        let scale = self.scale().max(other.scale());
        let at = |d: Self| d.mantissa().checked_mul(power(scale - d.scale()));
        Some((at(self)?, at(other)?, scale))
    }

    pub fn plus(self, other: Self) -> Option<Self> {
        if let Some((a, b, scale)) = self.align(other)
            && let Some(sum) = a.checked_add(b)
        {
            return Self::fit(sum, scale);
        }
        // One is so long, and the other so fine, that some digits must go.
        // Ten digits more than fit are enough to round the sum.
        let (long, fine) = if self.scale() < other.scale() { (self, other) } else { (other, self) };
        let room = 38 - digits(long.mantissa().unsigned_abs());
        let scale = (long.scale() + room - 1).min(fine.scale());
        let a = long.mantissa() * power(scale - long.scale());
        let (unit, low) = (power(fine.scale() - scale), fine.mantissa());
        // What is cut off can still decide which way a half goes.
        let b = low / unit * 10 + (low % unit).signum();
        let sum = a.checked_mul(10).and_then(|a| a.checked_add(b));
        match sum {
            Some(sum) => Self::fit(sum, scale + 1),
            None => Self::fit(a + b / 10, scale),
        }
    }

    pub fn minus(self, other: Self) -> Option<Self> {
        self.plus(other.negate())
    }

    pub fn times(self, other: Self) -> Option<Self> {
        let (a, b) = (self.mantissa(), other.mantissa());
        let scale = self.scale() + other.scale();
        if let Some(product) = a.checked_mul(b) {
            return Self::fit(product, scale);
        }
        // The product has up to 56 digits. Multiply by halves, as on paper.
        let (x, y) = (a.unsigned_abs(), b.unsigned_abs());
        let (x1, x0, y1, y0) = (x / HALF, x % HALF, y / HALF, y % HALF);
        let last = x0 * y0;
        let middle = x1 * y0 + x0 * y1 + last / HALF;
        let high = x1 * y1 + middle / HALF;
        let low = (middle % HALF) * HALF + last % HALF;
        // It is now `high` times 10^28 plus `low`. Keep 28 digits, or a digit
        // more, which `fit` then rounds. A one stands for all that is cut off.
        let drop = digits(high).saturating_sub(1).min(MAX_DIGITS);
        let unit = power(drop) as u128;
        if drop > scale {
            return None;
        }
        let kept = high * power(MAX_DIGITS - drop) as u128 + low / unit;
        let kept = kept * 10 + u128::from(!low.is_multiple_of(unit));
        let kept = i128::try_from(kept).ok()?;
        Self::fit(if (a < 0) == (b < 0) { kept } else { -kept }, scale - drop + 1)
    }

    /// Divides, with as many decimal places as PostgreSQL shows: about 16
    /// digits that count, and never fewer places than either number has.
    pub fn over(self, other: Self) -> Option<Self> {
        if other.is_zero() {
            return None;
        }
        let (a, a_first) = self.weight();
        let (b, b_first) = other.weight();
        let weight = a - b - i32::from(a_first <= b_first);
        let places = (16 - weight * 4).max(self.scale() as i32).max(other.scale() as i32);
        self.quotient(other, places as u32)
    }

    /// Divides, to this many decimal places if they fit.
    fn quotient(self, other: Self, places: u32) -> Option<Self> {
        let (a, b) = (self.mantissa().unsigned_abs(), other.mantissa().unsigned_abs());
        let (mut result, mut rest) = (a / b, a % b);
        // The scale of the result so far, which can begin below zero.
        let mut scale = self.scale() as i32 - other.scale() as i32;
        let places = places.min(MAX_DIGITS) as i32;
        // One place more than wanted, for rounding.
        while scale <= places && (digits(result) <= MAX_DIGITS || scale < 0) {
            let missing = (places + 1 - scale) as u32;
            let step = missing.min(STEP).min(38 - digits(result).max(MAX_DIGITS));
            if step == 0 {
                return None;
            }
            let unit = power(step) as u128;
            rest *= unit;
            result = result.checked_mul(unit)?.checked_add(rest / b)?;
            rest %= b;
            scale += step as i32;
        }
        let scale = u32::try_from(scale).ok()?;
        let result = i128::try_from(result).ok()?;
        // A quotient that is just above a half must not look like one, but it
        // rounds the same way, so nothing is lost by cutting it off here.
        let drop = scale.saturating_sub(places as u32);
        let result = shorten(result, drop) * i128::from(self.signum() * other.signum());
        Self::fit(result, scale - drop)
    }

    /// The first digit in base 10,000 and its place, as PostgreSQL has it.
    fn weight(self) -> (i32, u32) {
        let mantissa = self.mantissa().unsigned_abs();
        if mantissa == 0 {
            return (0, 0);
        }
        // The power of ten of the first decimal digit.
        let top = digits(mantissa) as i32 - 1 - self.scale() as i32;
        let place = top.div_euclid(4);
        let from = place * 4 + self.scale() as i32;
        let first = if from >= 0 {
            mantissa / power(from as u32) as u128
        } else {
            mantissa * power(from.unsigned_abs()) as u128
        };
        (place, first as u32)
    }

    /// What is left after a division, with the sign of this number.
    pub fn remainder(self, other: Self) -> Option<Self> {
        if other.is_zero() {
            return None;
        }
        let (a, b) = (self.mantissa(), other.mantissa());
        let scale = self.scale().max(other.scale());
        // A divisor that is too large to write at this scale is larger than
        // this number, which is written at it.
        let Some(b) = b.checked_mul(power(scale - other.scale())) else { return Some(self) };
        let mut rest = a % b;
        let mut left = scale - self.scale();
        while left > 0 && rest != 0 {
            let step = left.min(38 - digits(b.unsigned_abs()).min(37));
            let Some(more) = rest.checked_mul(power(step)) else {
                // Slowly, by adding the number to itself.
                let whole = b.abs() * rest.signum();
                rest = (0..9).fold(rest, |sum, _| {
                    let next = sum + (rest - whole);
                    if next.signum() == -whole.signum() { next + whole } else { next }
                });
                left -= 1;
                continue;
            };
            rest = more % b;
            left -= step;
        }
        Self::fit(rest, scale)
    }

    /// The number with exactly this many decimal places, which can be
    /// negative to round to tens or hundreds.
    pub fn round(self, places: i64) -> Option<Self> {
        let places = places.clamp(-(MAX_DIGITS as i64) - 1, MAX_DIGITS as i64);
        let wanted = places.max(0) as u32;
        let drop = i64::from(self.scale()) - places;
        if drop <= 0 {
            let more = power(wanted - self.scale());
            return Self::exact(self.mantissa().checked_mul(more)?, wanted);
        }
        let kept = shorten(self.mantissa(), drop as u32);
        Self::exact(kept.checked_mul(power((-places).max(0) as u32))?, wanted)
    }

    /// The nearest whole numbers below and above.
    pub fn floor(self) -> Option<Self> {
        Self::exact(self.mantissa().div_euclid(power(self.scale())), 0)
    }

    pub fn ceil(self) -> Option<Self> {
        self.negate().floor().map(Self::negate)
    }

    pub fn trunc(self) -> Self {
        Self::pack(self.mantissa() / power(self.scale()), 0)
    }

    /// The nearest integer, or none if it is too large for one.
    pub fn to_integer(self) -> Option<i64> {
        shorten(self.mantissa(), self.scale()).try_into().ok()
    }

    pub fn to_real(self) -> f64 {
        // Up to 2^53 and 10^22 both are exact, so that the quotient is the
        // nearest real. For the rest the standard library knows better. So
        // equal numbers become the same real, whatever their scale.
        let mantissa = self.mantissa();
        if mantissa.unsigned_abs() < 1 << 53 && self.scale() <= 22 {
            return mantissa as i64 as f64 / 10f64.powi(self.scale() as i32);
        }
        self.to_string().parse().expect("it is a number")
    }

    /// The decimal number that a real shows as.
    pub fn from_real(real: f64) -> Option<Self> {
        if !real.is_finite() || real.abs() >= 1e28 {
            return None;
        }
        // The shortest digits that name this real, then a power of ten.
        let text = format!("{real:e}");
        let (digits, exponent) = text.split_once('e')?;
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let mantissa: i128 = format!("{whole}{fraction}").parse().ok()?;
        let scale = fraction.len() as i32 - exponent.parse::<i32>().ok()?;
        match u32::try_from(scale) {
            Ok(scale) if scale > 2 * MAX_DIGITS => Some(Self::ZERO),
            Ok(scale) => Self::fit(mantissa, scale),
            Err(_) => Self::exact(mantissa.checked_mul(power(scale.unsigned_abs()))?, 0),
        }
    }

    /// Reads a number such as `-12.50` or `1.5e3`. More decimal places than
    /// fit are rounded.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (number, exponent) = match text.split_once(['e', 'E']) {
            Some((number, exponent)) => (number, exponent.parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (is_negative, number) = match number.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, number.strip_prefix('+').unwrap_or(number)),
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let mut all = whole.bytes().chain(fraction.bytes());
        if whole.len() + fraction.len() == 0 || !all.all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut scale = i64::try_from(fraction.len()).ok()? - i64::from(exponent);
        let digits: String = [whole.trim_start_matches('0'), fraction].concat();
        let digits = digits.trim_start_matches('0');
        // One digit more than the mantissa holds is enough to round it.
        let kept = digits.len().min(36);
        scale -= (digits.len() - kept) as i64;
        let mut mantissa: i128 = digits[..kept].parse().unwrap_or(0);
        if is_negative {
            mantissa = -mantissa;
        }
        if mantissa == 0 {
            return Some(Self::pack(0, scale.clamp(0, MAX_DIGITS.into()) as u32));
        }
        if scale < 0 {
            let more = u32::try_from(-scale).ok().filter(|n| *n <= MAX_DIGITS)?;
            return Self::exact(mantissa.checked_mul(power(more))?, 0);
        }
        if scale > 100 {
            return Some(Self::pack(0, MAX_DIGITS));
        }
        Self::fit(mantissa, scale as u32)
    }

    /// Bytes that sort as the numbers do, and are the same for equal numbers:
    /// the whole part and then the decimal places.
    pub fn sort_key(self) -> [u8; 24] {
        let unit = power(self.scale());
        let whole = self.mantissa().div_euclid(unit) + (1 << 95);
        let places = self.mantissa().rem_euclid(unit) * power(MAX_DIGITS - self.scale());
        let mut key = [0; 24];
        key[..12].copy_from_slice(&whole.to_be_bytes()[4..]);
        key[12..].copy_from_slice(&places.to_be_bytes()[4..]);
        key
    }

    /// The number that a sort key belongs to, without zeros at the end.
    pub fn from_sort_key(key: [u8; 24]) -> Option<Self> {
        let half = |from: usize| {
            let mut wide = [0; 16];
            wide[4..].copy_from_slice(&key[from..from + 12]);
            i128::from_be_bytes(wide)
        };
        let (whole, mut places) = (half(0) - (1 << 95), half(12));
        let mut scale = MAX_DIGITS;
        while scale > 0 && places % 10 == 0 {
            places /= 10;
            scale -= 1;
        }
        Self::exact(whole.checked_mul(power(scale))?.checked_add(places)?, scale)
    }
}

impl From<i64> for Decimal {
    fn from(value: i64) -> Self {
        Self::pack(value.into(), 0)
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.scale() == other.scale() {
            return self.mantissa().cmp(&other.mantissa());
        }
        match self.align(*other) {
            Some((a, b, _)) => a.cmp(&b),
            None => self.sort_key().cmp(&other.sort_key()),
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Decimal {}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (mantissa, scale) = (self.mantissa(), self.scale() as usize);
        let sign = if mantissa < 0 { "-" } else { "" };
        let digits = format!("{:0width$}", mantissa.unsigned_abs(), width = scale + 1);
        let (whole, fraction) = digits.split_at(digits.len() - scale);
        let point = if scale > 0 { "." } else { "" };
        f.pad(&format!("{sign}{whole}{point}{fraction}"))
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

/// An exact sum of any number of decimal numbers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sum {
    mantissa: i128,
    scale: u32,
}

impl Sum {
    pub fn add(&mut self, number: Decimal) -> Option<()> {
        let (mantissa, scale) = (number.mantissa(), number.scale());
        if scale > self.scale {
            self.mantissa = self.mantissa.checked_mul(power(scale - self.scale))?;
            self.scale = scale;
        }
        let mantissa = mantissa.checked_mul(power(self.scale - scale))?;
        self.mantissa = self.mantissa.checked_add(mantissa)?;
        Some(())
    }

    pub fn total(self) -> Option<Decimal> {
        Decimal::fit(self.mantissa, self.scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn d(text: &str) -> Decimal {
        Decimal::parse(text).unwrap_or_else(|| panic!("{text} is a number"))
    }

    #[test]
    fn numbers_keep_the_zeros_they_came_with() {
        for text in ["0", "0.00", "12.50", "-0.05", "9999999999999999999999999999"] {
            assert_eq!(d(text).to_string(), text);
        }
        assert_eq!(d("12.50"), d("12.5"));
        assert_eq!(d(".5").to_string(), "0.5");
        assert_eq!(d("1.5e3").to_string(), "1500");
        assert_eq!(d("15e-4").to_string(), "0.0015");
        for text in ["", ".", "-", "1.2.3", "1e", "1e29", "0x1", "1 2", "NaN"] {
            assert!(Decimal::parse(text).is_none(), "{text}");
        }
        assert!(Decimal::parse("10000000000000000000000000000").is_none());
    }

    #[test]
    fn arithmetic_is_exact() {
        assert_eq!(d("0.1").plus(d("0.2")).unwrap().to_string(), "0.3");
        assert_eq!(d("19.99").times(d("3")).unwrap().to_string(), "59.97");
        assert_eq!(d("1.10").times(d("1.10")).unwrap().to_string(), "1.2100");
        assert_eq!(d("-7.5").remainder(d("2")).unwrap().to_string(), "-1.5");
        assert_eq!(d("1").over(d("3")).unwrap().to_string(), "0.33333333333333333333");
        assert_eq!(d("10").over(d("4")).unwrap().to_string(), "2.5000000000000000");
        assert!(d("1").over(d("0.0")).is_none());
        assert!(d("9999999999999999999999999999").plus(d("1")).is_none());
    }

    #[test]
    fn rounding_goes_away_from_zero() {
        for (text, places, expected) in [
            ("2.5", 0, "3"),
            ("-2.5", 0, "-3"),
            ("1.005", 2, "1.01"),
            ("1.5", 3, "1.500"),
            ("1250", -2, "1300"),
            ("1250", -9, "0"),
        ] {
            assert_eq!(d(text).round(places).unwrap().to_string(), expected);
        }
        assert_eq!(d("-1.2").floor().unwrap().to_string(), "-2");
        assert_eq!(d("-1.2").ceil().unwrap().to_string(), "-1");
        assert_eq!(d("-1.8").trunc().to_string(), "-1");
    }

    fn any_decimal() -> impl Strategy<Value = Decimal> {
        let mantissa =
            (0..=MAX_DIGITS, any::<i128>()).prop_map(|(digits, n)| n % 10i128.pow(digits).max(1));
        (mantissa, 0..=MAX_DIGITS).prop_map(|(m, s)| Decimal::exact(m, s).unwrap())
    }

    /// Whether they differ by at most one unit in the last place.
    fn is_near(a: Decimal, b: Decimal) -> bool {
        let last = Decimal::exact(1, a.scale().min(b.scale())).unwrap();
        a.minus(b).is_some_and(|gap| gap.abs() <= last)
    }

    proptest! {
        #[test]
        fn text_reads_back(a in any_decimal()) {
            let back = d(&a.to_string());
            prop_assert_eq!((back.mantissa(), back.scale()), (a.mantissa(), a.scale()));
        }

        #[test]
        fn keys_sort_as_numbers(a in any_decimal(), b in any_decimal()) {
            prop_assert_eq!(a.sort_key().cmp(&b.sort_key()), a.cmp(&b));
            prop_assert_eq!(a.normal(), a);
            prop_assert_eq!(a.normal().to_real(), a.to_real());
            prop_assert_eq!(a.normal().sort_key(), a.sort_key());
        }

        #[test]
        fn operations_undo_one_another(a in any_decimal(), b in any_decimal()) {
            if let Some(sum) = a.plus(b) {
                prop_assert_eq!(Some(sum), b.plus(a));
                if sum.scale() == a.scale().max(b.scale()) {
                    prop_assert_eq!(sum.minus(b), Some(a));
                }
            }
            if let Some(product) = a.times(b) {
                prop_assert_eq!(Some(product), b.times(a));
                let real = a.to_real() * b.to_real();
                let unit = 10f64.powi(-(product.scale() as i32));
                prop_assert!((product.to_real() - real).abs() <= real.abs() * 1e-12 + unit);
            }
            if let Some(quotient) = a.over(b) {
                let real = a.to_real() / b.to_real();
                let unit = 10f64.powi(-(quotient.scale() as i32));
                prop_assert!((quotient.to_real() - real).abs() <= real.abs() * 1e-12 + unit);
            }
            if let Some(rest) = a.remainder(b) {
                prop_assert!(rest.abs() < b.abs());
            }
        }

        #[test]
        fn reals_go_through_decimals(real in -1e12..1e12f64) {
            let decimal = Decimal::from_real(real).unwrap();
            prop_assert!((decimal.to_real() - real).abs() <= real.abs() * 1e-15);
        }

        #[test]
        fn sums_do_not_depend_on_the_order(
            list in proptest::collection::vec((-1_000_000i128..1_000_000, 0..9u32), 0..20)
        ) {
            let numbers = || list.iter().map(|(m, s)| Decimal::exact(*m, *s).unwrap());
            let (mut there, mut back) = (Sum::default(), Sum::default());
            numbers().for_each(|n| there.add(n).unwrap());
            numbers().rev().for_each(|n| back.add(n).unwrap());
            prop_assert_eq!(there.total(), back.total());
        }

        #[test]
        fn near_numbers_are_told_apart(a in any_decimal()) {
            let last = Decimal::exact(1, a.scale()).unwrap();
            if let Some(next) = a.plus(last) {
                prop_assert!(next > a && is_near(next, a));
            }
        }
    }
}
