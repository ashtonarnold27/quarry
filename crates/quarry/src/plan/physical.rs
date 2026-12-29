//! Chooses how to run a plan.
//!
//! For each part of a query the planner builds every sensible physical plan,
//! guesses its cost, and keeps the cheap ones. A plan that costs more may still
//! be worth keeping if its rows come out in a useful order, because that can
//! save a sort later. Joins are ordered by dynamic programming over sets of
//! tables, as in System R: the best plan for a set is built from the best plans
//! for its parts.

use std::sync::Arc;

use super::cost::*;
use super::partial::{covers, parts_of};
use super::rules::{RuleOptions, Step, equal_to, implied, optimize};
use super::scalar::{Scalar, SubqueryKind};
use super::*;
use crate::catalog::COMPUTED;
use crate::catalog::Index;
use crate::codec::prefix_end;
use crate::exec::eval::like_prefix;
use crate::exec::func::Function;
use crate::regex;
use crate::sql::ast::BinaryOp;
use crate::storage::btree::Shape;
use crate::storage::txn::Txn;
use crate::util::{FastMap, FastSet};

/// Join any number of tables up to this by trying every shape of tree.
const MAX_BUSHY: usize = 8;
/// Up to this, try every order but only add one table at a time. Beyond it,
/// always join the pair that looks cheapest.
const MAX_ORDERED: usize = 12;
/// Plans to keep for one part of a query.
const MAX_KEPT: usize = 6;
const MAX_RANGES: usize = 256;

pub type Plan = Arc<Physical>;

#[derive(Clone, Debug)]
pub struct Physical {
    pub op: Op,
    /// The layout of a row.
    pub columns: Vec<ColId>,
    pub rows: f64,
    /// The cost until the first row, and until the last.
    pub startup: f64,
    pub cost: f64,
    pub order: Order,
}

/// What is known about the order of rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Order {
    /// Sorted by these columns, each with whether it falls. `NULL` counts as
    /// the smallest value.
    keys: Vec<(ColId, bool)>,
    /// Columns with the same value in every row.
    fixed: Vec<ColId>,
}

/// A part of an index: rows whose first key columns equal `equal`, and whose
/// next one lies between the limits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyRange {
    pub equal: Vec<Scalar>,
    /// Each limit with whether it belongs to the range.
    pub low: Option<(Scalar, bool)>,
    pub high: Option<(Scalar, bool)>,
}

/// Looks the keys of a join up instead of reading a whole table. Nobody can
/// tell beforehand how many keys there will be, so this is decided while the
/// query runs.
#[derive(Clone, Debug)]
pub struct Jump {
    pub column: ColId,
    /// Without an index the column is the key of the table itself.
    pub index: Option<Arc<Index>>,
    /// With more keys than this, reading everything is thought to be cheaper.
    pub most: usize,
}

/// Reads a table, by itself or through an index.
#[derive(Clone, Debug)]
pub struct Access {
    pub table: Arc<Table>,
    pub alias: String,
    pub index: Option<Arc<Index>>,
    /// Parts to read, in order. None means everything.
    pub ranges: Option<Vec<KeyRange>>,
    /// The index has every column, so the table is not touched.
    pub covering: bool,
    pub reverse: bool,
    /// Whoever reads this does not care how often a row comes, so the scan may
    /// leave out rows that are like the one before.
    pub once: bool,
    /// A hash join above has listed its keys by the time this is read. Rows
    /// whose value in one of these columns is not among them can be dropped.
    pub sieves: Vec<ColId>,
    /// Better ways to read it, if that list turns out to be short.
    pub jumps: Vec<Jump>,
    pub columns: Vec<(usize, ColId)>,
    pub rowid: Option<ColId>,
    pub filter: Vec<Scalar>,
}

#[derive(Clone, Debug)]
pub enum Op {
    Scan(Access),
    Values {
        rows: Vec<Vec<Scalar>>,
    },
    Series {
        args: Vec<Scalar>,
    },
    Unnest {
        args: Vec<Scalar>,
        counted: bool,
    },
    Filter {
        input: Plan,
        predicates: Vec<Scalar>,
    },
    Project {
        input: Plan,
        exprs: Vec<(ColId, Scalar)>,
    },
    /// Builds a hash table of the right side and looks up each left row.
    HashJoin {
        kind: JoinType,
        left: Plan,
        right: Plan,
        keys: Vec<(Scalar, Scalar)>,
        on: Vec<Scalar>,
    },
    /// Walks through two sorted inputs side by side.
    MergeJoin {
        left: Plan,
        right: Plan,
        keys: Vec<(Scalar, Scalar)>,
        on: Vec<Scalar>,
    },
    /// Looks up the matches of each left row through an index.
    IndexJoin {
        kind: JoinType,
        left: Plan,
        right: Access,
    },
    /// Compares every pair of rows.
    NestedLoop {
        kind: JoinType,
        left: Plan,
        right: Plan,
        on: Vec<Scalar>,
    },
    /// Runs a subquery for each row, and joins the row with what it gives.
    Lateral {
        input: Plan,
        /// The place of the subquery.
        subplan: usize,
        columns: Vec<ColId>,
        outer: bool,
    },
    /// Keeps only the first rows if there is a limit.
    Sort {
        input: Plan,
        keys: Vec<SortKey>,
        limit: Option<u64>,
    },
    Limit {
        input: Plan,
        limit: Option<u64>,
        offset: u64,
    },
    HashAggregate {
        input: Plan,
        groups: Vec<(ColId, Scalar)>,
        aggregates: Vec<(ColId, Aggregate)>,
        /// Groups that exist even without rows.
        always: Vec<Vec<Value>>,
    },
    /// For rows that are sorted by group: holds one group at a time.
    SortedAggregate {
        input: Plan,
        groups: Vec<(ColId, Scalar)>,
        aggregates: Vec<(ColId, Aggregate)>,
    },
    Window {
        input: Plan,
        calls: Vec<(ColId, WindowCall)>,
    },
    Union {
        inputs: Vec<(Plan, Vec<ColId>)>,
    },
    SetOp {
        op: SetOp,
        all: bool,
        left: (Plan, Vec<ColId>),
        right: (Plan, Vec<ColId>),
    },
    Recursive {
        id: u32,
        base: (Plan, Vec<ColId>),
        step: (Plan, Vec<ColId>),
        all: bool,
    },
    Working {
        id: u32,
        name: String,
    },
}

/// The plan of a subquery inside an expression.
#[derive(Clone, Debug)]
pub struct SubPlan {
    pub kind: SubqueryKind,
    pub plan: Plan,
    /// Columns of the outer row that it depends on.
    pub params: Vec<ColId>,
    pub column: Option<ColId>,
}

/// One thing the planner could have done.
#[derive(Clone, Debug)]
pub struct Alternative {
    /// What it was deciding, such as how to read a table.
    pub subject: String,
    pub name: String,
    pub detail: String,
    pub rows: f64,
    pub cost: f64,
    pub chosen: bool,
}

#[derive(Clone, Debug)]
pub struct QueryPlan {
    pub root: Plan,
    pub subplans: Vec<SubPlan>,
    pub columns: Columns,
    pub steps: Vec<Step>,
    pub alternatives: Vec<Alternative>,
}

/// What the planner may use. Turning things off shows what they are worth, and
/// lets tests check that every plan gives the same result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannerOptions {
    pub rules: RuleOptions,
    pub index_scans: bool,
    pub hash_joins: bool,
    pub merge_joins: bool,
    pub index_joins: bool,
    /// Hash joins tell the scans below which keys can match.
    pub sieves: bool,
    /// Such a scan looks the keys up, no matter if that seems cheaper.
    pub always_jump: bool,
    /// Without it tables are joined in the order they are written.
    pub reorder_joins: bool,
    /// Keep notes about how the plan came about, to be shown.
    pub record: bool,
}

impl Default for PlannerOptions {
    fn default() -> Self {
        Self {
            rules: RuleOptions::default(),
            index_scans: true,
            hash_joins: true,
            merge_joins: true,
            index_joins: true,
            sieves: true,
            always_jump: false,
            reorder_joins: true,
            record: false,
        }
    }
}

/// Rewrites a plan and chooses how to run it.
pub fn plan(
    logical: Logical,
    outputs: &[ColId],
    columns: Columns,
    txn: &Txn,
    options: PlannerOptions,
) -> Result<QueryPlan> {
    let run = |logical, mut columns, rules: RuleOptions| -> Result<QueryPlan> {
        let mut steps = Vec::new();
        let notes = options.record.then_some(&mut steps);
        let plan = optimize(logical, outputs, &mut columns, rules, notes);
        let mut planner = Planner::new(columns, txn, options);
        let root = planner.root(&plan)?;
        planner.mark_chosen(&root);
        let mut subplans = std::mem::take(&mut planner.subplans);
        if options.sieves {
            subplans.iter_mut().for_each(|s| s.plan = planner.add_sieves(&s.plan));
        }
        let root = if options.sieves { planner.add_sieves(&root) } else { root };
        Ok(QueryPlan {
            root,
            subplans,
            columns: planner.columns,
            steps,
            alternatives: planner.alternatives,
        })
    };
    let has_subquery = {
        let mut found = false;
        logical.visit_tree(&mut |node| node.visit_exprs(&mut |e| found |= e.has_subquery()));
        found
    };
    if !options.rules.decorrelate || !has_subquery {
        return run(logical, columns, options.rules);
    }
    // Answering a subquery for all rows at once does not pay if only a few of
    // them are ever asked about. So try both.
    let best = run(logical.clone(), columns.clone(), options.rules)?;
    let other = run(logical, columns, RuleOptions { decorrelate: false, ..options.rules })?;
    if other.root.cost < best.root.cost {
        return Ok(other);
    }
    Ok(best)
}

impl Logical {
    fn visit_tree(&self, f: &mut dyn FnMut(&Self)) {
        f(self);
        self.inputs().iter().for_each(|input| input.visit_tree(f));
    }
}

impl Order {
    /// Whether rows in this order need no sorting for `wanted`.
    fn satisfies(&self, wanted: &[SortKey]) -> bool {
        let mut have = self.keys.iter().filter(|(id, _)| !self.fixed.contains(id));
        wanted.iter().all(|key| {
            let Scalar::Column(id) = key.expr else { return false };
            self.fixed.contains(&id)
                || (key.nulls_first != key.descending
                    && have.next().is_some_and(|h| *h == (id, key.descending)))
        })
    }

    /// Whether equal values of these columns always come one after another.
    fn groups(&self, columns: &[ColId]) -> bool {
        let mut open: Vec<_> = columns.iter().filter(|id| !self.fixed.contains(id)).collect();
        for (id, _) in self.keys.iter().filter(|(id, _)| !self.fixed.contains(id)) {
            if open.is_empty() {
                break;
            }
            match open.iter().position(|c| *c == id) {
                Some(at) => drop(open.remove(at)),
                None => return false,
            }
        }
        open.is_empty()
    }

    /// The part of the order that is left when only some columns are.
    fn keep(&self, columns: &[ColId]) -> Self {
        let keys = self.keys.iter().take_while(|(id, _)| columns.contains(id)).copied().collect();
        let fixed = self.fixed.iter().filter(|id| columns.contains(id)).copied().collect();
        Self { keys, fixed }
    }

