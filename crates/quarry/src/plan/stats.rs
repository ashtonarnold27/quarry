//! Statistics about the values in a table, collected by `ANALYZE`.
//!
//! One pass over the table feeds two sketches of fixed size: a random sample
//! of rows, for the common values and the histogram, and a HyperLogLog per
//! column, for the number of distinct values, which a sample cannot give.

use std::hash::{Hash, Hasher};

use std::mem::take;

use crate::catalog::{COMPUTED, Table};
use crate::codec::key_rowid;
use crate::error::{Result, err};
use crate::storage::txn::Txn;
use crate::util::{FastHasher, Rng};
use crate::value::{Row, Value};

const SAMPLE: usize = 20_000;
const COMMON: usize = 16;
const BUCKETS: usize = 64;
/// Longer texts are cut, because statistics live in the catalog.
const MAX_TEXT: usize = 64;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableStats {
    pub rows: f64,
    pub columns: Vec<ColumnStats>,
    /// Those of computed columns, by name.
    pub computed: Vec<(String, ColumnStats)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnStats {
    /// The share of rows without a value.
    pub nulls: f64,
    pub distinct: f64,
    /// How well the order of the values follows that of the rows: 1 if they
    /// rise from the first row to the last, 0 if there is no connection, and -1
    /// if they fall.
    pub correlation: f64,
    /// The most common values, each with its share of the rows.
    pub common: Vec<(Value, f64)>,
    /// The other values cut into parts of equal size: the limits of each part.
    pub bounds: Vec<Value>,
}

impl ColumnStats {
    /// The share of rows that are neither `NULL` nor a common value.
    pub fn rest(&self) -> f64 {
        let common: f64 = self.common.iter().map(|(_, share)| share).sum();
        (1.0 - self.nulls - common).max(0.0)
    }

    /// The share of the values outside `common` that are below `value`.
    pub fn below(&self, value: &Value) -> f64 {
        let buckets = self.bounds.len().saturating_sub(1);
        if buckets == 0 {
            return 0.5;
        }
        let at = self.bounds.partition_point(|b| b < value);
        if at == 0 {
            return 0.0;
        }
        if at > buckets {
            return 1.0;
        }
        let inside = position(&self.bounds[at - 1], &self.bounds[at], value);
        ((at - 1) as f64 + inside) / buckets as f64
    }
}

/// How far a value lies between two others, from 0 to 1.
fn position(low: &Value, high: &Value, value: &Value) -> f64 {
    let number = |v: &Value| match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(r) => Some(*r),
        Value::Decimal(d) => Some(d.to_real()),
        Value::Date(d) => Some(f64::from(*d)),
        Value::Timestamp(t) => Some(*t as f64),
        Value::Interval(i) => Some(i.length() as f64),
        _ => None,
    };
    match (number(low), number(high), number(value)) {
        (Some(low), Some(high), Some(value)) if high > low => {
            ((value - low) / (high - low)).clamp(0.0, 1.0)
        }
        _ => 0.5,
    }
}

impl TableStats {
    /// What is known of a column that is stored or computed.
    pub fn of(&self, table: &Table, ordinal: usize) -> Option<&ColumnStats> {
        if ordinal < COMPUTED {
            return self.columns.get(ordinal);
        }
        let name = &table.at(ordinal).name;
        self.computed.iter().find(|(other, _)| **other == **name).map(|(_, stats)| stats)
    }

    pub fn collect(txn: &Txn, table: &Table) -> Result<Self> {
        let computed = table.computed_in_use();
        let width = table.columns.len() + computed.len();
        let mut sketches = vec![HyperLogLog::default(); width];
        let mut nulls = vec![0u64; width];
        let mut sample: Vec<(u64, Row)> = Vec::new();
        let mut rng = Rng::new(0x5EED);
        let mut rows = 0u64;
        let mut cursor = table.tree().cursor();
        cursor.first(txn)?;
        while let Some(entry) = cursor.entry() {
            let mut row = table.decode_row(key_rowid(entry.key)?, &entry.value(txn)?)?;
            for &ordinal in &computed {
                let value = table.value(&row, ordinal)?.into_owned();
                row.push(value);
            }
            for (i, value) in row.iter().enumerate() {
                if value.is_null() { nulls[i] += 1 } else { sketches[i].add(value) }
            }
            // Reservoir sampling: every row has the same chance to stay.
            if sample.len() < SAMPLE {
                sample.push((rows, row));
            } else {
                let at = rng.below(rows + 1) as usize;
                if at < SAMPLE {
                    sample[at] = (rows, row);
                }
            }
            rows += 1;
            cursor.next(txn)?;
        }
        let whole = rows as usize == sample.len();
        let columns = (0..width).map(|i| {
            let nulls = nulls[i] as f64 / (rows as f64).max(1.0);
            let values = sample.iter_mut().map(|(at, row)| (shorten(take(&mut row[i])), *at));
            let mut values: Vec<_> = values.filter(|(value, _)| !value.is_null()).collect();
            values.sort_unstable();
            let (values, places): (Vec<_>, Vec<_>) = values.into_iter().unzip();
            let correlation = correlation(&places);
            let summary = summarise(&values, sketches[i].count(), nulls, whole);
            ColumnStats { correlation, ..summary }
        });
        let mut columns: Vec<_> = columns.collect();
        let names = computed.iter().map(|&ordinal| table.at(ordinal).name.to_string());
        let computed = names.zip(columns.split_off(table.columns.len())).collect();
        Ok(Self { rows: rows as f64, columns, computed })
    }

