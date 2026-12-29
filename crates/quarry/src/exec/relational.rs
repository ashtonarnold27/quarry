//! The other operators.

use std::collections::BinaryHeap;
use std::rc::Rc;

use super::access::passes;
use super::keys::{KeyTable, eval_into, sort_bytes};
use super::memory::{Held, size};
use super::{BoxedOperator, Ctx, Operator};
use crate::error::{Result, fail};
use crate::plan::{Scalar, SortKey};
use crate::time::Interval;
use crate::value::{Row, Value};

pub struct Values {
    pub rows: Vec<Vec<Scalar>>,
    pub at: usize,
}

impl Operator for Values {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let Some(row) = self.rows.get(self.at) else { return Ok(None) };
        self.at += 1;
        row.iter().map(|expr| expr.eval(&[], ctx)).collect::<Result<_>>().map(Some)
    }

    fn reset(&mut self) {
        self.at = 0;
    }
}

pub struct Series {
    pub args: Vec<Scalar>,
    /// The next number or time, the last one and the step.
    pub state: Option<(Option<i64>, i64, Step)>,
}

#[derive(Clone, Copy)]
pub enum Step {
    Number(i64),
    Interval(Interval),
}

impl Operator for Series {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let (next, stop, step) = match &mut self.state {
            Some(state) => state,
            None => {
                let (mut ends, mut step) = ([0, 0], Step::Number(1));
                let mut known = true;
                for (i, arg) in self.args.iter().enumerate() {
                    match arg.eval(&[], ctx)? {
                        Value::Integer(n) if i == 2 => step = Step::Number(n),
                        Value::Interval(interval) => step = Step::Interval(interval),
                        Value::Integer(n) | Value::Timestamp(n) => ends[i] = n,
                        _ => known = false,
                    }
                }
                let still = match step {
                    Step::Number(n) => n == 0,
                    Step::Interval(interval) => interval.length() == 0,
                };
                if still {
                    fail!(Runtime, "the step of generate_series cannot be 0");
                }
                self.state.insert((known.then_some(ends[0]), ends[1], step))
            }
        };
        let Some(value) = *next else { return Ok(None) };
        let falls = match step {
            Step::Number(n) => *n < 0,
            Step::Interval(interval) => interval.length() < 0,
        };
        if if falls { value < *stop } else { value > *stop } {
            return Ok(None);
        }
        ctx.step()?;
        let (after, value) = match step {
            Step::Number(n) => (value.checked_add(*n), Value::Integer(value)),
            Step::Interval(interval) => (interval.after(value), Value::Timestamp(value)),
        };
        *next = after;
        Ok(Some(vec![value]))
    }

    fn reset(&mut self) {
        self.state = None;
    }
}

/// The items of arrays, side by side. A shorter one is filled up with `NULL`.
pub struct Unnest {
    pub args: Vec<Scalar>,
    /// Whether a last column counts the rows.
    pub counted: bool,
    pub arrays: Option<Vec<Value>>,
    pub at: usize,
}

impl Operator for Unnest {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let arrays = match &self.arrays {
            Some(arrays) => arrays,
            None => {
                let arrays = self.args.iter().map(|arg| arg.eval(&[], ctx)).collect::<Result<_>>();
                self.arrays.insert(arrays?)
            }
        };
        let mut row = Vec::with_capacity(arrays.len() + 1);
        let mut any = false;
        for array in arrays {
            let item =
                if let Value::Array(array) = array { array.items.get(self.at) } else { None };
            any |= item.is_some();
            row.push(item.cloned().unwrap_or_default());
        }
        if !any {
            return Ok(None);
        }
        ctx.step()?;
        self.at += 1;
        if self.counted {
            row.push(Value::Integer(self.at as i64));
        }
        Ok(Some(row))
    }

    fn reset(&mut self) {
        self.arrays = None;
        self.at = 0;
    }
}

pub struct Filter {
    pub input: BoxedOperator,
    pub predicates: Vec<Scalar>,
}

