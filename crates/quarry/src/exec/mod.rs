//! Runs physical plans.
//!
//! Every operator hands out one row at a time and asks its inputs for rows only
//! when it needs them (the Volcano model). So a `LIMIT` stops all work below it
//! at once, and only sorts, hash tables and windows ever hold many rows.

mod access;
mod aggregate;
pub mod build;
pub mod eval;
pub mod func;
mod join;
mod keys;
pub mod memory;
mod relational;
mod sieve;
mod window;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Result, fail};
use crate::storage::page::PageId;
use crate::storage::txn::Txn;
use crate::util::{FastMap, FastSet, Rng};
use crate::value::{Row, Value};
use eval::Env;
use memory::{Held, Meter};

pub type BoxedOperator = Box<dyn Operator>;

pub trait Operator {
    /// The next row, or none at the end.
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>>;
    /// Like `next`, but puts the row into a list that the caller uses again and
    /// again. Operators that make many rows override it, because then a row
    /// that nobody keeps needs no memory of its own.
    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        let next = self.next(ctx)?;
        Ok(next.map(|next| *row = next).is_some())
    }
    /// Starts again from the first row.
    fn reset(&mut self);
}

/// What one operator did, without its inputs except for the time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OpStats {
    pub rows: u64,
    /// How often it was started.
    pub loops: u64,
    /// How many of those it was stopped in before its last row, for example by
    /// a `LIMIT`.
    pub cut_short: u64,
    /// Milliseconds, its inputs included.
    pub time: f64,
    pub page_hits: u64,
    pub page_misses: u64,
    /// Keys of a join that a scan looked up instead of reading everything.
    pub jumped: u64,
}

/// One moment of a query, for the replay.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The operator read a page, which was in the cache or not.
    Page { op: usize, page: PageId, hit: bool },
    /// The operator handed a row to the one above.
    Row { op: usize, row: Row },
    /// The operator has no more rows.
    Done { op: usize },
}

#[derive(Clone, Copy)]
pub struct RunOptions<'a> {
    /// Gives the time in milliseconds. Without it nothing is measured.
    pub clock: Option<&'a dyn Fn() -> f64>,
    /// How many events to record.
    pub trace: usize,
    /// Rows to look at before giving up. It stops queries that run away.
    pub max_steps: u64,
    /// Set from outside to stop the query.
    pub interrupt: Option<&'a AtomicBool>,
    /// Bytes that all operators together may hold.
    pub max_memory: u64,
    pub seed: u64,
    /// Microseconds since 1970-01-01 when the transaction began.
    pub now: i64,
    /// Values for the parameters of a plan that was made without them.
    pub params: &'a [Value],
}

impl Default for RunOptions<'_> {
    fn default() -> Self {
        Self {
            clock: None,
            trace: 0,
            params: &[],
            max_steps: u64::MAX,
            interrupt: None,
            max_memory: u64::MAX,
            seed: 0,
            now: 0,
        }
    }
}

/// Everything that the operators of one query share.
pub struct Ctx<'a> {
    pub txn: &'a Txn,
    options: RunOptions<'a>,
    steps: Cell<u64>,
    meter: Meter,
    /// What the cached answers of all subqueries hold.
    answers: RefCell<Held>,
    rng: RefCell<Rng>,
    /// Values from outer queries, innermost last.
    params: RefCell<Vec<Rc<[Value]>>>,
    subplans: Vec<RefCell<SubPlanState>>,
    /// The rows of the last round of each recursive query.
    working: RefCell<FastMap<u32, Rc<Vec<Row>>>>,
    stats: RefCell<Vec<OpStats>>,
    current: Cell<Option<usize>>,
    pages_before: Cell<(u64, u64)>,
    events: RefCell<Vec<Event>>,
}

