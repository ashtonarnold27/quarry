//! `GROUP BY` and aggregate functions.

use super::access::passes;
use super::eval::too_far;
use super::func::too_long;
use super::keys::{KeyTable, eval_into, sort_bytes};
use super::memory::{Held, size};
use super::{BoxedOperator, Ctx, Operator};
use crate::array::{Array, Element};
use crate::decimal::{self, Decimal};
use crate::error::{Result, err};
use crate::plan::{Aggregate, AggregateFunction, Scalar};
use crate::time::Interval;
use crate::util::FastSet;
use crate::value::{Row, Value};

/// The state of one aggregate over one group.
#[derive(Clone)]
pub enum Accumulator {
    Count(i64),
    /// Wide enough that only the final result can overflow.
    Integers(i128, bool),
    Reals(RealSum, i64),
    Average(RealSum, i64),
    /// The sum or the mean of decimal numbers. The sum is none once it has too
    /// many digits.
    Decimals {
        sum: Option<decimal::Sum>,
        count: i64,
        mean: bool,
    },
    /// Welford's method: the number of values, their mean, and the sum of their
    /// squared distances from it.
    Spread {
        count: f64,
        mean: f64,
        squares: f64,
        root: bool,
        sample: bool,
    },
    /// The sum or the mean of intervals, in the same way.
    Intervals {
        sum: Option<Interval>,
        count: i64,
        mean: bool,
    },
    Best(Value, std::cmp::Ordering),
    Texts(Option<String>, String),
    Array(Vec<Value>, Element),
    /// All values, which come in the order that was asked for.
    Ordered(Vec<Value>, AggregateFunction),
    /// Folds with `AND` or `OR`: stops mattering once it meets the value.
    Until(Option<bool>, bool),
}

/// Neumaier's sum: carries the rounding errors along, so that the order of the
/// rows hardly matters.
#[derive(Clone, Copy, Default)]
pub struct RealSum {
    sum: f64,
    lost: f64,
}

impl RealSum {
    fn add(&mut self, value: f64) {
        let total = self.sum + value;
        self.lost += if self.sum.abs() >= value.abs() {
            (self.sum - total) + value
        } else {
            (value - total) + self.sum
        };
        self.sum = total;
    }

    fn total(self) -> Result<f64> {
        let total = self.sum + self.lost;
        if total.is_finite() { Ok(total) } else { Err(err!(Runtime, "the sum is out of range")) }
    }
}

impl Accumulator {
    pub fn new(function: AggregateFunction, separator: &str) -> Self {
        use std::cmp::Ordering::{Greater, Less};
        match function {
            AggregateFunction::CountRows | AggregateFunction::Count => Self::Count(0),
            // Turns into Reals or Decimals at the first such number.
            AggregateFunction::Sum => Self::Integers(0, false),
            AggregateFunction::Avg => Self::Average(RealSum::default(), 0),
            AggregateFunction::Min => Self::Best(Value::Null, Less),
            AggregateFunction::Max => Self::Best(Value::Null, Greater),
            AggregateFunction::StringAgg => Self::Texts(None, separator.into()),
            AggregateFunction::ArrayAgg(of) => Self::Array(Vec::new(), of),
            AggregateFunction::Spread { root, sample } => {
                Self::Spread { count: 0.0, mean: 0.0, squares: 0.0, root, sample }
            }
            AggregateFunction::Percentile { .. } | AggregateFunction::Mode => {
                Self::Ordered(Vec::new(), function)
            }
            AggregateFunction::BoolAnd => Self::Until(None, false),
            AggregateFunction::BoolOr => Self::Until(None, true),
        }
    }

    fn decimals(first: Decimal, mean: bool) -> Self {
        let mut sum = decimal::Sum::default();
        let sum = sum.add(first).map(|()| sum);
        Self::Decimals { sum, count: 1, mean }
    }

    /// Adds a value that is not `NULL`, except in an array.
    pub fn add(&mut self, value: &Value) {
        match self {
            Self::Count(count) => *count += 1,
            Self::Integers(sum, any) => match value {
                Value::Integer(i) => (*sum, *any) = (*sum + i128::from(*i), true),
                Value::Real(r) => {
                    let mut sum = RealSum::default();
                    sum.add(*r);
                    *self = Self::Reals(sum, 1);
                }
                Value::Decimal(d) => *self = Self::decimals(*d, false),
                Value::Interval(i) => {
                    *self = Self::Intervals { sum: Some(*i), count: 1, mean: false };
                }
                _ => {}
            },
            Self::Reals(sum, count) | Self::Average(sum, count) => {
                if let Value::Real(r) = value {
                    sum.add(*r);
                    *count += 1;
                } else if let Value::Decimal(d) = value {
                    *self = Self::decimals(*d, true);
                } else if let Value::Interval(i) = value {
                    *self = Self::Intervals { sum: Some(*i), count: 1, mean: true };
                }
            }
            Self::Intervals { sum, count, .. } => {
                if let Value::Interval(i) = value {
                    *count += 1;
                    *sum = sum.and_then(|sum| sum.plus(*i));
                }
            }
            Self::Decimals { sum, count, .. } => {
                if let (Value::Decimal(d), Some(total)) = (value, &mut *sum) {
                    *count += 1;
                    if total.add(*d).is_none() {
                        *sum = None;
                    }
                }
            }
            Self::Spread { count, mean, squares, .. } => {
                if let Value::Real(r) = value {
                    *count += 1.0;
                    let before = r - *mean;
                    *mean += before / *count;
                    *squares += before * (r - *mean);
                }
            }
            Self::Best(best, wanted) => {
                // Of 0.5 and 0.50 the last one stays, as in PostgreSQL.
                if best.is_null() || value.cmp(best) != wanted.reverse() {
                    *best = value.clone();
                }
            }
            Self::Texts(text, separator) => {
                let Value::Text(new) = value else { return };
                match text {
                    Some(text) => {
                        text.push_str(separator);
                        text.push_str(new);
                    }
                    None => *text = Some(new.to_string()),
                }
            }
            Self::Ordered(values, _) | Self::Array(values, _) => values.push(value.clone()),
            Self::Until(state, stop) => {
                let value = value.is_true();
                *state = Some(if value == *stop { value } else { state.unwrap_or(value) });
            }
        }
    }