    /// The order after a projection, which may give a column another id.
    fn through(&self, exprs: &[(ColId, Scalar)]) -> Self {
        let find = |id: &ColId| {
            exprs.iter().find(|(_, expr)| *expr == Scalar::Column(*id)).map(|(id, _)| *id)
        };
        let keys = self.keys.iter().map_while(|(id, falls)| Some((find(id)?, *falls)));
        Self { keys: keys.collect(), fixed: self.fixed.iter().filter_map(find).collect() }
    }

    /// Whether this order is at least as useful as another.
    fn covers(&self, other: &Self) -> bool {
        self.keys.starts_with(&other.keys) && other.fixed.iter().all(|id| self.fixed.contains(id))
    }
}

/// A table with its conditions, before it is decided how to read it.
struct Relation<'a> {
    table: &'a Arc<Table>,
    alias: &'a str,
    columns: &'a [(usize, ColId)],
    rowid: Option<ColId>,
    instance: Option<u32>,
    filter: Vec<Scalar>,
}

impl Relation<'_> {
    fn of(plan: &Logical) -> Option<Relation<'_>> {
        let (scan, filter) = match plan {
            Logical::Filter { input, predicates } => (&**input, predicates.clone()),
            other => (other, Vec::new()),
        };
        let Logical::Scan { table, alias, columns, rowid } = scan else { return None };
        Some(Relation { table, alias, columns, rowid: *rowid, instance: None, filter })
    }

    fn column_id(&self, ordinal: usize) -> Option<ColId> {
        self.columns.iter().find(|(i, _)| *i == ordinal).map(|(_, id)| *id)
    }

    fn ids(&self) -> Vec<ColId> {
        self.columns.iter().map(|(_, id)| *id).chain(self.rowid).collect()
    }
}

/// The plans found so far for one set of tables.
#[derive(Default)]
struct Found {
    plans: Vec<Plan>,
    /// Keep the beaten ones as well, to show them.
    keep_all: bool,
}

impl Found {
    /// Adds a plan, unless one is known that beats it in all respects. Most are
    /// beaten, so a plan is only built after this test.
    fn offer(
        &mut self,
        rows: f64,
        (startup, cost): (f64, f64),
        order: &Order,
        build: impl FnOnce() -> (Op, Vec<ColId>),
    ) {
        let beats = |k: &Plan| k.cost <= cost && k.startup <= startup && k.order.covers(order);
        if self.keep_all || !self.plans.iter().any(beats) {
            let (op, columns) = build();
            self.plans.push(make(op, columns, rows, startup, cost, order.clone()));
        }
    }
}

/// A way to read a relation, with the numbers that its cost follows from.
struct Path {
    access: Access,
    /// The share of the table that the ranges cut out.
    covered: f64,
    /// The share that also passes the filter.
    passed: f64,
    /// At most one row can match.
    single: bool,
    order: Order,
}

impl Path {
    /// Looks one row up by the key of its table. Nothing is better than that.
    fn is_sure(&self) -> bool {
        self.single && self.access.index.is_none()
    }
}

struct Planner<'a> {
    columns: Columns,
    txn: &'a Txn,
    options: PlannerOptions,
    subplans: Vec<SubPlan>,
    /// The size of each tree, by root page.
    shapes: FastMap<u32, Shape>,
    /// Columns by which some sort, group or join would like its rows sorted.
    interesting: FastSet<ColId>,
    falling: FastSet<ColId>,
    /// Rows expected from each working table of a recursive query.
    working: FastMap<u32, f64>,
    alternatives: Vec<Alternative>,
    /// The plan behind each alternative.
    considered: Vec<Plan>,
}

impl<'a> Planner<'a> {
    fn new(columns: Columns, txn: &'a Txn, options: PlannerOptions) -> Self {
        Self {
            columns,
            txn,
            options,
            subplans: Vec::new(),
            shapes: FastMap::default(),
            interesting: FastSet::default(),
            falling: FastSet::default(),
            working: FastMap::default(),
            alternatives: Vec::new(),
            considered: Vec::new(),
        }
    }

    fn root(&mut self, logical: &Logical) -> Result<Plan> {
        self.measure(logical)?;
        self.find_interesting(logical);
        let mut logical = logical.clone();
        self.plan_subqueries(&mut logical)?;
        Ok(cheapest(&self.plans(&logical)?))
    }

    /// Looks up the size of every table and index in the plan.
    fn measure(&mut self, plan: &Logical) -> Result<()> {
        if let Logical::Scan { table, .. } = plan {
            let indexes = table.indexes.iter().map(|index| (index.tree(), index.imagined));
            for (tree, imagined) in indexes.chain([(table.tree(), None)]) {
                if !self.shapes.contains_key(&tree.root) {
                    let shape = imagined.map_or_else(|| tree.estimate(self.txn), Ok)?;
                    self.shapes.insert(tree.root, shape);
                }
            }
        }
        for input in plan.inputs() {
            self.measure(input)?;
        }
        Ok(())
    }