impl Operator for Filter {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        while let Some(row) = self.input.next(ctx)? {
            if passes(&self.predicates, &row, ctx)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        while self.input.next_into(ctx, row)? {
            if passes(&self.predicates, row, ctx)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn reset(&mut self) {
        self.input.reset();
    }
}

pub struct Project {
    pub input: BoxedOperator,
    pub exprs: Vec<Scalar>,
    pub scratch: Row,
}

impl Operator for Project {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let mut row = Vec::with_capacity(self.exprs.len());
        Ok(self.next_into(ctx, &mut row)?.then_some(row))
    }

    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        if !self.input.next_into(ctx, &mut self.scratch)? {
            return Ok(false);
        }
        eval_into(row, &self.exprs, &self.scratch, ctx)?;
        Ok(true)
    }

    fn reset(&mut self) {
        self.input.reset();
    }
}

pub struct Limit {
    pub input: BoxedOperator,
    pub limit: u64,
    pub offset: u64,
    pub seen: u64,
}

impl Operator for Limit {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let end = self.offset.saturating_add(self.limit);
        while self.seen < end {
            let Some(row) = self.input.next(ctx)? else { break };
            self.seen += 1;
            if self.seen > self.offset {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn reset(&mut self) {
        self.input.reset();
        self.seen = 0;
    }
}

/// Sorts everything, or keeps only the first rows in a heap whose top is the
/// next one to drop.
pub struct Sort {
    pub input: BoxedOperator,
    pub keys: Vec<SortKey>,
    pub limit: Option<u64>,
    pub sorted: Option<std::vec::IntoIter<Row>>,
    pub held: Held,
}

impl Operator for Sort {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if let Some(sorted) = &mut self.sorted {
            return Ok(sorted.next());
        }
        // The number breaks ties, so that equal rows keep their order.
        let mut number = 0u64;
        let mut entries: Vec<(Vec<u8>, u64, Row)>;
        if let Some(limit) = self.limit {
            let mut heap: BinaryHeap<(Vec<u8>, u64, Row)> = BinaryHeap::new();
            let mut row = Vec::new();
            while limit > 0 && self.input.next_into(ctx, &mut row)? {
                let key = sort_bytes(&self.keys, &row, ctx)?;
                number += 1;
                if heap.len() as u64 >= limit {
                    if heap.peek().is_some_and(|(worst, ..)| key >= *worst) {
                        continue;
                    }
                    heap.pop();
                }
                // A row that takes the place of another is about as large.
                if number <= limit {
                    self.held.bytes(ctx, size(&row) + key.len() as u64)?;
                }
                heap.push((key, number, std::mem::take(&mut row)));
            }
            entries = heap.into_vec();
        } else {
            entries = Vec::new();
            while let Some(row) = self.input.next(ctx)? {
                number += 1;
                let key = sort_bytes(&self.keys, &row, ctx)?;
                self.held.bytes(ctx, size(&row) + key.len() as u64)?;
                entries.push((key, number, row));
            }
        }
        entries.sort_unstable_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        let rows: Vec<Row> = entries.into_iter().map(|(_, _, row)| row).collect();
        Ok(self.sorted.insert(rows.into_iter()).next())
    }

    fn reset(&mut self) {
        self.input.reset();
        self.sorted = None;
        self.held.release();
    }
}

/// An input whose columns are put in a given order.
pub struct Arranged {
    pub input: BoxedOperator,
    pub slots: Vec<usize>,
}

impl Arranged {
    pub fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let row = self.input.next(ctx)?;
        Ok(row.map(|row| self.slots.iter().map(|&slot| row[slot].clone()).collect()))
    }
}

pub struct Union {
    pub inputs: Vec<Arranged>,
    pub at: usize,
}

impl Operator for Union {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        while let Some(input) = self.inputs.get_mut(self.at) {
            if let Some(row) = input.next(ctx)? {
                return Ok(Some(row));
            }
            self.at += 1;
        }
        Ok(None)
    }

    fn reset(&mut self) {
        self.inputs.iter_mut().for_each(|input| input.input.reset());
        self.at = 0;
    }
}