    /// The result. Without any value it is `NULL`, or 0 for a count.
    pub fn result(&self) -> Result<Value> {
        Ok(match self {
            Self::Count(count) => Value::Integer(*count),
            Self::Integers(_, false) => Value::Null,
            Self::Integers(sum, true) => Value::Integer(
                i64::try_from(*sum).map_err(|_| err!(Runtime, "integer overflow in sum()"))?,
            ),
            Self::Reals(sum, _) => Value::Real(sum.total()?),
            Self::Average(_, 0) => Value::Null,
            Self::Average(sum, count) => Value::Real(sum.total()? / *count as f64),
            Self::Intervals { sum, count, mean } => {
                let result = if *mean { sum.and_then(|sum| sum.over(*count as f64)) } else { *sum };
                Value::Interval(result.ok_or_else(too_far)?)
            }
            Self::Decimals { sum, count, mean } => {
                let mut result = sum.and_then(decimal::Sum::total);
                if *mean {
                    result = result.and_then(|total| total.over((*count).into()));
                }
                Value::Decimal(result.ok_or_else(too_long)?)
            }
            Self::Spread { count, squares, root, sample, .. } => {
                let freedom = count - f64::from(u8::from(*sample));
                if freedom <= 0.0 {
                    return Ok(Value::Null);
                }
                let spread = squares / freedom;
                let spread = if *root { spread.sqrt() } else { spread };
                if !spread.is_finite() {
                    return Err(err!(Runtime, "the result is out of range"));
                }
                Value::Real(spread)
            }
            Self::Best(best, _) => best.clone(),
            Self::Texts(text, _) => text.as_deref().map_or(Value::Null, Value::text),
            Self::Array(values, _) if values.is_empty() => Value::Null,
            Self::Array(values, of) => Array::value(*of, values.clone()),
            Self::Ordered(values, function) => pick(values, *function)?,
            Self::Until(state, _) => state.map_or(Value::Null, Value::Boolean),
        })
    }
}

/// Picks one of some values that are in order.
fn pick(values: &[Value], function: AggregateFunction) -> Result<Value> {
    let Some(last) = values.len().checked_sub(1) else { return Ok(Value::Null) };
    let AggregateFunction::Percentile { at, between } = function else {
        let mut best = &values[..0];
        for equal in values.chunk_by(|a, b| a == b) {
            best = if equal.len() > best.len() { equal } else { best };
        }
        return Ok(best[0].clone());
    };
    if !between {
        let place = (at.0 * values.len() as f64).ceil() as usize;
        return Ok(values[place.clamp(1, last + 1) - 1].clone());
    }
    let place = at.0 * last as f64;
    let (below, above) = (place.floor() as usize, (place.ceil() as usize).min(last));
    let part = place - place.floor();
    Ok(match (&values[below], &values[above]) {
        (Value::Real(a), Value::Real(b)) => Value::Real(a + (b - a) * part),
        (Value::Interval(a), Value::Interval(b)) => {
            let way = b.plus(a.times(-1.0).ok_or_else(too_far)?).and_then(|way| way.times(part));
            Value::Interval(way.and_then(|way| a.plus(way)).ok_or_else(too_far)?)
        }
        (value, _) => value.clone(),
    })
}

/// All aggregates of one group.
pub struct Group(Vec<State>);

struct State {
    result: Accumulator,
    seen: Option<Seen>,
    /// Values that wait to be put in order, after the bytes to sort them by.
    waiting: Vec<(Vec<u8>, Value)>,
}

/// The values that a `DISTINCT` aggregate has met.
#[derive(Default)]
struct Seen {
    all: FastSet<Value>,
    /// Equal values often come one after another, for example out of an index.
    last: Value,
}

impl Group {
    pub fn new(aggregates: &[Aggregate]) -> Self {
        let start = |a: &Aggregate| {
            let separator = a.separator.as_deref().unwrap_or_default();
            State {
                result: Accumulator::new(a.function, separator),
                seen: a.distinct.then(Seen::default),
                waiting: Vec::new(),
            }
        };
        Self(aggregates.iter().map(start).collect())
    }

