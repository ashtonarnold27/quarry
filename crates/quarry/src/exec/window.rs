//! Window functions: values computed from the rows around each row.

use std::ops::Range;

use super::aggregate::Accumulator;
use super::keys::sort_bytes;
use super::memory::{Held, size};
use super::{BoxedOperator, Ctx, Operator};
use crate::error::{Result, fail};
use crate::plan::{AggregateFunction, Scalar, SortKey, WindowFunction};
use crate::sql::ast::{Frame, FrameBound};
use crate::value::{Row, Value};

pub struct Call {
    pub function: WindowFunction,
    pub args: Vec<Scalar>,
    pub partition: Vec<SortKey>,
    pub order: Vec<SortKey>,
    pub frame: Option<Frame>,
}

pub struct Window {
    pub input: BoxedOperator,
    pub calls: Vec<Call>,
    pub rows: Option<std::vec::IntoIter<Row>>,
    pub held: Held,
}

impl Operator for Window {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if self.rows.is_none() {
            let mut rows = Vec::new();
            while let Some(row) = self.input.next(ctx)? {
                // Each function also needs a place and a result for the row.
                self.held.bytes(ctx, size(&row) + 100 * self.calls.len() as u64)?;
                rows.push(row);
            }
            for call in &self.calls {
                let results = call.compute(&rows, ctx)?;
                for (row, result) in rows.iter_mut().zip(results) {
                    row.push(result);
                }
            }
            self.rows = Some(rows.into_iter());
        }
        Ok(self.rows.as_mut().expect("just made").next())
    }

    fn reset(&mut self) {
        self.input.reset();
        self.rows = None;
        self.held.release();
    }
}

/// A row while it is being placed: its partition, its rank in there, and which
/// row it is.
struct Place {
    partition: Vec<u8>,
    order: Vec<u8>,
    row: usize,
}

impl Call {
    /// One result for each row, in the order of the rows.
    fn compute(&self, rows: &[Row], ctx: &Ctx) -> Result<Vec<Value>> {
        let mut places = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            places.push(Place {
                partition: sort_bytes(&self.partition, row, ctx)?,
                order: sort_bytes(&self.order, row, ctx)?,
                row: i,
            });
        }
        places.sort_by(|a, b| (&a.partition, &a.order).cmp(&(&b.partition, &b.order)));
        let mut results = vec![Value::Null; rows.len()];
        for partition in places.chunk_by(|a, b| a.partition == b.partition) {
            self.fill(partition, rows, ctx, &mut results)?;
        }
        Ok(results)
    }

    fn fill(
        &self,
        partition: &[Place],
        rows: &[Row],
        ctx: &Ctx,
        results: &mut [Value],
    ) -> Result<()> {
        let count = partition.len();
        let arg = |i: usize, at: usize| self.args[i].eval(&rows[partition[at].row], ctx);
        // The first and the end of the rows that are equal in order.
        let mut peers: Vec<Range<usize>> = Vec::with_capacity(count);
        for group in partition.chunk_by(|a, b| a.order == b.order) {
            let start = peers.len();
            peers.resize(start + group.len(), start..start + group.len());
        }
        match self.function {
            WindowFunction::RowNumber => {
                for (at, place) in partition.iter().enumerate() {
                    results[place.row] = Value::Integer(at as i64 + 1);
                }
            }
            WindowFunction::Rank => {
                for (peers, place) in peers.iter().zip(partition) {
                    results[place.row] = Value::Integer(peers.start as i64 + 1);
                }
            }
            WindowFunction::DenseRank => {
                let mut rank = 0;
                for (at, place) in partition.iter().enumerate() {
                    rank += i64::from(peers[at].start == at);
                    results[place.row] = Value::Integer(rank);
                }
            }
            WindowFunction::Ntile => {
                let Value::Integer(buckets) = arg(0, 0)? else { return Ok(()) };
                if buckets < 1 {
                    fail!(Runtime, "ntile() needs at least one part");
                }
                // The first parts get one row more if it does not divide.
                let buckets = (buckets as u64).min(count as u64) as usize;
                let (size, extra) = (count / buckets, count % buckets);
                let big = extra * (size + 1);
                for (at, place) in partition.iter().enumerate() {
                    let part = if at < big { at / (size + 1) } else { extra + (at - big) / size };
                    results[place.row] = Value::Integer(part as i64 + 1);
                }
            }
            WindowFunction::Lag | WindowFunction::Lead => {
                for (at, place) in partition.iter().enumerate() {
                    let distance = match self.args.get(1) {
                        Some(expr) => expr.eval(&rows[place.row], ctx)?,
                        None => Value::Integer(1),
                    };
                    let Value::Integer(distance) = distance else { continue };
                    let ahead = if self.function == WindowFunction::Lead {
                        Some(distance)
                    } else {
                        distance.checked_neg()
                    };
                    let target = ahead
                        .and_then(|ahead| (at as i64).checked_add(ahead))
                        .and_then(|target| usize::try_from(target).ok())
                        .filter(|target| *target < count);
                    results[place.row] = match target {
                        Some(target) => arg(0, target)?,
                        None if self.args.len() > 2 => arg(2, at)?,
                        None => Value::Null,
                    };
                }
            }
            WindowFunction::FirstValue | WindowFunction::LastValue => {
                for (at, place) in partition.iter().enumerate() {
                    let frame = self.frame(at, count, &peers);
                    if !frame.is_empty() {
                        let first = self.function == WindowFunction::FirstValue;
                        let target = if first { frame.start } else { frame.end - 1 };
                        results[place.row] = arg(0, target)?;
                    }
                }
            }
            WindowFunction::Aggregate(function) => {
                let mut values = Vec::with_capacity(count);
                for at in 0..count {
                    values.push(match function {
                        // Any value will do to count a row.
                        AggregateFunction::CountRows => Value::Boolean(true),
                        _ => arg(0, at)?,
                    });
                }
                let new = || Accumulator::new(function, "");
                let (mut running, mut covered) = (new(), 0..0);
                for (at, place) in partition.iter().enumerate() {
                    let frame = self.frame(at, count, &peers);
                    // Most frames only grow at the end. Start again if not.
                    if frame.start != covered.start || frame.end < covered.end {
                        running = new();
                        covered = frame.start..frame.start;
                    }
                    for value in &values[covered.end..frame.end.max(covered.end)] {
                        ctx.step()?;
                        if !value.is_null() {
                            running.add(value);
                        }
                    }
                    covered.end = frame.end.max(covered.end);
                    results[place.row] = running.result()?;
                }
            }
        }
        Ok(())
    }

    /// The rows that a function sees from one row. By default that is every
    /// row up to this one and its equals, or all rows if there is no order.
    fn frame(&self, at: usize, count: usize, peers: &[Range<usize>]) -> Range<usize> {
        let Some(frame) = self.frame else {
            return 0..if self.order.is_empty() { count } else { peers[at].end };
        };
        let at = at as i64;
        let place = |bound| match bound {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::Preceding(n) => at - i64::from(n),
            FrameBound::CurrentRow => at,
            FrameBound::Following(n) => at + i64::from(n),
            FrameBound::UnboundedFollowing => count as i64 - 1,
        };
        let start = place(frame.start).clamp(0, count as i64);
        let end = (place(frame.end) + 1).clamp(start, count as i64);
        start as usize..end as usize
    }
}
