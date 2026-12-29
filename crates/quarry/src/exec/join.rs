//! Four ways to join.

use std::rc::Rc;

use super::access::{Reader, passes};
use super::keys::{KeyTable, eval_into};
use super::memory::Held;
use super::sieve::Sieve;
use super::{BoxedOperator, Ctx, Operator};
use crate::error::Result;
use crate::plan::{JoinType, Scalar};
use crate::value::{Row, Value};

fn join_into(row: &mut Row, left: &[Value], right: &[Value]) {
    row.clear();
    row.reserve(left.len() + right.len());
    row.extend_from_slice(left);
    row.extend_from_slice(right);
}

fn joined(left: &[Value], right: &[Value]) -> Row {
    let mut row = Vec::new();
    join_into(&mut row, left, right);
    row
}

fn padded(mut left: Row, nulls: usize) -> Row {
    left.resize(left.len() + nulls, Value::Null);
    left
}

/// What to do with a left row once its matches are known.
fn finish(kind: JoinType, left: Row, matched: bool, right_width: usize) -> Option<Row> {
    match kind {
        JoinType::Left | JoinType::Full if !matched => Some(padded(left, right_width)),
        JoinType::Anti if !matched => Some(left),
        _ => None,
    }
}

/// The same for a left row whose list is used again: puts what there is to
/// return into `row`, and says if there is anything.
fn finish_into(
    kind: JoinType,
    left: &mut Row,
    matched: bool,
    right_width: usize,
    row: &mut Row,
) -> bool {
    let nulls = match kind {
        JoinType::Left | JoinType::Full if !matched => right_width,
        JoinType::Anti if !matched => 0,
        JoinType::Semi if matched => 0,
        _ => return false,
    };
    std::mem::swap(row, left);
    left.clear();
    left.reserve(row.len());
    row.resize(row.len() + nulls, Value::Null);
    true
}

pub struct HashJoin {
    pub kind: JoinType,
    pub left: BoxedOperator,
    pub right: BoxedOperator,
    pub left_keys: Vec<Scalar>,
    pub right_keys: Vec<Scalar>,
    pub on: Vec<Scalar>,
    pub left_width: usize,
    pub right_width: usize,
    pub built: Option<Built>,
    pub probe: Probing,
    /// For a full join: the next right row to check for a match.
    pub leftover: usize,
    pub scratch: Vec<Value>,
    /// For some of the keys, the scan on the left that wants to know them.
    pub sieves: Vec<(usize, Rc<Sieve>)>,
}

/// The right side, by key.
pub struct Built {
    table: KeyTable,
    /// The first and last row of each key.
    ends: Vec<(u32, u32)>,
    rows: Vec<Row>,
    /// The next row with the same key.
    next: Vec<u32>,
    matched: Vec<bool>,
    held: Held,
}

/// A left row, and the right row to compare with next.
#[derive(Default)]
pub struct Probing {
    left: Row,
    /// False before the first row and once all is known about the present one.
    open: bool,
    at: u32,
    matched: bool,
}

const NONE: u32 = u32::MAX;

impl HashJoin {
    fn build(&mut self, ctx: &Ctx) -> Result<Built> {
        let mut built = Built {
            table: KeyTable::new(self.right_keys.len()),
            ends: Vec::new(),
            rows: Vec::new(),
            next: Vec::new(),
            matched: Vec::new(),
            held: Held::default(),
        };
        while let Some(row) = self.right.next(ctx)? {
            eval_into(&mut self.scratch, &self.right_keys, &row, ctx)?;
            let at = built.rows.len() as u32;
            if self.scratch.iter().any(Value::is_null) {
                // It matches nothing, but a full join still wants to see it.
                if self.kind != JoinType::Full {
                    continue;
                }
            } else {
                let (key, new) = built.table.insert(&mut self.scratch);
                if new {
                    built.held.row(ctx, built.table.key(key))?;
                    built.ends.push((at, at));
                } else {
                    let last = std::mem::replace(&mut built.ends[key].1, at);
                    built.next[last as usize] = at;
                }
            }
            built.held.row(ctx, &row)?;
            built.rows.push(row);
            built.next.push(NONE);
        }
        if self.kind == JoinType::Full {
            built.matched = vec![false; built.rows.len()];
        }
        for (key, sieve) in &self.sieves {
            let bytes = sieve.fill((0..built.table.len()).map(|i| &built.table.key(i)[*key]));
            built.held.bytes(ctx, bytes)?;
        }
        Ok(built)
    }
}

