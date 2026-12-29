//! Turns a physical plan into operators.
//!
//! This is where columns become positions: each expression is rewritten for the
//! layout of the rows that it will see.

use std::cell::RefCell;
use std::rc::Rc;

use super::access::{Jumper, Reader, Scan, Test, take_tests};
use super::aggregate::{HashAggregate, SortedAggregate};
use super::eval::NoEnv;
use super::func::Function;
use super::join::{HashJoin, IndexJoin, Lateral, MergeJoin, NestedLoop, Probing};
use super::memory::Held;
use super::relational::*;
use super::sieve::Sieve;
use super::window::{Call, Window};
use super::{BoxedOperator, Ctx, Event, OpStats, Probe, RunOptions, SubPlanKind, SubPlanState};
use crate::catalog::COMPUTED;
use crate::error::Result;
use crate::plan::physical::{KeyRange, Op, Plan, QueryPlan};
use crate::plan::{Aggregate, ColId, JoinType, Scalar, SortKey, SubqueryKind};
use crate::storage::txn::Txn;
use crate::value::{Row, Value};

/// A query that is ready to run.
pub struct Execution<'a> {
    ctx: Ctx<'a>,
    root: BoxedOperator,
    slots: Vec<usize>,
    result: Held,
}

/// Everything that was measured, by the number of the operator. Numbers count
/// the plan from the top down, then each subquery.
#[derive(Clone, Debug, Default)]
pub struct Measured {
    pub stats: Vec<OpStats>,
    pub events: Vec<Event>,
}

impl<'a> Execution<'a> {
    pub fn new(plan: &QueryPlan, outputs: &[ColId], txn: &'a Txn, options: RunOptions<'a>) -> Self {
        let mut builder = Builder {
            plan,
            given: options.params,
            now: options.now,
            params: Vec::new(),
            states: Vec::new(),
            first: Vec::new(),
            measure: options.clock.is_some(),
            sieves: Vec::new(),
        };
        let mut next = count(&plan.root);
        for subplan in &plan.subplans {
            builder.first.push(next);
            next += count(&subplan.plan);
        }
        let root = builder.build(&plan.root, &mut 0);
        let slots = positions(outputs, &plan.root.columns);
        let mut ctx = Ctx::new(txn, options, next);
        ctx.subplans = builder.states.into_iter().map(RefCell::new).collect();
        txn.watch(options.trace > 0);
        Self { ctx, root, slots, result: Held::default() }
    }

    pub fn next_row(&mut self) -> Result<Option<Row>> {
        let row = self.root.next(&self.ctx)?;
        Ok(row.map(|row| self.slots.iter().map(|&slot| row[slot].clone()).collect()))
    }

    /// Counts a row of the result that the caller keeps.
    pub fn hold(&mut self, row: &[Value]) -> Result<()> {
        self.result.row(&self.ctx, row)
    }

    pub fn finish(self) -> Measured {
        self.ctx.txn.watch(false);
        Measured { stats: self.ctx.stats.into_inner(), events: self.ctx.events.into_inner() }
    }
}

pub fn count(plan: &Plan) -> usize {
    1 + plan.inputs().into_iter().map(count).sum::<usize>()
}

fn is_const(expr: &Scalar) -> bool {
    matches!(expr, Scalar::Const(_))
}

fn positions(wanted: &[ColId], layout: &[ColId]) -> Vec<usize> {
    let place = |id: &ColId| layout.iter().position(|other| other == id);
    wanted.iter().map(|id| place(id).expect("the planner keeps needed columns")).collect()
}

struct Builder<'p> {
    plan: &'p QueryPlan,
    given: &'p [Value],
    now: i64,
    /// The outer columns that the subquery being built depends on.
    params: Vec<ColId>,
    /// One for each place where a subquery is used.
    states: Vec<SubPlanState>,
    /// The number of the first operator of each subquery.
    first: Vec<usize>,
    measure: bool,
    /// What the joins above the operator being built tell its scans.
    sieves: Vec<(ColId, Rc<Sieve>)>,
}

/// The column of a slot, if it can be found in a record.
fn stored(reader: &Reader, slot: usize) -> Option<usize> {
    reader.wanted.get(slot).copied().filter(|ordinal| *ordinal < COMPUTED)
}