    fn find_interesting(&mut self, plan: &Logical) {
        match plan {
            Logical::Sort { keys, .. } => {
                for key in keys {
                    if let Scalar::Column(id) = key.expr {
                        self.interesting.insert(id);
                        if key.descending {
                            self.falling.insert(id);
                        }
                    }
                }
            }
            Logical::Aggregate { groups, aggregates, .. } => {
                self.interesting.extend(groups.iter().flat_map(|(_, e)| e.columns()));
                if let ([], [(_, aggregate)]) = (&groups[..], &aggregates[..])
                    && let Some(Scalar::Column(id)) = aggregate.arg
                {
                    self.interesting.insert(id);
                    if aggregate.function == AggregateFunction::Max {
                        self.falling.insert(id);
                    }
                }
            }
            Logical::Join { on, .. } => {
                for condition in on {
                    if let Scalar::Binary { op: BinaryOp::Eq, .. } = condition {
                        self.interesting.extend(condition.columns());
                    }
                }
            }
            // A column may get another id here.
            Logical::Project { exprs, .. } => {
                for (id, expr) in exprs {
                    if let Scalar::Column(from) = expr {
                        for wanted in [&mut self.interesting, &mut self.falling] {
                            if wanted.contains(id) {
                                wanted.insert(*from);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        plan.inputs().iter().for_each(|input| self.find_interesting(input));
    }

    fn plan_subqueries(&mut self, plan: &mut Logical) -> Result<()> {
        let mut result = Ok(());
        plan.visit_exprs_mut(&mut |expr| {
            expr.visit_mut(&mut |part| {
                if let Scalar::Subquery(subquery) = part
                    && result.is_ok()
                {
                    match self.root(&subquery.plan) {
                        Ok(plan) => {
                            let params = subquery.plan.free_columns();
                            let (kind, column) = (subquery.kind.clone(), subquery.column);
                            subquery.index = Some(self.subplans.len());
                            self.subplans.push(SubPlan { kind, plan, params, column });
                        }
                        Err(error) => result = Err(error),
                    }
                }
            });
        });
        result?;
        let mut result = Ok(());
        plan.for_each_input_mut(&mut |input| {
            if result.is_ok() {
                result = self.plan_subqueries(input);
            }
        });
        result
    }

    /// Cost of evaluating expressions: for each row, and once.
    fn expr_cost<'s>(&self, exprs: impl IntoIterator<Item = &'s Scalar>) -> (f64, f64) {
        let (mut each, mut once) = (0.0, 0.0);
        for expr in exprs {
            each += OPERATOR;
            for subquery in expr.subqueries() {
                let Some(plan) = subquery.index.map(|i| &self.subplans[i]) else { continue };
                // EXISTS stops at the first row.
                let cost = match plan.kind {
                    SubqueryKind::Exists => at_fraction(&plan.plan, 1.0 / plan.plan.rows.max(1.0)),
                    _ => plan.plan.cost,
                };
                if plan.params.is_empty() { once += cost } else { each += cost }
            }
        }
        (each, once)
    }

    fn table_rows(&self, table: &Table) -> f64 {
        self.shapes.get(&table.root).map_or(1000.0, |s| s.entries)
    }

    fn estimate<T>(&self, f: impl FnOnce(&Estimator) -> T) -> T {
        let rows = |instance| {
            let origins = (0..self.columns.len()).filter_map(|i| {
                self.columns.get(i as ColId).origin.as_ref().filter(|o| o.instance == instance)
            });
            origins.map(|o| self.table_rows(&o.table)).next().unwrap_or(1000.0)
        };
        f(&Estimator { columns: &self.columns, table_rows: &rows })
    }

    fn mark_chosen(&mut self, root: &Plan) {
        let mut used = Vec::new();
        collect(root, &mut used);
        self.subplans.iter().for_each(|s| collect(&s.plan, &mut used));
        for (alternative, plan) in self.alternatives.iter_mut().zip(&self.considered) {
            alternative.chosen = used.contains(&Arc::as_ptr(plan));
        }
    }

    fn consider(&mut self, subject: &str, plan: &Plan) {
        const MOST: usize = 400;
        if self.options.record && self.alternatives.len() < MOST {
            let (name, detail) = plan.describe(&self.columns);
            self.alternatives.push(Alternative {
                subject: subject.into(),
                name,
                detail,
                rows: plan.rows,
                cost: plan.cost,
                chosen: false,
            });
            self.considered.push(plan.clone());
        }
    }

    /// The plans worth keeping for a part of the query.
    fn plans(&mut self, logical: &Logical) -> Result<Vec<Plan>> {
        if let Some(mut relation) = Relation::of(logical) {
            relation.instance = relation
                .columns
                .first()
                .and_then(|(_, id)| self.columns.get(*id).origin.as_ref())
                .map(|o| o.instance);
            return Ok(self.scans(&relation));
        }
        Ok(prune(match logical {
            Logical::Scan { .. } => unreachable!("handled above"),
            Logical::Values { columns, rows } => {
                let (each, once) = self.expr_cost(rows.iter().flatten());
                let count = rows.len() as f64;
                let cost = count * ROW + each + once;
                let op = Op::Values { rows: rows.clone() };
                vec![make(op, columns.clone(), count, 0.0, cost, Order::default())]
            }
            Logical::Series { column, args } => {
                let number = |i: usize| match args.get(i) {
                    Some(Scalar::Const(Value::Integer(n))) => Some(*n as f64),
                    None => Some(1.0),
                    _ => None,
                };
                let time = |i: usize| match args.get(i) {
                    Some(Scalar::Const(Value::Timestamp(t))) => Some(*t as f64),
                    Some(Scalar::Const(Value::Interval(i))) => Some(i.length() as f64),
                    _ => None,
                };
                let number = |i| number(i).or_else(|| time(i));
                let rows = match (number(0), number(1), number(2)) {
                    (Some(start), Some(stop), Some(step)) if step != 0.0 => {
                        ((stop - start) / step + 1.0).max(0.0)
                    }
                    _ => 1000.0,
                };
                let op = Op::Series { args: args.clone() };
                vec![make(op, vec![*column], rows, 0.0, rows * ROW, Order::default())]
            }
            Logical::Unnest { columns, args } => {
                let length = |arg: &Scalar| match arg {
                    Scalar::Const(Value::Array(array)) => array.items.len() as f64,
                    _ => 10.0,
                };
                let rows = args.iter().map(length).fold(0.0, f64::max);
                let counted = columns.len() > args.len();
                let op = Op::Unnest { args: args.clone(), counted };
                vec![make(op, columns.clone(), rows, 0.0, rows * ROW, Order::default())]
            }
            Logical::Filter { input, predicates } => {
                let share = self.estimate(|e| e.all(predicates));
                let (each, once) = self.expr_cost(predicates);
                let predicates = cheap_first(predicates.clone());
                let filter = |input: &Plan| {
                    let op = Op::Filter { input: input.clone(), predicates: predicates.clone() };
                    let rows = (input.rows * share).max(input.rows.min(1.0));
                    let cost = input.cost + input.rows * each + once;
                    let startup = input.startup + once;
                    make(op, input.columns.clone(), rows, startup, cost, input.order.clone())
                };
                self.plans(input)?.iter().map(filter).collect()
            }
            Logical::Project { input, exprs } => {
                let columns: Vec<_> = exprs.iter().map(|(id, _)| *id).collect();
                let (each, once) = self.expr_cost(exprs.iter().map(|(_, e)| e));
                let project = |input: &Plan| {
                    let op = Op::Project { input: input.clone(), exprs: exprs.clone() };
                    let cost = input.cost + input.rows * each + once;
                    let order = input.order.through(exprs);
                    make(op, columns.clone(), input.rows, input.startup + once, cost, order)
                };
                self.plans(input)?.iter().map(project).collect()
            }
            Logical::Join { kind: JoinType::Inner, .. } => self.inner_joins(logical)?,
            Logical::Join { kind, left, right, on } => self.other_join(*kind, left, right, on)?,
            Logical::Aggregate { input, groups, aggregates, always } => {
                self.aggregates(input, groups, aggregates, always)?
            }
            Logical::Lateral { input, rows, outer } => {
                let Scalar::Subquery(subquery) = rows else { unreachable!("it always is one") };
                let subplan = subquery.index.expect("it was planned before");
                let inner = self.subplans[subplan].plan.clone();
                let made = rows.lateral_columns();
                let join = |input: &Plan| {
                    let each = if *outer { inner.rows.max(1.0) } else { inner.rows };
                    let rows = input.rows * each;
                    let cost = input.cost + input.rows * (inner.cost + ROW) + rows * ROW;
                    let columns = [&input.columns[..], made].concat();
                    let (input, made) = (input.clone(), made.to_vec());
                    let (startup, order) = (input.startup + inner.startup, input.order.clone());
                    let op = Op::Lateral { input, subplan, columns: made, outer: *outer };
                    make(op, columns, rows, startup, cost, order)
                };
                self.plans(input)?.iter().map(join).collect()
            }
            Logical::Window { input, calls } => {
                let window = |input: &Plan| {
                    let sorts = calls.len() as f64 * sort_cost(input.rows);
                    let cost = input.cost + sorts + input.rows * calls.len() as f64 * ROW;
                    let columns = [&input.columns[..], &ids(calls)].concat();
                    let op = Op::Window { input: input.clone(), calls: calls.clone() };
                    make(op, columns, input.rows, cost, cost, input.order.clone())
                };
                self.plans(input)?.iter().map(window).collect()
            }
            Logical::Sort { input, keys } => {
                let inputs = self.plans(input)?;
                inputs.iter().map(|input| sorted(input, keys, None)).collect()
            }
            Logical::Limit { input, limit, offset } => {
                let count = limit.map(|n| n.saturating_add(*offset));
                let (inputs, keys) = match &**input {
                    Logical::Sort { input, keys } => (self.plans(input)?, Some(keys)),
                    other => (self.plans(other)?, None),
                };
                let limited = |input: &Plan| {
                    let input = match keys {
                        Some(keys) => sorted(input, keys, count),
                        None => input.clone(),
                    };
                    if *offset == 0 && matches!(input.op, Op::Sort { limit: Some(_), .. }) {
                        // It stops by itself.
                        return input;
                    }
                    let after = count.map_or(input.rows, |n| input.rows.min(n as f64));
                    let rows = (after - *offset as f64).max(0.0);
                    let cost = at_fraction(&input, after / input.rows.max(1e-9));
                    let op = Op::Limit { input: input.clone(), limit: *limit, offset: *offset };
                    let columns = input.columns.clone();
                    make(op, columns, rows, input.startup, cost, input.order.clone())
                };
                inputs.iter().map(limited).collect()
            }
            Logical::Union { inputs, columns } => {
                let mut plans = Vec::new();
                for (input, ids) in inputs {
                    plans.push((cheapest(&self.plans(input)?), ids.clone()));
                }
                let rows = plans.iter().map(|(p, _)| p.rows).sum();
                let cost: f64 = plans.iter().map(|(p, _)| p.cost + p.rows * ROW).sum();
                let startup = plans.first().map_or(0.0, |(p, _)| p.startup);
                let op = Op::Union { inputs: plans };
                vec![make(op, columns.clone(), rows, startup, cost, Order::default())]
            }
            Logical::SetOp { op, all, left, right, columns } => {
                let l = cheapest(&self.plans(&left.0)?);
                let r = cheapest(&self.plans(&right.0)?);
                let built = l.cost + r.cost + r.rows * HASH_BUILD;
                let cost = built + l.rows * HASH_PROBE;
                let rows = l.rows / 2.0;
                let (left, right) = ((l, left.1.clone()), (r, right.1.clone()));
                let op = Op::SetOp { op: *op, all: *all, left, right };
                vec![make(op, columns.clone(), rows, built, cost, Order::default())]
            }
            Logical::Recursive { id, columns, base, step, all } => {
                // Nobody knows how often it will go round. Guess ten times.
                const ROUNDS: f64 = 10.0;
                let first = cheapest(&self.plans(&base.0)?);
                self.working.insert(*id, first.rows.max(1.0) * 2.0);
                let next = cheapest(&self.plans(&step.0)?);
                let rows = first.rows + ROUNDS * next.rows;
                let cost = first.cost + ROUNDS * next.cost + rows * HASH_BUILD;
                let (base, step) = ((first, base.1.clone()), (next, step.1.clone()));
                let op = Op::Recursive { id: *id, base, step, all: *all };
                vec![make(op, columns.clone(), rows, 0.0, cost, Order::default())]
            }
            Logical::Working { id, name, columns } => {
                let rows = self.working.get(id).copied().unwrap_or(10.0);
                let op = Op::Working { id: *id, name: name.clone() };
                vec![make(op, columns.clone(), rows, 0.0, rows * ROW, Order::default())]
            }
        }))
    }

    // Reading tables.

    fn scans(&mut self, relation: &Relation) -> Vec<Plan> {
        let subject = format!("Read {}", relation.alias);
        let mut plans = Vec::new();
        let mut sure = None;
        for path in self.paths(relation, &[]) {
            let is_sure = path.is_sure();
            let plan = self.scan(relation, path);
            self.consider(&subject, &plan);
            if is_sure {
                sure = Some(plan.clone());
            }
            plans.push(plan);
        }
        if let Some(plan) = sure {
            return vec![plan];
        }
        prune(plans)
    }

    /// Every way to read a relation. `extra` are conditions that hold values
    /// from the other side of a join.
    fn paths(&self, relation: &Relation, extra: &[Scalar]) -> Vec<Path> {
        let table = relation.table;
        let rowid = table.rowid_column.and_then(|c| relation.column_id(c));
        let own_key: Vec<_> = rowid.into_iter().collect();
        // A join looks something up, so it wants only trees whose keys it knows
        // something about. Most trees are ruled out here.
        let mut known = Vec::new();
        extra.iter().for_each(|condition| condition.collect_columns(&mut known));
        let helps = |key: &[ColId]| extra.is_empty() || key.iter().any(|id| known.contains(id));
        let mut paths = Vec::new();
        let conditions: Vec<Scalar> = relation.filter.iter().chain(extra).cloned().collect();
        if self.options.index_scans {
            if helps(&own_key) {
                paths.extend(self.path(relation, None, &own_key, &conditions, false));
                // The others are only of interest to those who watch.
                let watched = self.options.record && extra.is_empty();
                if !watched && paths.iter().any(Path::is_sure) {
                    return paths;
                }
            }
        } else {
            paths.extend(self.path(relation, None, &[], &conditions, false));
        }
        if own_key.iter().any(|id| self.falling.contains(id)) {
            paths.extend(self.path(relation, None, &own_key, &conditions, true));
        }
        if !self.options.index_scans {
            return paths;
        }
        for index in &table.indexes {
            if index
                .filter
                .as_ref()
                .is_some_and(|f| !covers(f, &|c| relation.column_id(c), &conditions))
            {
                continue;
            }
            // A key column that the query never mentions cannot have a
            // condition, so the usable part of the key ends there.
            let key: Vec<_> = index.columns.iter().map_while(|c| relation.column_id(*c)).collect();
            if !helps(&key) {
                continue;
            }
            paths.extend(self.path(relation, Some(index), &key, &conditions, false));
            // Someone may want a rising column to fall, or the reverse.
            let turned = |(id, falls): (_, &bool)| *falls || self.falling.contains(id);
            if key.iter().zip(&index.falls).any(turned) {
                paths.extend(self.path(relation, Some(index), &key, &conditions, true));
            }
        }
        paths
    }

    /// Reads through one tree, whose keys begin with the columns `key`. Gives
    /// none if an index would be of no use.
    fn path(
        &self,
        relation: &Relation,
        index: Option<&Arc<Index>>,
        key: &[ColId],
        conditions: &[Scalar],
        reverse: bool,
    ) -> Option<Path> {
        let own = relation.ids();
        let mut left: Vec<Scalar> = conditions.to_vec();
        // What is true of everything in a partial index needs no test.
        let mut known = Vec::new();
        if let Some(filter) = index.and_then(|index| index.filter.as_ref()) {
            let parts = parts_of(filter, &|c| relation.column_id(c));
            let sure = |condition: &Scalar| parts.iter().flatten().any(|part| part == condition);
            (known, left) = left.into_iter().partition(sure);
        }
        let mut ranges = vec![KeyRange::default()];
        let mut covered = 1.0;
        let mut matched = 0;
        let mut fixed = Vec::new();
        for &id in key {
            let equal =
                left.iter().position(|c| key_condition(c, id, &own, BinaryOp::Eq).is_some());
            if let Some(at) = equal {
                let condition = left.remove(at);
                let value = key_condition(&condition, id, &own, BinaryOp::Eq).expect("just found");
                ranges.iter_mut().for_each(|r| r.equal.push(value.clone()));
                covered *= self.key_share(id, BinaryOp::Eq, value);
                matched += 1;
                fixed.push(id);
                continue;
            }
            let list = left.iter().position(|c| match c {
                Scalar::InList { expr, list } => {
                    **expr == Scalar::Column(id)
                        && list.len() * ranges.len() <= MAX_RANGES
                        && list.iter().all(|item| is_outside(item, &own))
                }
                _ => false,
            });
            if let Some(at) = list {
                let condition = left.remove(at);
                covered *= self.estimate(|e| e.one(&condition));
                let Scalar::InList { list, .. } = condition else { unreachable!("just found") };
                let with = |range: &KeyRange, item: &Scalar| {
                    let mut range = range.clone();
                    range.equal.push(item.clone());
                    range
                };
                ranges = ranges.iter().flat_map(|r| list.iter().map(move |i| with(r, i))).collect();
                matched += 1;
                continue;
            }
            covered *= self.limits(id, &own, &mut left, &mut ranges);
            break;
        }
        let limited = ranges.iter().any(|r| *r != KeyRange::default());

        let table = relation.table;
        let covering = index.is_some_and(|index| {
            relation.columns.iter().all(|(ordinal, _)| {
                // A key does not say how many zeros a number ends with, or
                // whether an interval was a month or 30 days.
                let column = table.at(*ordinal);
                let whole = match column.ty {
                    Type::Decimal => column.size.is_some(),
                    ty => !matches!(ty, Type::Interval | Type::Array(_)),
                };
                index.columns.contains(ordinal) && whole || table.rowid_column == Some(*ordinal)
            })
        });
        // The order of an index is only worth something if someone wants it.
        let sorted: Vec<_> = {
            let mut keys = key.to_vec();
            if let (Some(rowid), Some(index)) = (table.rowid_column, index)
                && keys.len() == index.columns.len()
            {
                keys.extend(relation.column_id(rowid));
            }
            keys.dedup();
            keys
        };
        let useful = |id: &&ColId| self.interesting.contains(id) || fixed.contains(id);
        let falls = |i: usize| index.is_some_and(|x| x.falls.get(i) == Some(&true)) != reverse;
        let keys = sorted.iter().take_while(useful).enumerate().map(|(i, id)| (*id, falls(i)));
        let keys: Vec<_> = keys.collect();
        let sorts = keys.iter().any(|(id, _)| !fixed.contains(id));
        if index.is_some_and(|i| i.filter.is_none()) && !limited && !covering && !sorts {
            return None;
        }
        if reverse && !sorts {
            return None;
        }

        let is_unique = index.is_none_or(|i| i.unique && i.columns.len() == key.len());
        let single = is_unique && matched == key.len() && matched > 0 && ranges.len() == 1;
        let passed = covered * self.estimate(|e| e.all(&[&left[..], &known].concat()));
        Some(Path {
            access: Access {
                table: table.clone(),
                alias: relation.alias.into(),
                index: index.cloned(),
                ranges: limited.then_some(ranges),
                covering,
                reverse,
                once: false,
                sieves: Vec::new(),
                jumps: Vec::new(),
                columns: relation.columns.to_vec(),
                rowid: relation.rowid,
                filter: cheap_first(left),
            },
            covered,
            passed,
            single,
            order: Order { keys, fixed },
        })
    }

    /// Cuts the ranges down by comparisons on one column. Gives the share that
    /// is left.
    fn limits(
        &self,
        id: ColId,
        own: &[ColId],
        left: &mut Vec<Scalar>,
        ranges: &mut [KeyRange],
    ) -> f64 {
        let mut used = Vec::new();
        let (mut low, mut high) = (None, None);
        left.retain(|condition| {
            let Scalar::Binary { op, .. } = condition else { return true };
            let Some(value) = key_condition(condition, id, own, *op) else { return true };
            let value = value.clone();
            // `op` may be written from the other side: 5 < x.
            let op = if is_key(condition, id) { *op } else { op.flipped() };
            let slot = match op {
                BinaryOp::Greater | BinaryOp::GreaterEq => &mut low,
                BinaryOp::Less | BinaryOp::LessEq => &mut high,
                _ => return true,
            };
            if slot.is_some() {
                return true;
            }
            *slot = Some((value, matches!(op, BinaryOp::GreaterEq | BinaryOp::LessEq)));
            used.push(condition.clone());
            false
        });
        if low.is_none() && high.is_none() {
            // LIKE 'abc%' is the range from 'abc' to 'abd', and so is ~ '^abc'.
            let prefix = left.iter().enumerate().find_map(|(i, condition)| match condition {
                Scalar::Like { expr, pattern, ignore_case: false } => match (&**expr, &**pattern) {
                    (Scalar::Column(c), Scalar::Const(Value::Text(p))) if *c == id => {
                        let (prefix, whole) = like_prefix(p);
                        (!prefix.is_empty()).then_some((i, prefix, whole))
                    }
                    _ => None,
                },
                Scalar::Call(Function::RegexpLike, args) => match &args[..] {
                    [Scalar::Column(c), Scalar::Const(Value::Text(p))] if *c == id => {
                        let prefix = regex::prefix(p);
                        (!prefix.is_empty()).then_some((i, prefix, false))
                    }
                    _ => None,
                },
                _ => None,
            });
            if let Some((at, prefix, whole)) = prefix
                && let Some(end) = text_after(&prefix)
            {
                low = Some((Scalar::Const(Value::text(prefix)), true));
                high = Some((Scalar::Const(Value::text(end)), false));
                used.push(left[at].clone());
                if whole {
                    left.remove(at);
                }
            }
        }
        for range in ranges {
            range.low.clone_from(&low);
            range.high.clone_from(&high);
        }
        self.estimate(|e| e.all(&used))
    }

    /// The share of rows where a key column equals a value that is not known
    /// yet, such as one from the other side of a join.
    fn key_share(&self, id: ColId, op: BinaryOp, value: &Scalar) -> f64 {
        self.estimate(|e| match value {
            Scalar::Const(_) => e.one(&Scalar::binary(op, Scalar::Column(id), value.clone())),
            _ => 1.0 / e.distinct(id),
        })
    }

    /// What it costs to go down a path once, if it is done `times` times.
    fn path_cost(&self, path: &Path, times: f64) -> f64 {
        let access = &path.access;
        let table = self.shapes.get(&access.table.root).copied().unwrap_or_default();
        let tree = match &access.index {
            Some(index) => self.shapes.get(&index.root).copied().unwrap_or_default(),
            None => table,
        };
        let partial = access.index.as_ref().is_some_and(|i| i.filter.is_some());
        let entries = if partial { tree.entries } else { table.entries };
        let rows = if path.single { 1.0 } else { (entries * path.covered).max(0.0) };
        let ranges = access.ranges.as_ref().map_or(1, Vec::len) as f64;
        // Going down the tree compares keys at each level.
        let descend = |height: u32| f64::from(height) * 8.0 * OPERATOR;
        let mut cost = ranges * descend(tree.height);
        let leaves = (tree.leaves * path.covered).max(1.0);
        if access.ranges.is_some() {
            cost += touched(tree.leaves, leaves * times) * RANDOM_PAGE / times;
        } else {
            // The first page is as far away as any other.
            cost += RANDOM_PAGE + (leaves - 1.0) * SEQ_PAGE;
        }
        if access.index.is_some() && !access.covering {
            // Rows that lie next to each other are found without going down the
            // tree each time.
            let close = access.index.as_ref().map_or(0.0, |i| closeness(&access.table, i, table));
            let blocks = 1.0 + rows * table.leaves / table.entries.max(1.0);
            let near = if times > 1.0 {
                touched(table.leaves, blocks * times) * RANDOM_PAGE / times
            } else {
                RANDOM_PAGE + blocks * SEQ_PAGE
            };
            let far = touched(table.leaves, rows * times) * RANDOM_PAGE / times;
            let descents = close * blocks.min(rows) + (1.0 - close) * rows;
            cost += descents * descend(table.height);
            cost += close * near.min(far) + (1.0 - close) * far;
        }
        let (each, once) = self.expr_cost(&access.filter);
        cost + rows * (ROW + each) + once / times
    }

    fn scan(&self, relation: &Relation, path: Path) -> Plan {
        let cost = self.path_cost(&path, 1.0);
        let mut rows = self.table_rows(relation.table) * path.passed;
        if path.single {
            rows = rows.min(1.0);
        }
        // Expecting nothing at all would make everything after it look free.
        rows = rows.max(self.table_rows(relation.table).min(1.0));
        let startup = RANDOM_PAGE.min(cost);
        make(Op::Scan(path.access), relation.ids(), rows, startup, cost, path.order)
    }

    // Joins.

    fn inner_joins(&mut self, logical: &Logical) -> Result<Vec<Plan>> {
        let (mut leaves, mut conditions) = (Vec::new(), Vec::new());
        flatten(logical, &mut leaves, &mut conditions);
        let count = leaves.len();
        if count > 64 {
            return Err(err!(Unsupported, "a query can join at most 64 tables"));
        }
        let ids: Vec<Vec<ColId>> = leaves.iter().map(|leaf| leaf.columns()).collect();
        let tables_of = |expr: &Scalar| -> u64 {
            let used = expr.columns();
            let uses = |i: &usize| ids[*i].iter().any(|id| used.contains(id));
            (0..count).filter(uses).map(|i| 1 << i).sum()
        };

        // Columns that are equal to each other form a class. Any one condition
        // between two members implies the others.
        let mut equal = Vec::new();
        for condition in &conditions {
            if let Scalar::Binary { op: BinaryOp::Eq, left, right } = condition
                && let (Scalar::Column(a), Scalar::Column(b)) = (&**left, &**right)
                && tables_of(condition).count_ones() == 2
            {
                equal.push((*a, *b));
            }
        }
        let mut classes: Vec<Vec<ColId>> = Vec::new();
        for (a, _) in &equal {
            if !classes.iter().any(|class| class.contains(a)) {
                let mut class = equal_to(*a, &equal);
                class.push(*a);
                classes.push(class);
            }
        }
        let is_equality = |condition: &Scalar| match condition {
            Scalar::Binary { op: BinaryOp::Eq, left, right } => match (&**left, &**right) {
                (Scalar::Column(a), Scalar::Column(b)) => {
                    classes.iter().any(|class| class.contains(a) && class.contains(b))
                }
                _ => false,
            },
            _ => false,
        };

        let mut graph = JoinGraph { sets: Vec::new(), classes: Vec::new(), others: Vec::new() };
        let mut constant = Vec::new();
        for condition in conditions {
            let tables = tables_of(&condition);
            if tables == 0 {
                constant.push(condition);
            } else if tables.count_ones() == 1 || !is_equality(&condition) {
                let mut share = self.estimate(|e| e.one(&condition));
                // The tables have checked their part of it already.
                for i in (0..count).filter(|i| tables >> i & 1 == 1 && tables != 1 << i) {
                    let others: Vec<ColId> =
                        (0..count).filter(|j| *j != i).flat_map(|j| ids[j].clone()).collect();
                    if let Some(part) = implied(&condition, &ids[i], &others) {
                        share /= self.estimate(|e| e.one(&part)).max(1e-9);
                    }
                }
                let share = share.min(1.0);
                graph.others.push((tables, condition, share));
            }
        }
        let mut names = Vec::new();
        for (i, leaf) in leaves.iter().enumerate() {
            let plans = self.plans(leaf)?;
            names.push(match Relation::of(leaf) {
                Some(relation) => relation.alias.to_string(),
                None => leaf.describe(&self.columns).0.to_lowercase(),
            });
            let rows = plans.iter().map(|p| p.rows).fold(f64::MAX, f64::min);
            graph.sets.push(JoinSet { tables: 1 << i, rows, plans, leaf: Some(leaf) });
        }
        let mut extra = Vec::new();
        for class in classes {
            let member = |&id: &ColId| {
                let table = ids.iter().position(|own| own.contains(&id))?;
                let rows = graph.sets[table].rows;
                let distinct = self.estimate(|e| e.distinct(id)).min(rows).max(1.0);
                let fixed = graph.sets[table].plans.iter().any(|p| p.order.fixed.contains(&id));
                Some(Member { table, id, distinct, fixed })
            };
            let mut members: Vec<Member> = Vec::new();
            for found in class.iter().filter_map(member) {
                // Joins compare one column per table. If a table has two that
                // must be equal, it has to check that by itself.
                match members.iter().find(|m| m.table == found.table) {
                    Some(first) => {
                        let (a, b) = (Scalar::Column(first.id), Scalar::Column(found.id));
                        let condition = Scalar::binary(BinaryOp::Eq, a, b);
                        let share = 1.0 / first.distinct.max(found.distinct);
                        extra.push((1 << found.table, condition, share));
                    }
                    None => members.push(found),
                }
            }
            graph.classes.push(members);
        }
        graph.others.extend(extra);

        let all = u64::MAX >> (64 - count);
        let result = if !self.options.reorder_joins {
            let mut set = graph.sets[0].clone();
            for i in 1..count {
                let next = graph.sets[i].clone();
                let mut found = self.found();
                let tables = set.tables | next.tables;
                let rows = graph.rows(tables);
                self.join_sets(&graph, &set, &next, rows, &names, &mut found);
                set = graph.joined(tables, rows, found);
            }
            set
        } else if count <= MAX_ORDERED {
            self.join_by_search(&graph, count, &names).remove(&all).expect("the whole set is built")
        } else {
            self.join_greedily(&graph, &names)
        };
        let mut plans = result.plans;
        if !constant.is_empty() {
            plans = plans.iter().map(|p| self.filtered(p, &constant)).collect();
        }
        Ok(prune(plans))
    }

    /// Finds the best plan for every set of tables, small sets first.
    fn join_by_search<'g>(
        &mut self,
        graph: &JoinGraph<'g>,
        count: usize,
        names: &[String],
    ) -> FastMap<u64, JoinSet<'g>> {
        let all = u64::MAX >> (64 - count);
        let mut best: FastMap<u64, JoinSet> =
            graph.sets.iter().map(|set| (set.tables, set.clone())).collect();
        let mut sets: Vec<u64> = (1..=all).filter(|s| s.count_ones() > 1).collect();
        sets.sort_by_key(|s| s.count_ones());
        let groups = graph.groups();
        for tables in sets {
            let mut found = self.found();
            let rows = graph.rows(tables);
            // Nothing links whole groups, so only a cross join brings them
            // together.
            let whole = groups.iter().all(|g| g & tables == 0 || g & !tables == 0);
            // A cross join is a last resort, unless nothing links the parts.
            for need_link in [true, false] {
                let mut left = (tables - 1) & tables;
                while left > 0 {
                    let right = tables & !left;
                    let small = right.count_ones() == 1 || left.count_ones() == 1;
                    if (count <= MAX_BUSHY || small || whole)
                        && (!need_link || graph.is_linked(left, right))
                        && let (Some(l), Some(r)) = (best.get(&left), best.get(&right))
                    {
                        self.join_sets(graph, l, r, rows, names, &mut found);
                    }
                    left = (left - 1) & tables;
                }
                if !found.plans.is_empty() || !whole && !graph.is_isolated(tables) {
                    break;
                }
            }
            if !found.plans.is_empty() {
                best.insert(tables, graph.joined(tables, rows, found));
            }
        }
        best
    }

    /// Joins the pair with the smallest result, again and again.
    fn join_greedily<'g>(&mut self, graph: &JoinGraph<'g>, names: &[String]) -> JoinSet<'g> {
        let mut sets = graph.sets.clone();
        while sets.len() > 1 {
            let mut best = (false, f64::MAX, 0, 1);
            for a in 0..sets.len() {
                for b in a + 1..sets.len() {
                    let linked = graph.is_linked(sets[a].tables, sets[b].tables);
                    let rows = graph.rows(sets[a].tables | sets[b].tables);
                    if (linked && !best.0) || (linked == best.0 && rows < best.1) {
                        best = (linked, rows, a, b);
                    }
                }
            }
            let right = sets.remove(best.3);
            let left = sets.remove(best.2);
            let mut found = self.found();
            let rows = best.1;
            self.join_sets(graph, &left, &right, rows, names, &mut found);
            self.join_sets(graph, &right, &left, rows, names, &mut found);
            sets.push(graph.joined(left.tables | right.tables, rows, found));
        }
        sets.remove(0)
    }

    fn found(&self) -> Found {
        Found { plans: Vec::new(), keep_all: self.options.record }
    }

    fn join_sets(
        &mut self,
        graph: &JoinGraph,
        left: &JoinSet,
        right: &JoinSet,
        rows: f64,
        names: &[String],
        found: &mut Found,
    ) {
        let tables = left.tables | right.tables;
        let on = graph.between(left.tables, right.tables);
        let before = found.plans.len();
        self.joins(JoinType::Inner, left, right, &on, rows, found);
        if !self.options.record {
            return;
        }
        let named: Vec<_> =
            (0..names.len()).filter(|i| tables >> i & 1 == 1).map(|i| names[i].as_str()).collect();
        let subject = format!("Join {}", named.join(", "));
        for plan in &found.plans[before..] {
            self.consider(&subject, plan);
        }
    }

    fn other_join(
        &mut self,
        kind: JoinType,
        left: &Logical,
        right: &Logical,
        on: &[Scalar],
    ) -> Result<Vec<Plan>> {
        let set = |plans: Vec<Plan>, leaf| {
            let rows = plans.iter().map(|p| p.rows).fold(f64::MAX, f64::min);
            JoinSet { tables: 0, rows, plans, leaf: Some(leaf) }
        };
        let l = set(self.plans(left)?, left);
        let r = set(self.plans(right)?, right);
        let (left_ids, right_ids) = (left.columns(), right.columns());

        // How many rows match, and how many of the left side do.
        let mut pairs = l.rows * r.rows;
        let mut matching = 1.0;
        for condition in on {
            let sides = self.equality(condition, &left_ids, &right_ids);
            let distinct = |expr: &Scalar, rows: f64| match expr {
                Scalar::Column(id) => self.estimate(|e| e.distinct(*id)).min(rows).max(1.0),
                _ => rows.max(1.0),
            };
            match sides {
                Some((a, b)) => {
                    let (a, b) = (distinct(&a, l.rows), distinct(&b, r.rows));
                    pairs /= a.max(b);
                    matching *= (b / a).min(1.0);
                }
                None => {
                    let share = self.estimate(|e| e.one(condition));
                    pairs *= share;
                    matching *= (share * r.rows).min(1.0);
                }
            }
        }
        let rows = match kind {
            JoinType::Inner => pairs,
            JoinType::Left => pairs.max(l.rows),
            JoinType::Full => pairs.max(l.rows).max(r.rows),
            JoinType::Semi => l.rows * matching,
            JoinType::Anti => (l.rows * (1.0 - matching)).max(l.rows * 0.05),
        };
        let mut found = self.found();
        self.joins(kind, &l, &r, on, rows.max(1.0), &mut found);
        if kind == JoinType::Semi && Relation::of(left).is_some() && !on.is_empty() {
            self.semi_through_index(&l, &r, on, rows.max(1.0), &mut found);
        }
        let subject = format!("{} join", kind.name());
        for plan in &found.plans {
            self.consider(&subject, plan);
        }
        Ok(prune(found.plans))
    }

    /// If the right side is small, look its distinct values up in the left
    /// table instead of testing every row there.
    fn semi_through_index(
        &mut self,
        left: &JoinSet,
        right: &JoinSet,
        on: &[Scalar],
        rows: f64,
        found: &mut Found,
    ) {
        let own = left.plans[0].columns.clone();
        let other = right.plans[0].columns.clone();
        let mut groups: Vec<(ColId, Scalar)> = Vec::new();
        for condition in on {
            match self.equality(condition, &own, &other) {
                Some((_, Scalar::Column(id))) => {
                    if !groups.iter().any(|(g, _)| *g == id) {
                        groups.push((id, Scalar::Column(id)));
                    }
                }
                _ => return,
            }
        }
        let inputs: Vec<_> = right.plans.iter().map(|plan| self.without_repeats(plan)).collect();
        let distinct = self.hash_aggregate(&cheapest(&inputs), &groups, &[], &[]);
        let distinct =
            JoinSet { tables: 0, rows: distinct.rows, plans: vec![distinct], leaf: None };
        self.index_joins(JoinType::Inner, &distinct, left, on, rows, found);
    }

    fn equality(
        &self,
        condition: &Scalar,
        left: &[ColId],
        right: &[ColId],
    ) -> Option<(Scalar, Scalar)> {
        let Scalar::Binary { op: BinaryOp::Eq, left: a, right: b } = condition else {
            return None;
        };
        let side = |expr: &Scalar, own: &[ColId], other: &[ColId]| {
            let used = expr.columns();
            used.iter().any(|id| own.contains(id)) && !used.iter().any(|id| other.contains(id))
        };
        if side(a, left, right) && side(b, right, left) {
            Some(((**a).clone(), (**b).clone()))
        } else if side(b, left, right) && side(a, right, left) {
            Some(((**b).clone(), (**a).clone()))
        } else {
            None
        }
    }

    /// Every way to join two sets of rows, with the left one leading.
    fn joins<'l>(
        &mut self,
        kind: JoinType,
        left: &'l JoinSet,
        right: &JoinSet,
        on: &[Scalar],
        rows: f64,
        found: &mut Found,
    ) {
        let (left_ids, right_ids) = (&left.plans[0].columns, &right.plans[0].columns);
        let (mut keys, mut rest) = (Vec::new(), Vec::new());
        for condition in on {
            match self.equality(condition, left_ids, right_ids) {
                Some(sides) => keys.push(sides),
                None => rest.push(condition.clone()),
            }
        }
        let best_right = cheapest(&right.plans);
        let layout = |l: &Plan, r: &Plan| {
            let right = if kind.keeps_right() { &r.columns[..] } else { &[] };
            [&l.columns[..], right].concat()
        };
        // Rows of the left side stay in their order, unless unmatched rows of
        // the right side come after them.
        let unsorted = Order::default();
        let order = |l: &'l Plan| if kind == JoinType::Full { &unsorted } else { &l.order };
        // Few plans beat these where they are possible, so they come first.
        if kind != JoinType::Full {
            self.index_joins(kind, left, right, on, rows, found);
        }
        let (rest_each, rest_once) = self.expr_cost(&rest);
        let (all_each, all_once) = self.expr_cost(on);
        for l in &left.plans {
            let r = &best_right;
            if !keys.is_empty() && self.options.hash_joins {
                let built = r.cost + r.rows * (HASH_BUILD + OPERATOR * keys.len() as f64);
                let probe = l.rows * (HASH_PROBE + OPERATOR * keys.len() as f64);
                let cost = built + l.cost + probe + rows * (ROW + rest_each) + rest_once;
                found.offer(rows, (built + l.startup, cost), order(l), || {
                    let (keys, on) = (keys.clone(), rest.clone());
                    let op = Op::HashJoin { kind, left: l.clone(), right: r.clone(), keys, on };
                    (op, layout(l, r))
                });
            }
            if keys.is_empty() || !self.options.hash_joins {
                let pairs = l.rows * r.rows;
                let cost = l.cost + r.cost + pairs * all_each + rows * ROW + all_once;
                found.offer(rows, (l.startup + r.cost, cost), order(l), || {
                    let (left, right) = (l.clone(), r.clone());
                    (Op::NestedLoop { kind, left, right, on: on.to_vec() }, layout(l, r))
                });
            }
        }
        if kind == JoinType::Inner && !keys.is_empty() && self.options.merge_joins {
            self.merge_joins(left, right, &keys, &rest, rows, found);
        }
    }