impl Operator for HashJoin {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let mut row = Vec::new();
        Ok(self.next_into(ctx, &mut row)?.then_some(row))
    }

    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        if self.built.is_none() {
            self.built = Some(self.build(ctx)?);
        }
        let built = self.built.as_mut().expect("just built");
        if built.rows.is_empty() && matches!(self.kind, JoinType::Inner | JoinType::Semi) {
            return Ok(false);
        }
        let probe = &mut self.probe;
        loop {
            if !probe.open {
                if !self.left.next_into(ctx, &mut probe.left)? {
                    break;
                }
                eval_into(&mut self.scratch, &self.left_keys, &probe.left, ctx)?;
                let known = !self.scratch.iter().any(Value::is_null);
                let key = if known { built.table.find(&self.scratch) } else { None };
                probe.at = key.map_or(NONE, |key| built.ends[key].0);
                probe.matched = false;
                probe.open = true;
            }
            while probe.at != NONE {
                let at = probe.at as usize;
                probe.at = built.next[at];
                ctx.step()?;
                // A semi join without further conditions never needs the row.
                if !self.kind.keeps_right() && self.on.is_empty() {
                    probe.matched = true;
                    break;
                }
                join_into(row, &probe.left, &built.rows[at]);
                if passes(&self.on, row, ctx)? {
                    probe.matched = true;
                    if self.kind == JoinType::Full {
                        built.matched[at] = true;
                    }
                    if self.kind.keeps_right() {
                        return Ok(true);
                    }
                    break;
                }
            }
            probe.open = false;
            if finish_into(self.kind, &mut probe.left, probe.matched, self.right_width, row) {
                return Ok(true);
            }
        }
        while let Some(matched) = built.matched.get(self.leftover) {
            let right = &built.rows[self.leftover];
            self.leftover += 1;
            if !matched {
                join_into(row, &vec![Value::Null; self.left_width], right);
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.built = None;
        self.probe.open = false;
        self.leftover = 0;
    }
}

/// Both inputs are sorted by the key, with `NULL` first.
pub struct MergeJoin {
    pub left: BoxedOperator,
    pub right: BoxedOperator,
    pub left_key: Scalar,
    pub right_key: Scalar,
    pub on: Vec<Scalar>,
    pub started: bool,
    /// The row after the present group.
    pub next_right: Option<(Value, Row)>,
    pub current_left: Option<(Value, Row)>,
    /// All right rows with the same key, because each left row with that key
    /// needs all of them.
    pub group: Vec<Row>,
    pub group_key: Value,
    pub held: Held,
    pub at: usize,
}

impl MergeJoin {
    fn read_left(&mut self, ctx: &Ctx) -> Result<()> {
        self.at = 0;
        self.current_left = match self.left.next(ctx)? {
            Some(row) => Some((self.left_key.eval(&row, ctx)?, row)),
            None => None,
        };
        Ok(())
    }

    fn read_right(&mut self, ctx: &Ctx) -> Result<Option<(Value, Row)>> {
        ctx.step()?;
        let next = match self.right.next(ctx)? {
            Some(row) => Some((self.right_key.eval(&row, ctx)?, row)),
            None => None,
        };
        Ok(std::mem::replace(&mut self.next_right, next))
    }
}

impl Operator for MergeJoin {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if !std::mem::replace(&mut self.started, true) {
            self.read_left(ctx)?;
            self.read_right(ctx)?;
        }
        loop {
            let Some((key, left)) = &self.current_left else { return Ok(None) };
            if key.is_null() || self.group.is_empty() || *key > self.group_key {
                if key.is_null() {
                    self.read_left(ctx)?;
                    continue;
                }
                // Let the right side catch up, then collect its next group.
                self.group.clear();
                self.held.release();
                let key = key.clone();
                while self.next_right.as_ref().is_some_and(|(k, _)| k.is_null() || *k < key) {
                    self.read_right(ctx)?;
                }
                let Some((group_key, _)) = &self.next_right else { return Ok(None) };
                self.group_key = group_key.clone();
                while self.next_right.as_ref().is_some_and(|(k, _)| *k == self.group_key) {
                    let (_, row) = self.read_right(ctx)?.expect("just seen");
                    self.held.row(ctx, &row)?;
                    self.group.push(row);
                }
                self.at = 0;
                continue;
            }
            if *key < self.group_key || self.at == self.group.len() {
                self.read_left(ctx)?;
                continue;
            }
            ctx.step()?;
            let row = joined(left, &self.group[self.at]);
            self.at += 1;
            if passes(&self.on, &row, ctx)? {
                return Ok(Some(row));
            }
        }
    }

    fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.started = false;
        self.next_right = None;
        self.current_left = None;
        self.group.clear();
        self.held.release();
        self.at = 0;
    }
}

pub struct IndexJoin {
    pub kind: JoinType,
    pub left: BoxedOperator,
    pub reader: Reader,
    /// Conditions on the joined row.
    pub filter: Vec<Scalar>,
    pub right_width: usize,
    /// The present left row, and whether it has found a match.
    pub left_row: Row,
    pub matched: bool,
    /// False before the first left row and once a left row is done.
    pub open: bool,
}