/// A subquery while the query runs.
struct SubPlanState {
    kind: SubPlanKind,
    params: Vec<crate::plan::Scalar>,
    /// Taken out while it runs.
    operator: Option<BoxedOperator>,
    slot: usize,
    /// Answers by parameters. An outer query often asks the same thing again.
    cache: FastMap<Vec<Value>, Answer>,
}

enum SubPlanKind {
    Scalar,
    Exists,
    In(crate::plan::Scalar),
}

#[derive(Clone)]
enum Answer {
    Value(Value),
    /// For `IN`: the values, and whether `NULL` was among them.
    Set(Rc<FastSet<Value>>, bool),
}

const MAX_CACHED_ANSWERS: usize = 10_000;

impl<'a> Ctx<'a> {
    fn new(txn: &'a Txn, options: RunOptions<'a>, operators: usize) -> Self {
        Self {
            txn,
            options,
            steps: Cell::new(0),
            meter: Meter::default(),
            answers: RefCell::default(),
            rng: RefCell::new(Rng::new(options.seed)),
            params: RefCell::default(),
            subplans: Vec::new(),
            working: RefCell::default(),
            stats: RefCell::new(vec![OpStats::default(); operators]),
            current: Cell::new(None),
            pages_before: Cell::new(txn.page_reads()),
            events: RefCell::default(),
        }
    }

    /// Operators call this for every row that they look at.
    fn step(&self) -> Result<()> {
        let steps = self.steps.get() + 1;
        self.steps.set(steps);
        if steps.is_multiple_of(1024)
            && self.options.interrupt.is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            fail!(Interrupted, "the query was stopped");
        }
        if steps > self.options.max_steps {
            fail!(Interrupted, "the query looked at {} rows without an end", steps - 1);
        }
        Ok(())
    }

    /// Books the pages read since the last call to the operator that runs now.
    fn settle_pages(&self) {
        let now = self.txn.page_reads();
        let before = self.pages_before.replace(now);
        let Some(op) = self.current.get() else { return };
        let stats = &mut self.stats.borrow_mut()[op];
        stats.page_hits += now.0 - before.0;
        stats.page_misses += now.1 - before.1;
        if self.options.trace > 0 {
            for (page, hit) in self.txn.take_trail() {
                self.record(Event::Page { op, page, hit });
            }
        }
    }

    fn jumped(&self, keys: usize) {
        if let Some(op) = self.current.get() {
            self.stats.borrow_mut()[op].jumped += keys as u64;
        }
    }

    fn record(&self, event: Event) {
        let mut events = self.events.borrow_mut();
        if events.len() < self.options.trace {
            events.push(event);
        }
    }

    fn forget_answers(&self) {
        self.answers.borrow_mut().release();
        for state in &self.subplans {
            // One that is running now belongs to an outer query, whose answers
            // do not depend on this round.
            if let Ok(mut state) = state.try_borrow_mut() {
                state.cache.clear();
            }
        }
    }

    fn answer(&self, index: usize, params: Vec<Value>) -> Result<Answer> {
        if let Some(answer) = self.subplans[index].borrow().cache.get(&params) {
            return Ok(answer.clone());
        }
        let (mut operator, slot) = {
            let mut state = self.subplans[index].borrow_mut();
            (state.operator.take().expect("a subquery never contains itself"), state.slot)
        };
        operator.reset();
        self.params.borrow_mut().push(params.clone().into());
        let result = self.ask(index, &mut *operator, slot);
        self.params.borrow_mut().pop();
        let mut state = self.subplans[index].borrow_mut();
        state.operator = Some(operator);
        let answer = result?;
        if state.cache.len() >= MAX_CACHED_ANSWERS {
            state.cache.clear();
            self.answers.borrow_mut().release();
        }
        state.cache.insert(params, answer.clone());
        Ok(answer)
    }

    fn ask(&self, index: usize, operator: &mut dyn Operator, slot: usize) -> Result<Answer> {
        let state = self.subplans[index].borrow();
        let is_in = matches!(state.kind, SubPlanKind::In(_));
        let is_exists = matches!(state.kind, SubPlanKind::Exists);
        drop(state);
        if is_exists {
            return Ok(Answer::Value(Value::Boolean(operator.next(self)?.is_some())));
        }
        if is_in {
            let (mut values, mut null) = (FastSet::default(), false);
            while let Some(mut row) = operator.next(self)? {
                let value = std::mem::take(&mut row[slot]);
                if value.is_null() {
                    null = true;
                } else {
                    self.answers.borrow_mut().row(self, std::slice::from_ref(&value))?;
                    values.insert(value);
                }
            }
            return Ok(Answer::Set(Rc::new(values), null));
        }
        let Some(mut row) = operator.next(self)? else { return Ok(Answer::Value(Value::Null)) };
        if operator.next(self)?.is_some() {
            fail!(Runtime, "a subquery used as a value gave more than one row");
        }
        Ok(Answer::Value(std::mem::take(&mut row[slot])))
    }
}