    /// Only for inputs that are sorted already. If they are not, sorting them
    /// costs more than building a hash table.
    fn merge_joins(
        &self,
        left: &JoinSet,
        right: &JoinSet,
        keys: &[(Scalar, Scalar)],
        rest: &[Scalar],
        rows: f64,
        found: &mut Found,
    ) {
        let wanted =
            |expr: &Scalar| [SortKey { expr: expr.clone(), descending: false, nulls_first: true }];
        for (at, key) in keys.iter().enumerate() {
            for l in left.plans.iter().filter(|l| l.order.satisfies(&wanted(&key.0))) {
                for r in right.plans.iter().filter(|r| r.order.satisfies(&wanted(&key.1))) {
                    let mut on = rest.to_vec();
                    let others = keys.iter().enumerate().filter(|(i, _)| *i != at);
                    on.extend(
                        others
                            .map(|(_, (a, b))| Scalar::binary(BinaryOp::Eq, a.clone(), b.clone())),
                    );
                    let (each, once) = self.expr_cost(&on);
                    let walk = (l.rows + r.rows) * 2.0 * OPERATOR;
                    let cost = l.cost + r.cost + walk + rows * (ROW + each) + once;
                    found.offer(rows, (l.startup + r.startup, cost), &l.order, || {
                        let (left, right) = (l.clone(), r.clone());
                        let op = Op::MergeJoin { left, right, keys: vec![key.clone()], on };
                        (op, [&l.columns[..], &r.columns].concat())
                    });
                }
            }
        }
    }