impl Builder<'_> {
    fn build(&mut self, plan: &Plan, number: &mut usize) -> BoxedOperator {
        let id = *number;
        *number += 1;
        let inner: BoxedOperator = match &plan.op {
            Op::Scan(access) => {
                let ranges = self.ranges(access.ranges.as_deref(), &[]);
                let mut reader = Reader::new(access, ranges);
                let mut filter = self.resolve_all(&access.filter, &plan.columns);
                if !access.covering {
                    reader.tests = take_tests(&mut filter, |slot| stored(&reader, slot));
                }
                for (ordinal, id) in &access.columns {
                    let own = self.sieves.iter().filter(|(other, _)| other == id);
                    reader.tests.extend(own.map(|(_, s)| (*ordinal, Test::Listed(s.clone()))));
                }
                for jump in &access.jumps {
                    let own = self.sieves.iter().filter(|(id, _)| *id == jump.column);
                    reader.jumpers.extend(own.map(|(_, sieve)| Jumper {
                        index: jump.index.clone(),
                        most: jump.most,
                        sieve: sieve.clone(),
                    }));
                }
                reader.tests.sort_by_key(|(ordinal, _)| *ordinal);
                Box::new(Scan { reader, filter, started: false, width: 0 })
            }
            Op::Values { rows } => {
                let rows = rows.iter().map(|row| self.resolve_all(row, &[])).collect();
                Box::new(Values { rows, at: 0 })
            }
            Op::Series { args } => {
                Box::new(Series { args: self.resolve_all(args, &[]), state: None })
            }
            Op::Unnest { args, counted } => Box::new(Unnest {
                args: self.resolve_all(args, &[]),
                counted: *counted,
                arrays: None,
                at: 0,
            }),
            Op::Filter { input, predicates } => {
                let predicates = self.resolve_all(predicates, &input.columns);
                Box::new(Filter { input: self.build(input, number), predicates })
            }
            Op::Project { input, exprs } => {
                let exprs = exprs.iter().map(|(_, e)| self.resolve(e, &input.columns)).collect();
                Box::new(Project { input: self.build(input, number), exprs, scratch: Vec::new() })
            }
            Op::HashJoin { kind, left, right, keys, on } => {
                let both = [&left.columns[..], &right.columns].concat();
                let mut sieves = Vec::new();
                for (i, (key, _)) in keys.iter().enumerate() {
                    if let (Scalar::Column(id), JoinType::Inner | JoinType::Semi) = (key, kind)
                        && left.wants_sieve(*id)
                    {
                        let sieve = Rc::new(Sieve::default());
                        self.sieves.push((*id, sieve.clone()));
                        sieves.push((i, sieve));
                    }
                }
                Box::new(HashJoin {
                    sieves,
                    kind: *kind,
                    left_keys: keys.iter().map(|(k, _)| self.resolve(k, &left.columns)).collect(),
                    right_keys: keys.iter().map(|(_, k)| self.resolve(k, &right.columns)).collect(),
                    on: self.resolve_all(on, &both),
                    left_width: left.columns.len(),
                    right_width: right.columns.len(),
                    left: self.build(left, number),
                    right: self.build(right, number),
                    built: None,
                    probe: Probing::default(),
                    leftover: 0,
                    scratch: Vec::new(),
                })
            }
            Op::MergeJoin { left, right, keys, on } => {
                let both = [&left.columns[..], &right.columns].concat();
                Box::new(MergeJoin {
                    left_key: self.resolve(&keys[0].0, &left.columns),
                    right_key: self.resolve(&keys[0].1, &right.columns),
                    on: self.resolve_all(on, &both),
                    left: self.build(left, number),
                    right: self.build(right, number),
                    started: false,
                    next_right: None,
                    current_left: None,
                    group: Vec::new(),
                    held: Held::default(),
                    group_key: Value::Null,
                    at: 0,
                })
            }
            Op::IndexJoin { kind, left, right } => {
                let own = right.columns.iter().map(|(_, id)| *id).chain(right.rowid);
                let both: Vec<_> = left.columns.iter().copied().chain(own).collect();
                let ranges = self.ranges(right.ranges.as_deref(), &left.columns);
                let mut reader = Reader::new(right, ranges);
                let mut filter = self.resolve_all(&right.filter, &both);
                if !right.covering {
                    let own = |slot: usize| slot.checked_sub(left.columns.len());
                    let ordinal = |slot| stored(&reader, own(slot)?);
                    reader.tests = take_tests(&mut filter, ordinal);
                    reader.tests.sort_by_key(|(ordinal, _)| *ordinal);
                }
                Box::new(IndexJoin {
                    kind: *kind,
                    reader,
                    filter,
                    right_width: both.len() - left.columns.len(),
                    left: self.build(left, number),
                    left_row: Vec::new(),
                    matched: false,
                    open: false,
                })
            }
            Op::NestedLoop { kind, left, right, on } => {
                let both = [&left.columns[..], &right.columns].concat();
                Box::new(NestedLoop {
                    kind: *kind,
                    on: self.resolve_all(on, &both),
                    left_width: left.columns.len(),
                    right_width: right.columns.len(),
                    left: self.build(left, number),
                    right: self.build(right, number),
                    rows: None,
                    held: Held::default(),
                    matched_right: Vec::new(),
                    current: None,
                    at: 0,
                    leftover: 0,
                })
            }
            Op::Lateral { input, subplan, columns, outer } => {
                let inner = &self.plan.subplans[*subplan];
                let place = |id: &ColId| self.place(*id, &input.columns);
                let params = inner.params.iter().map(place).collect();
                let around = std::mem::replace(&mut self.params, inner.params.clone());
                let right = self.build(&inner.plan, &mut self.first[*subplan].clone());
                self.params = around;
                Box::new(Lateral {
                    left: self.build(input, number),
                    right,
                    slots: positions(columns, &inner.plan.columns),
                    params,
                    outer: *outer,
                    current: None,
                })
            }
            Op::Sort { input, keys, limit } => Box::new(Sort {
                keys: self.sort_keys(keys, &input.columns),
                input: self.build(input, number),
                limit: *limit,
                sorted: None,
                held: Held::default(),
            }),
            Op::Limit { input, limit, offset } => Box::new(Limit {
                input: self.build(input, number),
                limit: limit.unwrap_or(u64::MAX),
                offset: *offset,
                seen: 0,
            }),
            Op::HashAggregate { input, groups, aggregates, always } => Box::new(HashAggregate {
                always: always.clone(),
                keys: groups.iter().map(|(_, g)| self.resolve(g, &input.columns)).collect(),
                aggregates: self.aggregates(aggregates, &input.columns),
                input: self.build(input, number),
                built: None,
                held: Held::default(),
                at: 0,
            }),
            Op::SortedAggregate { input, groups, aggregates } => Box::new(SortedAggregate {
                keys: groups.iter().map(|(_, g)| self.resolve(g, &input.columns)).collect(),
                aggregates: self.aggregates(aggregates, &input.columns),
                input: self.build(input, number),
                current: None,
                held: Held::default(),
                done: false,
                scratch: Vec::new(),
            }),
            Op::Window { input, calls } => {
                let mut built = Vec::new();
                for (_, call) in calls {
                    let by = |expr: &Scalar| SortKey {
                        expr: expr.clone(),
                        descending: false,
                        nulls_first: true,
                    };
                    let partition: Vec<_> = call.partition.iter().map(by).collect();
                    built.push(Call {
                        function: call.function,
                        args: self.resolve_all(&call.args, &input.columns),
                        partition: self.sort_keys(&partition, &input.columns),
                        order: self.sort_keys(&call.order, &input.columns),
                        frame: call.frame.clone(),
                    });
                }
                Box::new(Window {
                    input: self.build(input, number),
                    calls: built,
                    rows: None,
                    held: Held::default(),
                })
            }
            Op::Union { inputs } => {
                let inputs = inputs.iter().map(|input| self.arranged(input, number)).collect();
                Box::new(Union { inputs, at: 0 })
            }
            Op::SetOp { op, all, left, right } => Box::new(SetOperation {
                left: self.arranged(left, number),
                right: self.arranged(right, number),
                except: *op == crate::sql::ast::SetOp::Except,
                all: *all,
                counts: None,
                held: Held::default(),
            }),
            Op::Recursive { id, base, step, all } => Box::new(Recursive {
                id: *id,
                base: self.arranged(base, number),
                step: self.arranged(step, number),
                seen: None,
                all: *all,
                in_step: false,
                fresh: Vec::new(),
                held: Default::default(),
            }),
            Op::Working { id, .. } => Box::new(Working { id: *id, rows: None, at: 0 }),
        };
        if self.measure {
            Box::new(Probe { id, inner, started: false, ended: false })
        } else {
            inner
        }
    }

    fn arranged(&mut self, (plan, columns): &(Plan, Vec<ColId>), number: &mut usize) -> Arranged {
        let slots = positions(columns, &plan.columns);
        Arranged { input: self.build(plan, number), slots }
    }

    fn ranges(&mut self, ranges: Option<&[KeyRange]>, layout: &[ColId]) -> Option<Vec<KeyRange>> {
        let mut limit = |limit: &Option<(Scalar, bool)>| {
            limit.as_ref().map(|(expr, inclusive)| (self.resolve(expr, layout), *inclusive))
        };
        let mut resolved = Vec::new();
        for range in ranges? {
            let (low, high) = (limit(&range.low), limit(&range.high));
            resolved.push(KeyRange { equal: range.equal.clone(), low, high });
        }
        for range in &mut resolved {
            range.equal = self.resolve_all(&range.equal, layout);
        }
        Some(resolved)
    }

    fn sort_keys(&mut self, keys: &[SortKey], layout: &[ColId]) -> Vec<SortKey> {
        let by = |key: &SortKey| SortKey {
            expr: self.resolve(&key.expr, layout),
            descending: key.descending,
            nulls_first: key.nulls_first,
        };
        keys.iter().map(by).collect()
    }

    fn aggregates(&mut self, list: &[(ColId, Aggregate)], layout: &[ColId]) -> Vec<Aggregate> {
        let mut resolved = Vec::new();
        for (_, aggregate) in list {
            resolved.push(Aggregate {
                arg: aggregate.arg.as_ref().map(|e| self.resolve(e, layout)),
                filter: aggregate.filter.as_ref().map(|e| self.resolve(e, layout)),
                separator: aggregate.separator.clone(),
                order: self.sort_keys(&aggregate.order, layout),
                ..*aggregate
            });
        }
        resolved
    }

    fn resolve_all(&mut self, exprs: &[Scalar], layout: &[ColId]) -> Vec<Scalar> {
        exprs.iter().map(|expr| self.resolve(expr, layout)).collect()
    }

    fn resolve(&mut self, expr: &Scalar, layout: &[ColId]) -> Scalar {
        let mut expr = expr.clone();
        expr.visit_mut(&mut |part| match part {
            Scalar::Column(id) => *part = self.place(*id, layout),
            Scalar::Call(Function::Now, _) => {
                *part = Scalar::Const(Value::Timestamp(self.now));
            }
            // Such as now() - INTERVAL '1 day', now that it is known. One that
            // fails may never have to run.
            Scalar::Binary { left, right, .. } if is_const(left) && is_const(right) => {
                if let Ok(value) = part.eval(&[], &NoEnv) {
                    *part = Scalar::Const(value);
                }
            }
            Scalar::Param(index, _) => *part = Scalar::Const(self.given[*index].clone()),
            Scalar::Subquery(subquery) => {
                let index = subquery.index.expect("every subquery was planned");
                *part = Scalar::SubPlan(self.subplan(index, layout));
            }
            _ => {}
        });
        expr
    }

    fn place(&self, id: ColId, layout: &[ColId]) -> Scalar {
        if let Some(slot) = layout.iter().position(|other| *other == id) {
            return Scalar::Slot(slot);
        }
        let slot = self.params.iter().position(|other| *other == id);
        Scalar::Outer(slot.unwrap_or_else(|| {
            panic!("column {} is not available here", self.plan.columns.label(id))
        }))
    }

    /// Builds a subquery. `layout` is the row of the query around it. The
    /// planner may repeat a condition where rows look different, so each use
    /// finds its parameters by itself.
    fn subplan(&mut self, index: usize, layout: &[ColId]) -> usize {
        let subplan = &self.plan.subplans[index];
        let kind = match &subplan.kind {
            SubqueryKind::Scalar => SubPlanKind::Scalar,
            SubqueryKind::Exists => SubPlanKind::Exists,
            SubqueryKind::In(value) => SubPlanKind::In(self.resolve(value, layout)),
            SubqueryKind::Rows(_) => unreachable!("only a lateral join reads rows"),
        };
        let params = subplan.params.iter().map(|id| self.place(*id, layout)).collect();
        let outer = std::mem::replace(&mut self.params, subplan.params.clone());
        let operator = Some(self.build(&subplan.plan, &mut self.first[index].clone()));
        self.params = outer;
        let slot = subplan.column.map_or(0, |id| positions(&[id], &subplan.plan.columns)[0]);
        self.states.push(SubPlanState { kind, params, operator, slot, cache: Default::default() });
        self.states.len() - 1
    }
}

/// Runs a plan to the end and collects its rows.
pub fn run(
    plan: &QueryPlan,
    outputs: &[ColId],
    txn: &Txn,
    options: RunOptions,
) -> Result<Vec<Row>> {
    let mut execution = Execution::new(plan, outputs, txn, options);
    let mut rows = Vec::new();
    while let Some(row) = execution.next_row()? {
        rows.push(row);
    }
    Ok(rows)
}