impl Operator for IndexJoin {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let mut row = Vec::new();
        Ok(self.next_into(ctx, &mut row)?.then_some(row))
    }

    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        loop {
            if !self.open {
                if !self.left.next_into(ctx, &mut self.left_row)? {
                    return Ok(false);
                }
                self.reader.start(ctx, &self.left_row)?;
                self.matched = false;
                self.open = true;
            }
            let width = self.left_row.len();
            row.clear();
            row.reserve(width + self.right_width);
            row.extend_from_slice(&self.left_row);
            while self.reader.read(ctx, row)? {
                if passes(&self.filter, row, ctx)? {
                    self.matched = true;
                    if self.kind.keeps_right() {
                        return Ok(true);
                    }
                    break;
                }
                row.truncate(width);
            }
            self.open = false;
            if finish_into(self.kind, &mut self.left_row, self.matched, self.right_width, row) {
                return Ok(true);
            }
        }
    }

    fn reset(&mut self) {
        self.left.reset();
        self.reader.stop();
        self.open = false;
    }
}

pub struct NestedLoop {
    pub kind: JoinType,
    pub left: BoxedOperator,
    pub right: BoxedOperator,
    pub on: Vec<Scalar>,
    pub left_width: usize,
    pub right_width: usize,
    /// The right side, read once and then kept.
    pub rows: Option<Rc<Vec<Row>>>,
    pub held: Held,
    pub matched_right: Vec<bool>,
    pub current: Option<(Row, bool)>,
    pub at: usize,
    pub leftover: usize,
}

impl Operator for NestedLoop {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let rows = match &self.rows {
            Some(rows) => rows.clone(),
            None => {
                let mut rows = Vec::new();
                while let Some(row) = self.right.next(ctx)? {
                    self.held.row(ctx, &row)?;
                    rows.push(row);
                }
                if self.kind == JoinType::Full {
                    self.matched_right = vec![false; rows.len()];
                }
                self.rows.insert(Rc::new(rows)).clone()
            }
        };
        loop {
            let Some((left, matched)) = &mut self.current else {
                let Some(left) = self.left.next(ctx)? else { break };
                self.current = Some((left, false));
                self.at = 0;
                continue;
            };
            while let Some(right) = rows.get(self.at) {
                self.at += 1;
                ctx.step()?;
                let row = joined(left, right);
                if passes(&self.on, &row, ctx)? {
                    *matched = true;
                    if self.kind == JoinType::Full {
                        self.matched_right[self.at - 1] = true;
                    }
                    if self.kind.keeps_right() {
                        return Ok(Some(row));
                    }
                    break;
                }
            }
            let (left, matched) = self.current.take().expect("it was there");
            if matched && self.kind == JoinType::Semi {
                return Ok(Some(left));
            }
            if let Some(row) = finish(self.kind, left, matched, self.right_width) {
                return Ok(Some(row));
            }
        }
        while let Some(matched) = self.matched_right.get(self.leftover) {
            self.leftover += 1;
            if !matched {
                let nulls = vec![Value::Null; self.left_width];
                return Ok(Some(joined(&nulls, &rows[self.leftover - 1])));
            }
        }
        Ok(None)
    }

    fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.rows = None;
        self.held.release();
        self.matched_right.clear();
        self.current = None;
        self.at = 0;
        self.leftover = 0;
    }
}

/// Runs the right side again for each row of the left, which it can see.
pub struct Lateral {
    pub left: BoxedOperator,
    pub right: BoxedOperator,
    /// Where the wanted columns are in a row of the right side.
    pub slots: Vec<usize>,
    /// What the right side needs to know of a left row.
    pub params: Vec<Scalar>,
    pub outer: bool,
    /// The left row, its parameters, and whether it found a partner.
    pub current: Option<(Row, Rc<[Value]>, bool)>,
}

impl Operator for Lateral {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        loop {
            if self.current.is_none() {
                let Some(row) = self.left.next(ctx)? else { return Ok(None) };
                ctx.step()?;
                let params = self.params.iter().map(|p| p.eval(&row, ctx));
                let params: Vec<Value> = params.collect::<Result<_>>()?;
                self.right.reset();
                self.current = Some((row, params.into(), false));
            }
            let (row, params, matched) = self.current.as_mut().expect("it was just set");
            ctx.params.borrow_mut().push(params.clone());
            let right = self.right.next(ctx);
            ctx.params.borrow_mut().pop();
            if let Some(right) = right? {
                *matched = true;
                let mut both = Vec::with_capacity(row.len() + self.slots.len());
                both.extend_from_slice(row);
                both.extend(self.slots.iter().map(|&slot| right[slot].clone()));
                return Ok(Some(both));
            }
            let (mut row, _, matched) = self.current.take().expect("it is set");
            if self.outer && !matched {
                row.resize(row.len() + self.slots.len(), Value::Null);
                return Ok(Some(row));
            }
        }
    }

    fn reset(&mut self) {
        self.left.reset();
        self.current = None;
    }
}