    fn index_joins(
        &self,
        kind: JoinType,
        left: &JoinSet,
        right: &JoinSet,
        on: &[Scalar],
        rows: f64,
        found: &mut Found,
    ) {
        let Some(relation) = right.leaf.and_then(Relation::of) else { return };
        if !self.options.index_joins || !self.options.index_scans {
            return;
        }
        for path in self.paths(&relation, on) {
            let uses_left =
                path.access.ranges.iter().flatten().any(|range| {
                    let limits = range.low.iter().chain(&range.high).map(|(e, _)| e);
                    range.equal.iter().chain(limits).any(|expr| {
                        expr.columns().iter().any(|id| left.plans[0].columns.contains(id))
                    })
                });
            if !uses_left || path.access.reverse {
                continue;
            }
            for l in &left.plans {
                let times = l.rows.max(1.0);
                let cost = l.cost + times * self.path_cost(&path, times) + rows * ROW;
                let startup = (l.startup + RANDOM_PAGE).min(cost);
                found.offer(rows, (startup, cost), &l.order, || {
                    let mut columns = l.columns.clone();
                    if kind.keeps_right() {
                        columns.extend(relation.ids());
                    }
                    (Op::IndexJoin { kind, left: l.clone(), right: path.access.clone() }, columns)
                });
            }
        }
    }