impl Env for Ctx<'_> {
    fn outer(&self, slot: usize) -> Value {
        self.params.borrow().last().expect("inside a subquery")[slot].clone()
    }

    fn subplan(&self, index: usize, row: &[Value]) -> Result<Value> {
        let (params, value) = {
            let state = self.subplans[index].borrow();
            let params: Result<Vec<_>> = state.params.iter().map(|p| p.eval(row, self)).collect();
            let value = match &state.kind {
                SubPlanKind::In(value) => value.eval(row, self)?,
                _ => Value::Null,
            };
            (params?, value)
        };
        Ok(match self.answer(index, params)? {
            Answer::Value(value) => value,
            Answer::Set(values, _) if values.contains(&value) => Value::Boolean(true),
            Answer::Set(values, null) => {
                // Not found, unless a NULL on either side leaves it open.
                let open = null || (value.is_null() && !values.is_empty());
                if open { Value::Null } else { Value::Boolean(false) }
            }
        })
    }

    fn now(&self) -> i64 {
        self.options.now
    }

    fn random(&self) -> f64 {
        (self.rng.borrow_mut().next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Measures the operator inside it.
struct Probe {
    id: usize,
    inner: BoxedOperator,
    started: bool,
    ended: bool,
}

impl Probe {
    fn measure(
        &mut self,
        ctx: &Ctx,
        run: impl FnOnce(&mut dyn Operator) -> Result<Option<Row>>,
    ) -> Result<Option<Row>> {
        let clock = ctx.options.clock.expect("probes exist only with a clock");
        ctx.settle_pages();
        let parent = ctx.current.replace(Some(self.id));
        let before = clock();
        let result = run(&mut *self.inner);
        let time = clock() - before;
        ctx.settle_pages();
        ctx.current.set(parent);
        {
            let stats = &mut ctx.stats.borrow_mut()[self.id];
            stats.time += time;
            if !std::mem::replace(&mut self.started, true) {
                stats.loops += 1;
                stats.cut_short += 1;
            }
            if matches!(result, Ok(None)) && !std::mem::replace(&mut self.ended, true) {
                stats.cut_short -= 1;
            }
            stats.rows += u64::from(matches!(result, Ok(Some(_))));
        }
        if ctx.options.trace > 0 {
            match &result {
                Ok(Some(row)) => ctx.record(Event::Row { op: self.id, row: row.clone() }),
                Ok(None) => ctx.record(Event::Done { op: self.id }),
                Err(_) => {}
            }
        }
        result
    }
}

impl Operator for Probe {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        self.measure(ctx, |inner| inner.next(ctx))
    }

    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        let list = std::mem::take(row);
        let next = self.measure(ctx, |inner| {
            let mut list = list;
            Ok(inner.next_into(ctx, &mut list)?.then_some(list))
        })?;
        Ok(next.map(|next| *row = next).is_some())
    }

    fn reset(&mut self) {
        self.started = false;
        self.ended = false;
        self.inner.reset();
    }
}
