//! Window functions: values computed from the rows around each row.

use std::ops::Range;

use super::aggregate::Accumulator;
use super::keys::sort_bytes;
use super::memory::{Held, size};
use super::{BoxedOperator, Ctx, Operator};
use crate::error::{Result, fail};
use crate::plan::{AggregateFunction, Frame, FrameBound, Scalar, SortKey, WindowFunction};
use crate::sql::ast::{Exclude, FrameUnit};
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

/// What a partition looks like, to find the frames of its rows.
struct Shape {
    count: usize,
    /// The rows that are equal to each one in order.
    peers: Vec<Range<usize>>,
    /// The groups of equal rows, and the group of each row. Only for `GROUPS`.
    groups: Vec<Range<usize>>,
    group_of: Vec<usize>,
    /// The value that orders each row, and the furthest ones that it sees. Only
    /// for distances in values.
    own: Vec<Value>,
    /// The rows that have such a value. The others are all at one end.
    known: Range<usize>,
    furthest: [Vec<Value>; 2],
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
        let shape = self.shape(peers, arg)?;
        let peers = &shape.peers;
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
            WindowFunction::PercentRank | WindowFunction::CumeDist => {
                for (peers, place) in peers.iter().zip(partition) {
                    let (before, all) = if self.function == WindowFunction::CumeDist {
                        (peers.end, count)
                    } else {
                        (peers.start, (count - 1).max(1))
                    };
                    results[place.row] = Value::Real(before as f64 / all as f64);
                }
            }
            WindowFunction::FirstValue | WindowFunction::LastValue | WindowFunction::NthValue => {
                for (at, place) in partition.iter().enumerate() {
                    let nth = match self.function {
                        WindowFunction::NthValue => match arg(1, at)? {
                            Value::Integer(n) if n < 1 => {
                                fail!(Runtime, "nth_value() counts from 1")
                            }
                            Value::Integer(n) => usize::try_from(n - 1).unwrap_or(usize::MAX),
                            _ => continue,
                        },
                        _ => 0,
                    };
                    let parts = self.parts(at, &shape);
                    let target = if self.function == WindowFunction::LastValue {
                        parts.into_iter().flatten().next_back()
                    } else {
                        // Without going through all the rows before it.
                        let mut left = nth;
                        parts.into_iter().find_map(|part| {
                            let found = (left < part.len()).then(|| part.start + left);
                            left = left.saturating_sub(part.len());
                            found
                        })
                    };
                    if let Some(target) = target {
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
                if self.frame.as_ref().is_some_and(|f| f.without != Exclude::Nothing) {
                    for (at, place) in partition.iter().enumerate() {
                        let mut state = new();
                        for value in self.parts(at, &shape).into_iter().flat_map(|p| &values[p]) {
                            ctx.step()?;
                            if !value.is_null() {
                                state.add(value);
                            }
                        }
                        results[place.row] = state.result()?;
                    }
                    return Ok(());
                }
                let (mut running, mut covered) = (new(), 0..0);
                for (at, place) in partition.iter().enumerate() {
                    let frame = self.frame(at, &shape);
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

    /// Gathers what the frames of a partition depend on.
    fn shape(
        &self,
        peers: Vec<Range<usize>>,
        arg: impl Fn(usize, usize) -> Result<Value>,
    ) -> Result<Shape> {
        let count = peers.len();
        let mut shape = Shape {
            count,
            peers,
            groups: Vec::new(),
            group_of: Vec::new(),
            own: Vec::new(),
            known: 0..0,
            furthest: [Vec::new(), Vec::new()],
        };
        let Some(frame) = &self.frame else { return Ok(shape) };
        if frame.unit == FrameUnit::Groups {
            for (at, peers) in shape.peers.iter().enumerate() {
                if peers.start == at {
                    shape.groups.push(peers.clone());
                }
                shape.group_of.push(shape.groups.len() - 1);
            }
        }
        let all = |i: usize| (0..count).map(|at| arg(i, at)).collect::<Result<Vec<_>>>();
        for (bound, values) in [frame.start, frame.end].into_iter().zip(&mut shape.furthest) {
            if let FrameBound::Value(i) = bound {
                *values = all(i)?;
                if shape.own.is_empty() {
                    shape.own = all(frame.own)?;
                    let start = shape.own.iter().take_while(|v| v.is_null()).count();
                    let known = shape.own[start..].partition_point(|v| !v.is_null());
                    shape.known = start..start + known;
                }
            }
        }
        Ok(shape)
    }

    /// The rows that a function sees from one row. By default that is every
    /// row up to this one and its equals, or all rows if there is no order.
    fn frame(&self, at: usize, shape: &Shape) -> Range<usize> {
        let Shape { count, peers, .. } = shape;
        let Some(frame) = &self.frame else {
            return 0..if self.order.is_empty() { *count } else { peers[at].end };
        };
        // Where the frame would begin and end if it were only one place wide.
        let place = |bound, side: usize| -> Range<usize> {
            let moved = |distance: i64| match frame.unit {
                FrameUnit::Rows => {
                    let place = (at as i64 + distance).clamp(-1, *count as i64);
                    if place < 0 { 0..0 } else { place as usize..(place as usize + 1).min(*count) }
                }
                FrameUnit::Range => peers[at].clone(),
                FrameUnit::Groups => {
                    let group = shape.group_of[at] as i64 + distance;
                    match usize::try_from(group) {
                        Ok(group) => shape.groups.get(group).cloned().unwrap_or(*count..*count),
                        Err(_) => 0..0,
                    }
                }
            };
            match bound {
                FrameBound::First => 0..0,
                FrameBound::Before(n) => moved(-n),
                FrameBound::Current => moved(0),
                FrameBound::After(n) => moved(n),
                FrameBound::Last => *count..*count,
                FrameBound::Value(_) => {
                    let furthest = &shape.furthest[side][at];
                    if furthest.is_null() {
                        // Rows without a value see only each other.
                        return peers[at].clone();
                    }
                    let (missing, rest) = (shape.known.start, &shape.own[shape.known.clone()]);
                    let falls = self.order[0].descending;
                    let before = |v: &Value| if falls { v > furthest } else { v < furthest };
                    let upto = |v: &Value| if falls { v >= furthest } else { v <= furthest };
                    missing + rest.partition_point(before)..missing + rest.partition_point(upto)
                }
            }
        };
        let (start, end) = (place(frame.start, 0).start, place(frame.end, 1).end);
        start..end.max(start)
    }

    /// The frame without the rows that it leaves out.
    fn parts(&self, at: usize, shape: &Shape) -> [Range<usize>; 3] {
        let whole = self.frame(at, shape);
        let without = self.frame.as_ref().map_or(Exclude::Nothing, |frame| frame.without);
        let peers = &shape.peers[at];
        let (left, right, middle) = match without {
            Exclude::Nothing => return [whole, 0..0, 0..0],
            Exclude::CurrentRow => (at, at + 1, 0..0),
            Exclude::Group => (peers.start, peers.end, 0..0),
            Exclude::Ties => (peers.start, peers.end, at..at + 1),
        };
        let cut = |start: usize, end: usize| {
            let start = start.max(whole.start);
            start..end.min(whole.end).max(start)
        };
        [cut(0, left), cut(middle.start, middle.end), cut(right, shape.count)]
    }
}