    fn filtered(&self, input: &Plan, predicates: &[Scalar]) -> Plan {
        let (each, once) = self.expr_cost(predicates);
        let op = Op::Filter { input: input.clone(), predicates: predicates.to_vec() };
        let cost = input.cost + input.rows * each + once;
        let columns = input.columns.clone();
        make(op, columns, input.rows, input.startup + once, cost, input.order.clone())
    }

    /// Lets the hash joins of a finished plan drop rows early, where that looks
    /// worth it.
    fn add_sieves(&self, plan: &Plan) -> Plan {
        let mut plan = (**plan).clone();
        if let Op::HashJoin { kind: JoinType::Inner | JoinType::Semi, left, right, keys, .. } =
            &mut plan.op
        {
            for (key, _) in keys {
                let Scalar::Column(id) = *key else { continue };
                let whole = matches!(self.columns.get(id).ty, Some(Type::Integer | Type::Date));
                let share = right.rows / self.estimate(|e| e.distinct(id));
                if whole && (share < 0.7 || self.options.always_jump) && left.can_sieve(id) {
                    *left = left.sieved(id, share, &|access| self.jump(access, id));
                }
            }
        }
        plan.inputs_mut().into_iter().for_each(|input| *input = self.add_sieves(input));
        Arc::new(plan)
    }

    /// The best way to look up single values of a column, if there is one.
    fn jump(&self, access: &Access, column: ColId) -> Option<Jump> {
        const MOST: usize = 1 << 17;
        let whole = access.index.is_none() && access.ranges.is_none();
        let ordinal = access.columns.iter().find(|(_, id)| *id == column)?.0;
        if !whole || !self.options.index_scans {
            return None;
        }
        let path = |index: Option<&Arc<Index>>, ranges| Path {
            access: Access { index: index.cloned(), ranges, filter: Vec::new(), ..access.clone() },
            covered: 1.0,
            passed: 1.0,
            single: false,
            order: Order::default(),
        };
        let all = self.path_cost(&path(None, None), 1.0);
        let share = 1.0 / self.estimate(|e| e.distinct(column));
        let lookup =
            |index| Path { covered: share, ..path(index, Some(vec![KeyRange::default()])) };
        let indexes = access.table.indexes.iter();
        let mut ways: Vec<_> = indexes
            .filter(|i| i.columns[0] == ordinal && i.filter.is_none())
            .map(|index| (Some(index), lookup(Some(index))))
            .collect();
        if access.table.rowid_column == Some(ordinal) {
            ways.push((None, lookup(None)));
        }
        let ways = ways.into_iter().map(|(index, path)| {
            // The cost grows with the number of keys.
            let pays = |keys: usize| {
                let cost = self.path_cost(&path, keys as f64) * keys as f64;
                cost < all * 0.7 || self.options.always_jump
            };
            let most = (0..).map(|n| 1 << n).take_while(|n| *n <= MOST && pays(*n)).last();
            Jump { column, index: index.cloned(), most: most.unwrap_or(0) }
        });
        ways.max_by_key(|jump| jump.most).filter(|jump| jump.most > 0)
    }

    // Groups.

    fn aggregates(
        &mut self,
        input: &Logical,
        groups: &[(ColId, Scalar)],
        aggregates: &[(ColId, Aggregate)],
        always: &[Vec<Value>],
    ) -> Result<Vec<Plan>> {
        let mut inputs = self.plans(input)?;
        if ignores_repeats(groups, aggregates) {
            inputs = inputs.iter().map(|plan| self.without_repeats(plan)).collect();
        }
        let mut plans = Vec::new();
        if let ([], [(_, only)]) = (groups, aggregates) {
            plans.extend(self.first_of_index(&inputs, only, aggregates));
        }
        let keys: Vec<ColId> = groups
            .iter()
            .filter_map(|(_, e)| if let Scalar::Column(id) = e { Some(*id) } else { None })
            .collect();
        for input in &inputs {
            // Without groups all rows are one group, which needs no hash table.
            let sorted = keys.len() == groups.len() && input.order.groups(&keys);
            if groups.is_empty() || (sorted && always.is_empty()) {
                let rows = self.group_count(input, groups);
                let work = groups.len() + aggregates.len();
                let cost = input.cost + input.rows * work as f64 * OPERATOR + rows * ROW;
                let op = Op::SortedAggregate {
                    input: input.clone(),
                    groups: groups.to_vec(),
                    aggregates: aggregates.to_vec(),
                };
                let startup = if groups.is_empty() { cost } else { input.startup };
                let columns = [ids(groups), ids(aggregates)].concat();
                let order = input.order.keep(&keys);
                plans.push(make(op, columns, rows, startup, cost, order));
            }
        }
        if !groups.is_empty() {
            plans.push(self.hash_aggregate(&cheapest(&inputs), groups, aggregates, always));
            for plan in &plans {
                self.consider("Group rows", plan);
            }
        }
        Ok(prune(plans))
    }

    /// An index holds equal values next to each other, so a scan of nothing but
    /// the index can pass over the repeats, or jump to the next value.
    fn without_repeats(&mut self, plan: &Plan) -> Plan {
        let Op::Scan(access) = &plan.op else { return plan.clone() };
        let Some(index) = &access.index else { return plan.clone() };
        let place = |(ordinal, _): &(usize, ColId)| index.columns.iter().position(|c| c == ordinal);
        // The row id makes every row different.
        let places: Option<Vec<usize>> = access.columns.iter().map(place).collect();
        let (Some(places), None, true) = (places, access.rowid, access.covering) else {
            return plan.clone();
        };
        if access.filter.iter().any(Scalar::is_volatile) {
            return plan.clone();
        }
        let leading = places.iter().map(|at| at + 1).max().unwrap_or(0);
        let free = access.columns.iter().filter(|(_, id)| !plan.order.fixed.contains(id));
        // A key column that nobody asked for still tells rows apart.
        let unknown = (leading - places.len()) as i32;
        let values = free.map(|(_, id)| self.estimate(|e| e.distinct(*id))).product::<f64>();
        let rows = (values * 10f64.powi(unknown)).min(plan.rows).max(plan.rows.min(1.0));

        let tree = self.shapes.get(&index.root).copied().unwrap_or_default();
        let jump = f64::from(tree.height) * 8.0 * OPERATOR + 16.0 * OPERATOR;
        let jumping = rows * (jump + ROW) + touched(tree.leaves, rows) * RANDOM_PAGE;
        let walking = plan.cost - (plan.rows - rows) * ROW * 0.7;
        let cost = walking.min(jumping).max(plan.startup);
        let op = Op::Scan(Access { once: true, ..access.clone() });
        let once = make(op, plan.columns.clone(), rows, plan.startup, cost, plan.order.clone());
        self.consider(&format!("Read {}", access.alias), &once);
        once
    }

    fn hash_aggregate(
        &self,
        input: &Plan,
        groups: &[(ColId, Scalar)],
        aggregates: &[(ColId, Aggregate)],
        always: &[Vec<Value>],
    ) -> Plan {
        let rows = self.group_count(input, groups);
        let work = (groups.len() + aggregates.len()) as f64;
        let built = input.cost + input.rows * (HASH_PROBE + work * OPERATOR) + rows * HASH_BUILD;
        let op = Op::HashAggregate {
            input: input.clone(),
            groups: groups.to_vec(),
            aggregates: aggregates.to_vec(),
            always: always.to_vec(),
        };
        let columns = [ids(groups), ids(aggregates)].concat();
        make(op, columns, rows, built, built + rows * ROW, Order::default())
    }

    fn group_count(&self, input: &Plan, groups: &[(ColId, Scalar)]) -> f64 {
        self.estimate(|e| e.groups(groups)).min(input.rows).max(1.0)
    }