    pub fn encode(&self) -> Row {
        let mut row = vec![Value::Real(self.rows)];
        let columns = self.columns.iter().map(|column| (None, column));
        let computed = self.computed.iter().map(|(name, column)| (Some(name), column));
        for (name, column) in columns.chain(computed) {
            row.extend(name.map(|name| Value::text(&**name)));
            row.push(Value::Real(column.nulls));
            row.push(Value::Real(column.distinct));
            row.push(Value::Real(column.correlation));
            row.push(Value::Integer(column.common.len() as i64));
            for (value, share) in &column.common {
                row.extend([value.clone(), Value::Real(*share)]);
            }
            row.push(Value::Integer(column.bounds.len() as i64));
            row.extend(column.bounds.iter().cloned());
        }
        row
    }

    pub fn decode(row: &[Value]) -> Result<Self> {
        let wrong = || err!(Corrupt, "the statistics make no sense");
        let mut values = row.iter();
        let mut next = || values.next().ok_or_else(wrong);
        let real = |v: &Value| if let Value::Real(r) = v { Ok(*r) } else { Err(wrong()) };
        let count = |v: &Value| match v {
            Value::Integer(i) if (0..1000).contains(i) => Ok(*i as usize),
            _ => Err(wrong()),
        };
        let mut stats = Self { rows: real(next()?)?, ..Self::default() };
        while let Ok(mut first) = next() {
            let mut name = None;
            if let Value::Text(text) = first {
                name = Some(text.to_string());
                first = next()?;
            }
            let mut column = ColumnStats { nulls: real(first)?, ..ColumnStats::default() };
            column.distinct = real(next()?)?;
            column.correlation = real(next()?)?;
            for _ in 0..count(next()?)? {
                let value = next()?.clone();
                column.common.push((value, real(next()?)?));
            }
            for _ in 0..count(next()?)? {
                column.bounds.push(next()?.clone());
            }
            match name {
                Some(name) => stats.computed.push((name, column)),
                None => stats.columns.push(column),
            }
        }
        Ok(stats)
    }
}

/// How close to a straight line the numbers are, as Pearson defines it.
fn correlation(numbers: &[u64]) -> f64 {
    let count = numbers.len() as f64;
    let middle = (count - 1.0) / 2.0;
    let average = numbers.iter().map(|n| *n as f64).sum::<f64>() / count.max(1.0);
    let (mut both, mut place, mut number) = (0.0, 0.0, 0.0);
    for (i, n) in numbers.iter().enumerate() {
        let (x, y) = (i as f64 - middle, *n as f64 - average);
        both += x * y;
        place += x * x;
        number += y * y;
    }
    if both == 0.0 { 0.0 } else { both / (place * number).sqrt() }
}

fn shorten(value: Value) -> Value {
    match &value {
        Value::Text(text) if text.len() > MAX_TEXT => {
            Value::text(text.chars().take(MAX_TEXT / 4).collect::<String>())
        }
        _ => value,
    }
}