/// `INTERSECT` and `EXCEPT`. With `ALL` each row of the right side cancels, or
/// allows, one row of the left. Otherwise every result comes once.
pub struct SetOperation {
    pub left: Arranged,
    pub right: Arranged,
    pub except: bool,
    pub all: bool,
    /// The rows of the right side with their number, and of the left side that
    /// were given out.
    pub counts: Option<(KeyTable, Vec<u64>)>,
    pub held: Held,
}

impl Operator for SetOperation {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if self.counts.is_none() {
            let mut table = KeyTable::new(self.right.slots.len());
            let mut counts = Vec::new();
            while let Some(mut row) = self.right.next(ctx)? {
                let bytes = size(&row);
                let (index, new) = table.insert(&mut row);
                if new {
                    self.held.bytes(ctx, bytes)?;
                    counts.push(0);
                }
                counts[index] += 1;
            }
            self.counts = Some((table, counts));
        }
        let (table, counts) = self.counts.as_mut().expect("just made");
        while let Some(row) = self.left.next(ctx)? {
            let (index, new) = table.insert(&mut row.clone());
            if new {
                self.held.row(ctx, &row)?;
                counts.push(0);
            }
            let count = &mut counts[index];
            let in_right = *count > 0;
            if self.all {
                *count = count.saturating_sub(1);
                if in_right != self.except {
                    return Ok(Some(row));
                }
            } else if self.except {
                if !in_right {
                    // Seen now, so it will not come again.
                    *count = 1;
                    return Ok(Some(row));
                }
            } else if in_right {
                *count = 0;
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn reset(&mut self) {
        self.left.input.reset();
        self.right.input.reset();
        self.counts = None;
        self.held.release();
    }
}

pub struct Recursive {
    pub id: u32,
    pub base: Arranged,
    pub step: Arranged,
    /// Rows seen so far, unless repeats are allowed.
    pub seen: Option<KeyTable>,
    pub all: bool,
    pub in_step: bool,
    /// The rows of this round.
    pub fresh: Vec<Row>,
    /// For `seen`, `fresh` and the round before it.
    pub held: [Held; 3],
}

impl Operator for Recursive {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if !self.all && self.seen.is_none() {
            self.seen = Some(KeyTable::new(self.base.slots.len()));
        }
        loop {
            let input = if self.in_step { &mut self.step } else { &mut self.base };
            if let Some(row) = input.next(ctx)? {
                ctx.step()?;
                if let Some(seen) = &mut self.seen {
                    if !seen.insert(&mut row.clone()).1 {
                        continue;
                    }
                    self.held[0].row(ctx, &row)?;
                }
                self.held[1].row(ctx, &row)?;
                self.fresh.push(row.clone());
                return Ok(Some(row));
            }
            if self.fresh.is_empty() {
                ctx.working.borrow_mut().remove(&self.id);
                return Ok(None);
            }
            // The next round sees only what this one added.
            let rows = Rc::new(std::mem::take(&mut self.fresh));
            ctx.working.borrow_mut().insert(self.id, rows);
            self.held[2] = std::mem::take(&mut self.held[1]);
            ctx.forget_answers();
            self.step.input.reset();
            self.in_step = true;
        }
    }

    fn reset(&mut self) {
        self.base.input.reset();
        self.step.input.reset();
        self.seen = None;
        self.in_step = false;
        self.fresh.clear();
        self.held.iter_mut().for_each(Held::release);
    }
}

pub struct Working {
    pub id: u32,
    pub rows: Option<Rc<Vec<Row>>>,
    pub at: usize,
}

impl Operator for Working {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let rows = self
            .rows
            .get_or_insert_with(|| ctx.working.borrow().get(&self.id).cloned().unwrap_or_default());
        self.at += 1;
        Ok(rows.get(self.at - 1).cloned())
    }

    fn reset(&mut self) {
        self.rows = None;
        self.at = 0;
    }
}