    /// The smallest value is the first one in an index, so `min(x)` needs to
    /// read a single row.
    fn first_of_index(
        &self,
        inputs: &[Plan],
        only: &Aggregate,
        aggregates: &[(ColId, Aggregate)],
    ) -> Option<Plan> {
        let (Some(arg @ Scalar::Column(_)), None) = (&only.arg, &only.filter) else { return None };
        let descending = match only.function {
            AggregateFunction::Min => false,
            AggregateFunction::Max => true,
            _ => return None,
        };
        let wanted = [SortKey { expr: arg.clone(), descending, nulls_first: !descending }];
        let sorted = inputs.iter().filter(|p| p.order.satisfies(&wanted));
        let input = sorted.min_by(|a, b| a.cost.total_cmp(&b.cost))?;
        let present = self.filtered(input, &[Scalar::IsNull(Box::new(arg.clone())).negated()]);
        let cost = at_fraction(&present, 1.0 / present.rows.max(1.0));
        let columns = present.columns.clone();
        let op = Op::Limit { input: present, limit: Some(1), offset: 0 };
        let first = make(op, columns, 1.0, cost, cost, Order::default());
        let op = Op::SortedAggregate {
            input: first,
            groups: Vec::new(),
            aggregates: aggregates.to_vec(),
        };
        let cost = cost + ROW;
        Some(make(op, ids(aggregates), 1.0, cost, cost, Order::default()))
    }
}

/// Tables to be joined, and what links them.
struct JoinGraph<'g> {
    sets: Vec<JoinSet<'g>>,
    classes: Vec<Vec<Member>>,
    /// Conditions other than plain equality, with the tables they use and the
    /// share of pairs that pass.
    others: Vec<(u64, Scalar, f64)>,
}

/// A column that must equal all others of its class.
#[derive(Clone)]
struct Member {
    table: usize,
    id: ColId,
    distinct: f64,
    /// A filter allows a single value.
    fixed: bool,
}

#[derive(Clone)]
struct JoinSet<'g> {
    /// One bit for each table.
    tables: u64,
    rows: f64,
    plans: Vec<Plan>,
    /// The table itself, if there is only one.
    leaf: Option<&'g Logical>,
}

impl<'g> JoinGraph<'g> {
    fn joined(&self, tables: u64, rows: f64, found: Found) -> JoinSet<'g> {
        JoinSet { tables, rows, plans: prune(found.plans), leaf: None }
    }

    /// Rows after joining a set. It depends only on the set, never on the order
    /// of the joins, or the search would compare apples with pears.
    fn rows(&self, tables: u64) -> f64 {
        let mut rows: f64 =
            self.sets.iter().filter(|set| set.tables & tables != 0).map(|set| set.rows).product();
        for class in &self.classes {
            let mut distinct: Vec<f64> = class
                .iter()
                .filter(|m| tables >> m.table & 1 == 1 && !m.fixed)
                .map(|m| m.distinct)
                .collect();
            distinct.sort_by(f64::total_cmp);
            // Of the values on two sides, the smaller number finds a partner.
            rows /= distinct.iter().skip(1).product::<f64>();
        }
        for (uses, _, share) in &self.others {
            if uses & !tables == 0 {
                rows *= share;
            }
        }
        rows.max(1.0)
    }

    fn is_linked(&self, left: u64, right: u64) -> bool {
        let both = left | right;
        self.classes.iter().any(|class| {
            let within = |set: u64| class.iter().any(|m| set >> m.table & 1 == 1);
            within(left) && within(right)
        }) || self
            .others
            .iter()
            .any(|(uses, ..)| uses & left != 0 && uses & right != 0 && uses & !both == 0)
    }

    /// The tables in groups, such that no condition links one group to another.
    fn groups(&self) -> Vec<u64> {
        let links = self
            .classes
            .iter()
            .map(|class| class.iter().map(|m| 1 << m.table).fold(0, |a, b| a | b))
            .chain(self.others.iter().map(|(uses, ..)| *uses));
        let mut groups: Vec<u64> = self.sets.iter().map(|set| set.tables).collect();
        for link in links {
            let (touched, mut rest): (Vec<_>, Vec<_>) =
                groups.into_iter().partition(|group| group & link != 0);
            rest.extend((!touched.is_empty()).then(|| touched.iter().fold(0, |a, b| a | b)));
            groups = rest;
        }
        groups
    }

    /// Whether nothing links the set to any other table, so that a cross join
    /// cannot be avoided.
    fn is_isolated(&self, tables: u64) -> bool {
        let all = self.sets.iter().map(|set| set.tables).sum::<u64>();
        (0..self.sets.len()).filter(|i| tables >> i & 1 == 1).any(|i| {
            let own = 1 << i;
            !self.is_linked(own, all & !own)
        }) || self.others.iter().any(|(uses, ..)| uses.count_ones() > 2 && uses & tables != 0)
    }

    /// The conditions that can be checked once both sides are together.
    fn between(&self, left: u64, right: u64) -> Vec<Scalar> {
        let mut on = Vec::new();
        for class in &self.classes {
            let member = |set: u64| class.iter().find(|m| set >> m.table & 1 == 1);
            if let (Some(l), Some(r)) = (member(left), member(right)) {
                let (l, r) = (Scalar::Column(l.id), Scalar::Column(r.id));
                on.push(Scalar::binary(BinaryOp::Eq, l, r));
            }
        }
        for (uses, condition, _) in &self.others {
            let new = uses & !left != 0 && uses & !right != 0;
            // A condition on one table that could not be pushed down runs with
            // the first join of that table.
            let alone = uses.count_ones() == 1 && (left == *uses || right == *uses);
            if uses & !(left | right) == 0 && (new || alone) {
                on.push(condition.clone());
            }
        }
        on
    }
}

fn flatten<'l>(plan: &'l Logical, leaves: &mut Vec<&'l Logical>, conditions: &mut Vec<Scalar>) {
    match plan {
        Logical::Join { kind: JoinType::Inner, left, right, on } => {
            flatten(left, leaves, conditions);
            flatten(right, leaves, conditions);
            conditions.extend(on.iter().cloned());
        }
        other => leaves.push(other),
    }
}

fn make(op: Op, columns: Vec<ColId>, rows: f64, startup: f64, cost: f64, order: Order) -> Plan {
    Arc::new(Physical { op, columns, rows, startup, cost, order })
}

/// Whether an aggregation gives the same for rows that come more than once.
fn ignores_repeats(groups: &[(ColId, Scalar)], aggregates: &[(ColId, Aggregate)]) -> bool {
    use AggregateFunction::{BoolAnd, BoolOr, Max, Min};
    groups.iter().all(|(_, expr)| !expr.is_volatile())
        && aggregates.iter().all(|(_, a)| {
            let (Some(arg), filter) = (&a.arg, &a.filter) else { return false };
            (a.distinct || matches!(a.function, Min | Max | BoolAnd | BoolOr))
                && !arg.is_volatile()
                && !filter.as_ref().is_some_and(Scalar::is_volatile)
        })
}

/// A condition as one part of an `AND`.
fn show_part(condition: &Scalar, columns: &Columns) -> String {
    let text = condition.show(columns);
    if matches!(condition, Scalar::Binary { op: BinaryOp::Or, .. }) {
        format!("({text})")
    } else {
        text
    }
}

fn ids<T>(list: &[(ColId, T)]) -> Vec<ColId> {
    list.iter().map(|(id, _)| *id).collect()
}

/// The cost of reading only the first part of a result.
fn at_fraction(plan: &Physical, fraction: f64) -> f64 {
    plan.startup + (plan.cost - plan.startup) * fraction.clamp(0.0, 1.0)
}

fn cheapest(plans: &[Plan]) -> Plan {
    let best = plans.iter().min_by(|a, b| a.cost.total_cmp(&b.cost));
    best.expect("there is always a plan").clone()
}

/// Drops every plan that another one beats in all respects.
fn prune(mut plans: Vec<Plan>) -> Vec<Plan> {
    plans.sort_by(|a, b| a.cost.total_cmp(&b.cost));
    let mut kept: Vec<Plan> = Vec::new();
    for plan in plans {
        let beaten = kept.iter().any(|k| k.startup <= plan.startup && k.order.covers(&plan.order));
        if !beaten && kept.len() < MAX_KEPT {
            kept.push(plan);
        }
    }
    kept
}

fn sorted(input: &Plan, keys: &[SortKey], limit: Option<u64>) -> Plan {
    if input.order.satisfies(keys) {
        return input.clone();
    }
    let kept = limit.map_or(input.rows, |n| input.rows.min(n as f64));
    let work = input.rows * kept.max(2.0).log2() * COMPARE;
    let startup = input.cost + work;
    let order = Order {
        keys: keys
            .iter()
            .map_while(|key| match key.expr {
                Scalar::Column(id) if key.nulls_first != key.descending => {
                    Some((id, key.descending))
                }
                _ => None,
            })
            .collect(),
        fixed: input.order.fixed.clone(),
    };
    let op = Op::Sort { input: input.clone(), keys: keys.to_vec(), limit };
    make(op, input.columns.clone(), kept, startup, startup + kept * ROW, order)
}

/// How well the rows of a table follow the order of an index, from 0 to 1.
fn closeness(table: &Table, index: &Index, shape: Shape) -> f64 {
    let Some(stats) = &table.stats else { return 0.0 };
    let Some(first) = stats.of(table, index.columns[0]) else { return 0.0 };
    // Within a value of the first column the second one gives the order, and
    // nobody knows how that fits. It does not matter if they share a page.
    let alike = shape.entries / first.distinct.max(1.0);
    if index.columns.len() > 1 && alike > shape.entries / shape.leaves.max(1.0) {
        return 0.0;
    }
    first.correlation * first.correlation
}

/// How many different pages are read when `count` rows are fetched from
/// anywhere in `pages` pages.
fn touched(pages: f64, count: f64) -> f64 {
    let pages = pages.max(1.0);
    if pages <= 1.0 { count.min(1.0) } else { pages * (1.0 - (1.0 - 1.0 / pages).powf(count)) }
}

/// Subqueries cost the most, and what may fail should run on few rows.
fn cheap_first(mut conditions: Vec<Scalar>) -> Vec<Scalar> {
    conditions.sort_by_key(|c| (c.has_subquery(), c.can_fail()));
    conditions
}

/// Whether an expression has the same value for all rows of a relation.
fn is_outside(expr: &Scalar, own: &[ColId]) -> bool {
    !expr.has_subquery() && !expr.is_volatile() && !expr.columns().iter().any(|id| own.contains(id))
}

fn is_key(condition: &Scalar, id: ColId) -> bool {
    matches!(condition, Scalar::Binary { left, .. } if **left == Scalar::Column(id))
}

/// If a condition is `key op value` or the reverse, gives the value.
fn key_condition<'c>(
    condition: &'c Scalar,
    id: ColId,
    own: &[ColId],
    wanted: BinaryOp,
) -> Option<&'c Scalar> {
    let Scalar::Binary { op, left, right } = condition else { return None };
    if *op != wanted || !op.is_comparison() {
        return None;
    }
    if **left == Scalar::Column(id) && is_outside(right, own) {
        Some(right)
    } else if **right == Scalar::Column(id) && is_outside(left, own) {
        Some(left)
    } else {
        None
    }
}

/// The first text after all those that start with `prefix`.
fn text_after(prefix: &str) -> Option<String> {
    // The bytes may stop being UTF-8 when one is raised, so raise the last
    // character that has a successor.
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let next =
            if last == '\u{D7FF}' { Some('\u{E000}') } else { char::from_u32(last as u32 + 1) };
        if let Some(next) = next {
            chars.push(next);
            let end: String = chars.into_iter().collect();
            debug_assert!(prefix_end(prefix.as_bytes()).is_some_and(|e| end.as_bytes() >= &e[..]));
            return Some(end);
        }
    }
    None
}

fn collect(plan: &Plan, out: &mut Vec<*const Physical>) {
    out.push(Arc::as_ptr(plan));
    plan.inputs().into_iter().for_each(|input| collect(input, out));
}