/// `values` is sorted. `whole` means that it is every value and not a sample.
fn summarise(values: &[Value], distinct: f64, nulls: f64, whole: bool) -> ColumnStats {
    if values.is_empty() {
        return ColumnStats { nulls, ..ColumnStats::default() };
    }
    let runs: Vec<&[Value]> = values.chunk_by(|a, b| a == b).collect();
    let distinct = if whole { runs.len() as f64 } else { distinct.max(runs.len() as f64) };
    let total = values.len() as f64;
    let share = |run: &[Value]| run.len() as f64 / total * (1.0 - nulls);

    let mut common: Vec<usize> = (0..runs.len()).collect();
    if !(whole && runs.len() <= COMMON) {
        // Only values that stand out are worth remembering by themselves.
        let average = total / distinct;
        common.retain(|&i| runs[i].len() > 1 && runs[i].len() as f64 > average * 1.5);
        common.sort_by_key(|&i| std::cmp::Reverse(runs[i].len()));
        common.truncate(COMMON);
    }
    let rest: Vec<&Value> = {
        let others = runs.iter().enumerate().filter(|(i, _)| !common.contains(i));
        others.flat_map(|(_, run)| run.iter()).collect()
    };
    let bounds = if rest.is_empty() {
        Vec::new()
    } else {
        let buckets = BUCKETS.min(rest.len());
        (0..=buckets).map(|b| rest[b * (rest.len() - 1) / buckets].clone()).collect()
    };
    let common = common.into_iter().map(|i| (runs[i][0].clone(), share(runs[i]))).collect();
    ColumnStats { nulls, distinct, common, bounds, ..ColumnStats::default() }
}

/// Estimates how many different values it has seen, in 4 KB.
///
/// The hash of a value picks a register and is then read as coin flips. A
/// register keeps its longest run of tails. Long runs are rare, so they tell of
/// many different values, while a repeated value changes nothing.
#[derive(Clone)]
struct HyperLogLog(Vec<u8>);

const REGISTER_BITS: u32 = 12;

impl Default for HyperLogLog {
    fn default() -> Self {
        Self(vec![0; 1 << REGISTER_BITS])
    }
}

impl HyperLogLog {
    fn add(&mut self, value: &Value) {
        let mut hasher = FastHasher::default();
        value.hash(&mut hasher);
        let hash = hasher.finish();
        let register = &mut self.0[(hash >> (64 - REGISTER_BITS)) as usize];
        let run = (hash << REGISTER_BITS | 1).leading_zeros() as u8 + 1;
        *register = run.max(*register);
    }

    fn count(&self) -> f64 {
        let m = self.0.len() as f64;
        let sum: f64 = self.0.iter().map(|&r| 0.5f64.powi(i32::from(r))).sum();
        let estimate = 0.7213 / (1.0 + 1.079 / m) * m * m / sum;
        let empty = self.0.iter().filter(|&&r| r == 0).count();
        // While many registers are empty, counting those is more exact.
        if estimate <= 2.5 * m && empty > 0 { m * (m / empty as f64).ln() } else { estimate }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hyperloglog_is_within_a_few_percent() {
        for size in [10u64, 1000, 10_000, 300_000] {
            let mut sketch = HyperLogLog::default();
            for i in 0..size {
                sketch.add(&Value::Integer(i as i64 * 7919));
                sketch.add(&Value::Integer(i as i64 * 7919));
            }
            let error = sketch.count() / size as f64 - 1.0;
            assert!(error.abs() < 0.05, "{size}: {error}");
        }
    }

    #[test]
    fn correlation_tells_order_from_chaos() {
        let rising: Vec<u64> = (0..1000).collect();
        assert!((correlation(&rising) - 1.0).abs() < 1e-9);
        let falling: Vec<u64> = rising.iter().rev().copied().collect();
        assert!((correlation(&falling) + 1.0).abs() < 1e-9);
        let mut rng = Rng::new(1);
        let chaos: Vec<u64> = rising.iter().map(|_| rng.below(1000)).collect();
        assert!(correlation(&chaos).abs() < 0.1);
        assert_eq!(correlation(&[5, 5, 5]), 0.0);
        assert_eq!(correlation(&[]), 0.0);
    }

    #[test]
    fn a_skewed_column_is_summarised() {
        let mut values = vec![Value::Integer(7); 5000];
        values.extend((0..5000).map(|i| Value::Integer(i * 2)));
        values.sort();
        let stats = summarise(&values, 5001.0, 0.0, true);
        assert_eq!(stats.common, [(Value::Integer(7), 0.5)]);
        assert!((stats.rest() - 0.5).abs() < 1e-9);
        assert!((stats.below(&Value::Integer(2500)) - 0.25).abs() < 0.02);
        assert_eq!(stats.below(&Value::Integer(-1)), 0.0);
        assert_eq!(stats.below(&Value::Integer(99_999)), 1.0);
        let row = TableStats {
            rows: 1e4,
            columns: vec![stats.clone()],
            computed: vec![("lower(name)".into(), stats)],
        };
        assert_eq!(TableStats::decode(&row.encode()).unwrap(), row);
    }
}