    fn add(
        &mut self,
        aggregates: &[Aggregate],
        row: &[Value],
        ctx: &Ctx,
        held: &mut Held,
    ) -> Result<()> {
        for (aggregate, state) in aggregates.iter().zip(&mut self.0) {
            let State { result: state, seen, waiting } = state;
            if let Some(filter) = &aggregate.filter
                && !passes(std::slice::from_ref(filter), row, ctx)?
            {
                continue;
            }
            let Some(arg) = &aggregate.arg else {
                state.add(&Value::Null);
                continue;
            };
            let value = arg.eval(row, ctx)?;
            let is_array = matches!(state, Accumulator::Array(..));
            if value.is_null() && !is_array {
                continue;
            }
            let grows =
                is_array || matches!(state, Accumulator::Texts(..) | Accumulator::Ordered(..));
            if let Some(seen) = seen {
                if (seen.last == value && !value.is_null()) || !seen.all.insert(value.clone()) {
                    continue;
                }
                seen.last = value.clone();
                held.row(ctx, std::slice::from_ref(&value))?;
            } else if grows {
                held.row(ctx, std::slice::from_ref(&value))?;
            }
            if !aggregate.order.is_empty() {
                let bytes = sort_bytes(&aggregate.order, row, ctx)?;
                held.bytes(ctx, bytes.len() as u64 + 24)?;
                waiting.push((bytes, value));
                continue;
            }
            state.add(&value);
        }
        Ok(())
    }

    fn finish(&self, mut key: Row) -> Result<Row> {
        for State { result, waiting, .. } in &self.0 {
            if waiting.is_empty() {
                key.push(result.result()?);
                continue;
            }
            let mut order: Vec<_> = waiting.iter().collect();
            order.sort_by(|a, b| a.0.cmp(&b.0));
            let mut result = result.clone();
            order.into_iter().for_each(|(_, value)| result.add(value));
            key.push(result.result()?);
        }
        Ok(key)
    }
}

pub struct HashAggregate {
    pub input: BoxedOperator,
    pub keys: Vec<Scalar>,
    pub aggregates: Vec<Aggregate>,
    /// The keys of groups that exist even without rows.
    pub always: Vec<Row>,
    pub built: Option<(KeyTable, Vec<Group>)>,
    pub at: usize,
    pub held: Held,
}

impl Operator for HashAggregate {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if self.built.is_none() {
            let mut table = KeyTable::new(self.keys.len());
            let mut groups = Vec::new();
            let mut key = Vec::new();
            let mut row = Vec::new();
            for group in &self.always {
                key.clone_from(group);
                table.insert(&mut key);
                groups.push(Group::new(&self.aggregates));
            }
            while self.input.next_into(ctx, &mut row)? {
                eval_into(&mut key, &self.keys, &row, ctx)?;
                let (index, new) = table.insert(&mut key);
                if new {
                    let states = 100 * self.aggregates.len() as u64;
                    self.held.bytes(ctx, size(table.key(index)) + states)?;
                    groups.push(Group::new(&self.aggregates));
                }
                groups[index].add(&self.aggregates, &row, ctx, &mut self.held)?;
            }
            self.built = Some((table, groups));
        }
        let (table, groups) = self.built.as_ref().expect("just built");
        let Some(group) = groups.get(self.at) else { return Ok(None) };
        self.at += 1;
        group.finish(table.key(self.at - 1).to_vec()).map(Some)
    }

    fn reset(&mut self) {
        self.input.reset();
        self.built = None;
        self.held.release();
        self.at = 0;
    }
}

/// Needs rows of the same group to follow each other. Without keys all rows
/// are one group, which exists even without rows.
pub struct SortedAggregate {
    pub input: BoxedOperator,
    pub keys: Vec<Scalar>,
    pub aggregates: Vec<Aggregate>,
    pub current: Option<(Row, Group)>,
    pub done: bool,
    pub scratch: Row,
    pub held: Held,
}

impl Operator for SortedAggregate {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if self.done {
            return Ok(None);
        }
        if self.keys.is_empty() && self.current.is_none() {
            self.current = Some((Vec::new(), Group::new(&self.aggregates)));
        }
        let mut key = Vec::new();
        while self.input.next_into(ctx, &mut self.scratch)? {
            let row = &self.scratch;
            eval_into(&mut key, &self.keys, row, ctx)?;
            if let Some((current, group)) = &mut self.current
                && *current == key
            {
                group.add(&self.aggregates, row, ctx, &mut self.held)?;
                continue;
            }
            let mut group = Group::new(&self.aggregates);
            self.held.release();
            group.add(&self.aggregates, row, ctx, &mut self.held)?;
            if let Some((key, done)) = self.current.replace((key, group)) {
                return done.finish(key).map(Some);
            }
            key = Vec::new();
        }
        self.done = true;
        self.current.take().map(|(key, group)| group.finish(key)).transpose()
    }

    fn reset(&mut self) {
        self.input.reset();
        self.current = None;
        self.done = false;
        self.held.release();
    }
}