impl Physical {
    /// The input through which a column passes, if rows can be dropped there
    /// as well as here.
    fn source(&self, id: ColId) -> Option<usize> {
        let place = |inputs: [&Plan; 2]| inputs.iter().position(|p| p.columns.contains(&id));
        match &self.op {
            Op::Filter { .. } | Op::Sort { limit: None, .. } => Some(0),
            Op::Project { exprs: list, .. }
            | Op::HashAggregate { groups: list, .. }
            | Op::SortedAggregate { groups: list, .. } => {
                list.iter().any(|(own, e)| *own == id && *e == Scalar::Column(id)).then_some(0)
            }
            Op::HashJoin { kind, left, right, .. } | Op::NestedLoop { kind, left, right, .. } => {
                match kind {
                    JoinType::Full => None,
                    JoinType::Inner => place([left, right]),
                    _ => place([left, left]),
                }
            }
            Op::MergeJoin { left, right, .. } => place([left, right]),
            Op::IndexJoin { left, .. } | Op::Lateral { input: left, .. } => place([left, left]),
            _ => None,
        }
    }

    /// Whether a scan below can drop rows by the values of a column.
    fn can_sieve(&self, id: ColId) -> bool {
        match &self.op {
            Op::Scan(access) => {
                access.columns.iter().any(|(ordinal, own)| *own == id && *ordinal < COMPUTED)
            }
            _ => self.source(id).is_some_and(|i| self.inputs()[i].can_sieve(id)),
        }
    }

    /// Whether the scan that a column comes from expects to hear which values
    /// can match.
    pub fn wants_sieve(&self, id: ColId) -> bool {
        match &self.op {
            Op::Scan(access) => access.sieves.contains(&id),
            _ => self.source(id).is_some_and(|i| self.inputs()[i].wants_sieve(id)),
        }
    }

    fn sieved(&self, id: ColId, share: f64, jump: &dyn Fn(&Access) -> Option<Jump>) -> Plan {
        // Rows that are looked up come in another order.
        let free = self.order.keys.is_empty();
        let mut plan = self.clone();
        plan.rows = (plan.rows * share).max(plan.rows.min(1.0));
        let source = self.source(id);
        if let Op::Scan(access) = &mut plan.op {
            if !access.sieves.contains(&id) {
                access.sieves.push(id);
                access.jumps.extend(jump(access).filter(|_| free));
            }
        } else if let Some(i) = source {
            let input = plan.inputs_mut().swap_remove(i);
            *input = input.sieved(id, share, jump);
        }
        Arc::new(plan)
    }

    fn inputs_mut(&mut self) -> Vec<&mut Plan> {
        match &mut self.op {
            Op::Scan(_)
            | Op::Values { .. }
            | Op::Series { .. }
            | Op::Unnest { .. }
            | Op::Working { .. } => Vec::new(),
            Op::Filter { input, .. }
            | Op::Project { input, .. }
            | Op::Lateral { input, .. }
            | Op::Sort { input, .. }
            | Op::Limit { input, .. }
            | Op::HashAggregate { input, .. }
            | Op::SortedAggregate { input, .. }
            | Op::Window { input, .. } => vec![input],
            Op::IndexJoin { left, .. } => vec![left],
            Op::HashJoin { left, right, .. }
            | Op::MergeJoin { left, right, .. }
            | Op::NestedLoop { left, right, .. } => vec![left, right],
            Op::Union { inputs } => inputs.iter_mut().map(|(plan, _)| plan).collect(),
            Op::SetOp { left, right, .. } => vec![&mut left.0, &mut right.0],
            Op::Recursive { base, step, .. } => vec![&mut base.0, &mut step.0],
        }
    }

    pub fn inputs(&self) -> Vec<&Plan> {
        match &self.op {
            Op::Scan(_)
            | Op::Values { .. }
            | Op::Series { .. }
            | Op::Unnest { .. }
            | Op::Working { .. } => Vec::new(),
            Op::Filter { input, .. }
            | Op::Project { input, .. }
            | Op::Lateral { input, .. }
            | Op::Sort { input, .. }
            | Op::Limit { input, .. }
            | Op::HashAggregate { input, .. }
            | Op::SortedAggregate { input, .. }
            | Op::Window { input, .. } => vec![input],
            Op::IndexJoin { left, .. } => vec![left],
            Op::HashJoin { left, right, .. }
            | Op::MergeJoin { left, right, .. }
            | Op::NestedLoop { left, right, .. } => vec![left, right],
            Op::Union { inputs } => inputs.iter().map(|(plan, _)| plan).collect(),
            Op::SetOp { left, right, .. } => vec![&left.0, &right.0],
            Op::Recursive { base, step, .. } => vec![&base.0, &step.0],
        }
    }

    /// The name of the operator, and what it does.
    pub fn describe(&self, columns: &Columns) -> (String, String) {
        let list = |exprs: &[Scalar]| {
            exprs.iter().map(|e| show_part(e, columns)).collect::<Vec<_>>().join(" AND ")
        };
        let keys = |keys: &[(Scalar, Scalar)]| {
            let show =
                |(a, b): &(Scalar, Scalar)| format!("{} = {}", a.show(columns), b.show(columns));
            keys.iter().map(show).collect::<Vec<_>>().join(" AND ")
        };
        let join = |name: &str, kind: JoinType| match kind {
            JoinType::Inner => name.to_string(),
            kind => format!("{name} ({})", kind.name()),
        };
        // Operators that exist in both kinds of plan are described alike.
        let same = |plan: Logical| plan.describe(columns);
        let nothing = || Box::new(Logical::Values { columns: Vec::new(), rows: Vec::new() });
        match &self.op {
            Op::Scan(access) => access.describe(columns),
            Op::Values { rows } => {
                same(Logical::Values { columns: Vec::new(), rows: rows.clone() })
            }
            Op::Series { args } => same(Logical::Series { column: 0, args: args.clone() }),
            Op::Unnest { args, .. } => {
                same(Logical::Unnest { columns: Vec::new(), args: args.clone() })
            }
            Op::Filter { predicates, .. } => ("Filter".into(), list(predicates)),
            Op::Project { exprs, .. } => {
                same(Logical::Project { input: nothing(), exprs: exprs.clone() })
            }
            Op::HashJoin { kind, keys: k, .. } => (join("Hash Join", *kind), keys(k)),
            Op::MergeJoin { keys: k, .. } => ("Merge Join".into(), keys(k)),
            Op::IndexJoin { kind, right, .. } => {
                let (name, detail) = right.describe(columns);
                (join("Index Join", *kind), format!("{detail} ({name})"))
            }
            Op::NestedLoop { kind, on, .. } => (join("Nested Loop", *kind), list(on)),
            Op::Lateral { outer, .. } => {
                let kind = if *outer { JoinType::Left } else { JoinType::Inner };
                (join("Lateral Join", kind), String::new())
            }
            Op::Sort { keys, limit, .. } => match limit {
                Some(n) => ("Top N".into(), format!("first {n} by {}", show_keys(keys, columns))),
                None => ("Sort".into(), show_keys(keys, columns)),
            },
            Op::Limit { limit, offset, .. } => {
                same(Logical::Limit { input: nothing(), limit: *limit, offset: *offset })
            }
            Op::HashAggregate { groups, aggregates, .. }
            | Op::SortedAggregate { groups, aggregates, .. } => {
                let (groups, aggregates) = (groups.clone(), aggregates.clone());
                let grouped = !groups.is_empty();
                let (name, detail) = same(Logical::Aggregate {
                    input: nothing(),
                    groups,
                    aggregates,
                    always: vec![],
                });
                let how = match &self.op {
                    Op::HashAggregate { .. } => "Hash ",
                    _ if grouped => "Sorted ",
                    _ => "",
                };
                (format!("{how}{name}"), detail)
            }
            Op::Window { calls, .. } => {
                same(Logical::Window { input: nothing(), calls: calls.clone() })
            }
            Op::Union { .. } => ("Union All".into(), String::new()),
            Op::SetOp { op, all, .. } => {
                let name = if *op == SetOp::Except { "Hash Except" } else { "Hash Intersect" };
                (format!("{name}{}", if *all { " All" } else { "" }), String::new())
            }
            Op::Recursive { all, .. } => {
                ("Recursive Union".into(), if *all { "all" } else { "distinct" }.into())
            }
            Op::Working { name, .. } => ("Working Table".into(), name.clone()),
        }
    }

    /// Conditions that are checked on top of what the operator does anyway.
    pub fn residual(&self, columns: &Columns) -> Option<String> {
        let exprs = match &self.op {
            Op::Scan(access) | Op::IndexJoin { right: access, .. } => &access.filter,
            Op::HashJoin { on, .. } | Op::MergeJoin { on, .. } => on,
            _ => return None,
        };
        let text: Vec<_> = exprs.iter().map(|e| show_part(e, columns)).collect();
        (!text.is_empty()).then(|| text.join(" AND "))
    }
}

impl Access {
    fn name(&self) -> &'static str {
        match (&self.index, &self.ranges) {
            (None, None) => "Table Scan",
            (None, Some(_)) => "Primary Key Lookup",
            (Some(_), None) if self.covering => "Index Only Scan",
            (Some(_), _) if self.covering => "Index Only Lookup",
            (Some(_), None) => "Index Scan",
            (Some(_), Some(_)) => "Index Lookup",
        }
    }

    fn describe(&self, columns: &Columns) -> (String, String) {
        let mut text = self.table.name.clone();
        if self.alias != self.table.name {
            let _ = write!(text, " AS {}", self.alias);
        }
        if let Some(index) = &self.index {
            let _ = write!(text, " using {}", index.name);
        }
        if self.reverse {
            text.push_str(" backwards");
        }
        if self.once {
            text.push_str(", without repeats");
        }
        if !self.sieves.is_empty() {
            let names = self.sieves.iter().map(|id| Scalar::Column(*id).show(columns));
            let names = names.collect::<Vec<_>>().join(" and ");
            let _ = write!(text, ", only where the join has {names}");
        }
        if let Some(ranges) = &self.ranges {
            let key = match &self.index {
                Some(index) => index.columns.clone(),
                None => self.table.rowid_column.into_iter().collect(),
            };
            const SHOWN: usize = 3;
            let shown: Vec<_> =
                ranges.iter().take(SHOWN).map(|r| r.show(&self.table, &key, columns)).collect();
            let _ = write!(text, ": {}", shown.join(" or "));
            if ranges.len() > SHOWN {
                let _ = write!(text, " or {} more", ranges.len() - SHOWN);
            }
        }
        (self.name().into(), text)
    }
}

impl KeyRange {
    fn show(&self, table: &Table, key: &[usize], columns: &Columns) -> String {
        let name = |i: usize| &table.at(key[i]).name;
        let equal = self.equal.iter().enumerate();
        let mut parts: Vec<_> =
            equal.map(|(i, e)| format!("{} = {}", name(i), e.show(columns))).collect();
        for (limit, op) in [(&self.low, ">"), (&self.high, "<")] {
            if let Some((expr, inclusive)) = limit {
                let or_equal = if *inclusive { "=" } else { "" };
                let column = name(self.equal.len());
                parts.push(format!("{column} {op}{or_equal} {}", expr.show(columns)));
            }
        }
        parts.join(" AND ")
    }
}
