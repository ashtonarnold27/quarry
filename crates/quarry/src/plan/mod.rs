//! From a syntax tree to a plan.
//!
//! 1. [`bind`] looks up every name, checks every type and builds a
//!    [`Logical`] plan: *what* to compute.
//! 2. [`rules`] rewrites that plan into an equivalent one with less work.
//! 3. [`physical`] weighs the ways to run it by estimated cost and picks a
//!    [`physical::Physical`] plan: *how* to compute it.
//!
//! Columns have an id that is unique in the whole query, so moving a part of a
//! plan never changes what its expressions mean. Positions in a row appear only
//! at the very end, when the executor is built.

pub mod bind;
mod computed;
pub mod cost;
pub mod partial;
pub mod physical;
mod postgres;
mod row_values;
pub mod rules;
pub mod scalar;
mod spread;
pub mod stats;
pub mod suggest;

use std::cell::RefCell;
use std::fmt::Write;
use std::sync::Arc;

use crate::array::Element;
use crate::catalog::COMPUTED;
use crate::catalog::Table;
use crate::error::{Result, err};
use crate::exec::eval::NoEnv;
use crate::sql::ast::{self, Exclude, FrameUnit, SetOp};
use crate::value::{Type, Value};
pub use scalar::{Scalar, Subquery, SubqueryKind};

pub type ColId = u32;

/// The table column behind a query column.
#[derive(Clone, Debug)]
pub struct Origin {
    pub table: Arc<Table>,
    pub ordinal: usize,
    /// Tells apart two uses of one table in a query.
    pub instance: u32,
}

#[derive(Clone, Debug)]
pub struct ColumnInfo {
    pub name: Arc<str>,
    /// The name or alias of the table it came from.
    pub table: Option<Arc<str>>,
    /// None if it can only be `NULL`.
    pub ty: Option<Type>,
    pub origin: Option<Origin>,
}

impl ColumnInfo {
    fn is_computed(&self) -> bool {
        self.origin.as_ref().is_some_and(|origin| origin.ordinal >= COMPUTED)
    }
}

/// Every column that appears anywhere in a query.
#[derive(Clone, Debug, Default)]
pub struct Columns {
    list: Vec<ColumnInfo>,
    instances: u32,
    /// Types that something without a type would have to have.
    wanted: RefCell<Vec<(ColId, Type)>>,
}

impl Columns {
    pub fn add(&mut self, name: impl Into<Arc<str>>, ty: Option<Type>) -> ColId {
        self.push(ColumnInfo { name: name.into(), table: None, ty, origin: None })
    }

    pub fn push(&mut self, info: ColumnInfo) -> ColId {
        self.list.push(info);
        self.list.len() as ColId - 1
    }

    pub fn new_instance(&mut self) -> u32 {
        self.instances += 1;
        self.instances
    }

    pub fn get(&self, id: ColId) -> &ColumnInfo {
        &self.list[id as usize]
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    fn any_computed(&self) -> bool {
        self.list.iter().any(ColumnInfo::is_computed)
    }

    /// Notes that a type is wanted where this expression stands. That is how
    /// parameters without a value get one.
    pub fn want(&self, expr: &Scalar, ty: Type) {
        if let Scalar::Column(id) = expr
            && self.get(*id).ty.is_none()
        {
            self.wanted.borrow_mut().push((*id, ty));
        }
    }

    /// The first type that was wanted of a column.
    pub fn wanted(&self, id: ColId) -> Option<Type> {
        self.wanted.borrow().iter().find(|(other, _)| *other == id).map(|(_, ty)| *ty)
    }

    /// The name to show, with its table if the query uses several.
    pub fn label(&self, id: ColId) -> String {
        let info = self.get(id);
        if let Some(origin) = info.origin.as_ref().filter(|_| info.is_computed()) {
            let same = |other: &Origin| other.instance == origin.instance;
            let mut expr = origin.table.computed[origin.ordinal - COMPUTED].expr.clone();
            expr.visit_mut(&mut |part| {
                if let Scalar::Slot(slot) = part {
                    let is_it = |info: &ColumnInfo| {
                        info.origin.as_ref().is_some_and(|o| same(o) && o.ordinal == *slot)
                    };
                    if let Some(at) = self.list.iter().position(is_it) {
                        *part = Scalar::Column(at as ColId);
                    }
                }
            });
            return expr.show(self);
        }
        match &info.table {
            Some(table) if self.instances > 1 => {
                format!("{table}.{}", info.name)
            }
            _ => info.name.to_string(),
        }
    }

    pub fn labels(&self, ids: &[ColId]) -> String {
        let labels: Vec<_> = ids.iter().map(|&id| self.label(id)).collect();
        labels.join(", ")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SortKey {
    pub expr: Scalar,
    pub descending: bool,
    pub nulls_first: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateFunction {
    CountRows,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    StringAgg,
    ArrayAgg(Element),
    BoolAnd,
    BoolOr,
    /// The variance, or its root. A sample of `n` values has `n - 1` degrees
    /// of freedom.
    Spread {
        root: bool,
        sample: bool,
    },
    /// The value at a place in the order, from 0 to 1. Between two values it is
    /// the first after that place, or a mean of both.
    Percentile {
        at: Fraction,
        between: bool,
    },
    /// The most frequent value, and the first of them in the order.
    Mode,
}

/// A number from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fraction(pub f64);

// It is never NaN.
impl Eq for Fraction {}

#[derive(Clone, Debug, PartialEq)]
pub struct Aggregate {
    pub function: AggregateFunction,
    pub arg: Option<Scalar>,
    /// The separator of `string_agg`.
    pub separator: Option<Arc<str>>,
    pub distinct: bool,
    pub filter: Option<Scalar>,
    /// The order of the values, for a function that cares.
    pub order: Vec<SortKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowFunction {
    RowNumber,
    Rank,
    DenseRank,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
    PercentRank,
    CumeDist,
    Aggregate(AggregateFunction),
}

/// The rows around each row that a window function looks at.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub unit: FrameUnit,
    pub start: FrameBound,
    pub end: FrameBound,
    pub without: Exclude,
    /// With a distance in values, the argument that has the value of the row.
    pub own: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameBound {
    First,
    Before(i64),
    Current,
    After(i64),
    Last,
    /// A distance in values: the argument that has the furthest value.
    Value(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowCall {
    pub function: WindowFunction,
    /// The arguments, and after them the values that the frame needs.
    pub args: Vec<Scalar>,
    pub partition: Vec<Scalar>,
    pub order: Vec<SortKey>,
    pub frame: Option<Frame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    /// Keeps rows of the left side that match nothing.
    Left,
    /// Keeps such rows of both sides.
    Full,
    /// Rows of the left side that match something, once each.
    Semi,
    /// Rows of the left side that match nothing.
    Anti,
}

impl JoinType {
    /// Whether the columns of the right side are part of the result.
    pub fn keeps_right(self) -> bool {
        !matches!(self, Self::Semi | Self::Anti)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Inner => "Inner",
            Self::Left => "Left",
            Self::Full => "Full",
            Self::Semi => "Semi",
            Self::Anti => "Anti",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Logical {
    Scan {
        table: Arc<Table>,
        alias: String,
        /// The columns to read, as their place in the table and their id.
        columns: Vec<(usize, ColId)>,
        /// Where to put the row id, for `UPDATE` and `DELETE`.
        rowid: Option<ColId>,
    },
    Values {
        columns: Vec<ColId>,
        rows: Vec<Vec<Scalar>>,
    },
    /// `generate_series(start, stop, step)`
    Series {
        column: ColId,
        args: Vec<Scalar>,
    },
    /// `unnest(array, …)`. One more column than arrays counts the rows.
    Unnest {
        columns: Vec<ColId>,
        args: Vec<Scalar>,
    },
    Filter {
        input: Box<Logical>,
        /// All of these must be true.
        predicates: Vec<Scalar>,
    },
    Project {
        input: Box<Logical>,
        /// A column that is passed through keeps its id.
        exprs: Vec<(ColId, Scalar)>,
    },
    Join {
        kind: JoinType,
        left: Box<Logical>,
        right: Box<Logical>,
        on: Vec<Scalar>,
    },
    /// Joins each row with those that a subquery gives for it.
    Lateral {
        input: Box<Logical>,
        /// A subquery of the kind [`SubqueryKind::Rows`]. It sees the columns
        /// of the input as those of an outer query.
        rows: Scalar,
        /// Keeps rows for which the subquery gives none.
        outer: bool,
    },
    Aggregate {
        input: Box<Logical>,
        groups: Vec<(ColId, Scalar)>,
        aggregates: Vec<(ColId, Aggregate)>,
        /// Groups that exist even if no row goes in, by their keys. Totals
        /// need them. Without `groups` there is always one.
        always: Vec<Vec<Value>>,
    },
    Window {
        input: Box<Logical>,
        calls: Vec<(ColId, WindowCall)>,
    },
    Sort {
        input: Box<Logical>,
        keys: Vec<SortKey>,
    },
    Limit {
        input: Box<Logical>,
        limit: Option<u64>,
        offset: u64,
    },
    /// The rows of all inputs. Each brings its columns in the order of
    /// `columns`.
    Union {
        inputs: Vec<(Logical, Vec<ColId>)>,
        columns: Vec<ColId>,
    },
    /// `INTERSECT` and `EXCEPT`.
    SetOp {
        op: SetOp,
        all: bool,
        left: (Box<Logical>, Vec<ColId>),
        right: (Box<Logical>, Vec<ColId>),
        columns: Vec<ColId>,
    },
    /// Runs `step` on the rows that the last round added, until none are.
    Recursive {
        id: u32,
        columns: Vec<ColId>,
        base: (Box<Logical>, Vec<ColId>),
        step: (Box<Logical>, Vec<ColId>),
        /// `UNION ALL` keeps rows that were seen before.
        all: bool,
    },
    /// The rows that the last round of a `Recursive` added.
    Working {
        id: u32,
        name: String,
        columns: Vec<ColId>,
    },
}

impl Logical {
    pub fn lateral(input: Self, plan: Self, columns: Vec<ColId>, outer: bool) -> Self {
        let kind = SubqueryKind::Rows(columns);
        let rows = Subquery { kind, plan, column: None, index: None };
        Self::Lateral { input: Box::new(input), rows: Scalar::Subquery(Box::new(rows)), outer }
    }

    pub fn filter(self, predicates: Vec<Scalar>) -> Self {
        if predicates.is_empty() {
            return self;
        }
        match self {
            Self::Filter { input, predicates: mut all } => {
                for predicate in predicates {
                    if !all.contains(&predicate) {
                        all.push(predicate);
                    }
                }
                Self::Filter { input, predicates: all }
            }
            other => Self::Filter { input: Box::new(other), predicates },
        }
    }

    /// The columns of the result, in order.
    pub fn columns(&self) -> Vec<ColId> {
        match self {
            Self::Scan { columns, rowid, .. } => {
                columns.iter().map(|(_, id)| *id).chain(*rowid).collect()
            }
            Self::Values { columns, .. }
            | Self::Unnest { columns, .. }
            | Self::Union { columns, .. }
            | Self::SetOp { columns, .. }
            | Self::Recursive { columns, .. }
            | Self::Working { columns, .. } => columns.clone(),
            Self::Series { column, .. } => vec![*column],
            Self::Filter { input, .. } | Self::Sort { input, .. } | Self::Limit { input, .. } => {
                input.columns()
            }
            Self::Project { exprs, .. } => exprs.iter().map(|(id, _)| *id).collect(),
            Self::Join { kind, left, right, .. } => {
                let mut columns = left.columns();
                if kind.keeps_right() {
                    columns.extend(right.columns());
                }
                columns
            }
            Self::Lateral { input, rows, .. } => {
                [input.columns(), rows.lateral_columns().to_vec()].concat()
            }
            Self::Aggregate { groups, aggregates, .. } => {
                let groups = groups.iter().map(|(id, _)| *id);
                groups.chain(aggregates.iter().map(|(id, _)| *id)).collect()
            }
            Self::Window { input, calls } => {
                let mut columns = input.columns();
                columns.extend(calls.iter().map(|(id, _)| *id));
                columns
            }
        }
    }

    pub fn inputs(&self) -> Vec<&Self> {
        match self {
            Self::Scan { .. }
            | Self::Values { .. }
            | Self::Series { .. }
            | Self::Unnest { .. }
            | Self::Working { .. } => Vec::new(),
            Self::Filter { input, .. }
            | Self::Project { input, .. }
            | Self::Lateral { input, .. }
            | Self::Aggregate { input, .. }
            | Self::Window { input, .. }
            | Self::Sort { input, .. }
            | Self::Limit { input, .. } => vec![input],
            Self::Join { left, right, .. } => vec![left, right],
            Self::Union { inputs, .. } => inputs.iter().map(|(plan, _)| plan).collect(),
            Self::SetOp { left, right, .. } => vec![&left.0, &right.0],
            Self::Recursive { base, step, .. } => vec![&base.0, &step.0],
        }
    }

    /// Rebuilds the node with each input replaced.
    pub fn map_inputs(self, mut f: impl FnMut(Self) -> Self) -> Self {
        let mut boxed = |plan: Box<Self>| Box::new(f(*plan));
        match self {
            Self::Scan { .. }
            | Self::Values { .. }
            | Self::Series { .. }
            | Self::Unnest { .. }
            | Self::Working { .. } => self,
            Self::Filter { input, predicates } => Self::Filter { input: boxed(input), predicates },
            Self::Project { input, exprs } => Self::Project { input: boxed(input), exprs },
            Self::Lateral { input, rows, outer } => {
                Self::Lateral { input: boxed(input), rows, outer }
            }
            Self::Aggregate { input, groups, aggregates, always } => {
                Self::Aggregate { input: boxed(input), groups, aggregates, always }
            }
            Self::Window { input, calls } => Self::Window { input: boxed(input), calls },
            Self::Sort { input, keys } => Self::Sort { input: boxed(input), keys },
            Self::Limit { input, limit, offset } => {
                Self::Limit { input: boxed(input), limit, offset }
            }
            Self::Join { kind, left, right, on } => {
                Self::Join { kind, left: boxed(left), right: boxed(right), on }
            }
            Self::Union { inputs, columns } => {
                let inputs = inputs.into_iter().map(|(plan, ids)| (f(plan), ids)).collect();
                Self::Union { inputs, columns }
            }
            Self::SetOp { op, all, left, right, columns } => Self::SetOp {
                op,
                all,
                left: (boxed(left.0), left.1),
                right: (boxed(right.0), right.1),
                columns,
            },
            Self::Recursive { id, columns, base, step, all } => Self::Recursive {
                id,
                columns,
                base: (boxed(base.0), base.1),
                step: (boxed(step.0), step.1),
                all,
            },
        }
    }

    /// Visits the expressions of this node, but not of its inputs.
    pub fn visit_exprs(&self, f: &mut dyn FnMut(&Scalar)) {
        match self {
            Self::Scan { .. }
            | Self::Limit { .. }
            | Self::Union { .. }
            | Self::SetOp { .. }
            | Self::Recursive { .. }
            | Self::Working { .. } => {}
            Self::Values { rows, .. } => rows.iter().flatten().for_each(f),
            Self::Series { args, .. } | Self::Unnest { args, .. } => args.iter().for_each(f),
            Self::Filter { predicates, .. } => predicates.iter().for_each(f),
            Self::Project { exprs, .. } => exprs.iter().for_each(|(_, e)| f(e)),
            Self::Join { on, .. } => on.iter().for_each(f),
            Self::Lateral { rows, .. } => f(rows),
            Self::Aggregate { groups, aggregates, .. } => {
                groups.iter().for_each(|(_, e)| f(e));
                for (_, aggregate) in aggregates {
                    aggregate.arg.iter().chain(&aggregate.filter).for_each(&mut *f);
                    aggregate.order.iter().for_each(|key| f(&key.expr));
                }
            }
            Self::Window { calls, .. } => {
                for (_, call) in calls {
                    call.args.iter().chain(&call.partition).for_each(&mut *f);
                    call.order.iter().for_each(|key| f(&key.expr));
                }
            }
            Self::Sort { keys, .. } => keys.iter().for_each(|key| f(&key.expr)),
        }
    }

    /// Changes the expressions of this node, but not of its inputs.
    pub fn visit_exprs_mut(&mut self, f: &mut dyn FnMut(&mut Scalar)) {
        match self {
            Self::Scan { .. }
            | Self::Limit { .. }
            | Self::Union { .. }
            | Self::SetOp { .. }
            | Self::Recursive { .. }
            | Self::Working { .. } => {}
            Self::Values { rows, .. } => rows.iter_mut().flatten().for_each(f),
            Self::Series { args, .. } | Self::Unnest { args, .. } => {
                args.iter_mut().for_each(f);
            }
            Self::Filter { predicates, .. } => predicates.iter_mut().for_each(f),
            Self::Project { exprs, .. } => exprs.iter_mut().for_each(|(_, e)| f(e)),
            Self::Join { on, .. } => on.iter_mut().for_each(f),
            Self::Lateral { rows, .. } => f(rows),
            Self::Aggregate { groups, aggregates, .. } => {
                groups.iter_mut().for_each(|(_, e)| f(e));
                for (_, aggregate) in aggregates {
                    aggregate.arg.iter_mut().chain(&mut aggregate.filter).for_each(&mut *f);
                    aggregate.order.iter_mut().for_each(|key| f(&mut key.expr));
                }
            }
            Self::Window { calls, .. } => {
                for (_, call) in calls {
                    call.args.iter_mut().chain(&mut call.partition).for_each(&mut *f);
                    call.order.iter_mut().for_each(|key| f(&mut key.expr));
                }
            }
            Self::Sort { keys, .. } => keys.iter_mut().for_each(|key| f(&mut key.expr)),
        }
    }

    /// Changes every expression of the whole plan, subqueries included.
    pub fn visit_all_exprs_mut(&mut self, f: &mut dyn FnMut(&mut Scalar)) {
        self.visit_exprs_mut(&mut |expr| {
            expr.visit_mut(&mut |part| {
                if let Scalar::Subquery(subquery) = part {
                    subquery.plan.visit_all_exprs_mut(f);
                }
            });
            f(expr);
        });
        self.for_each_input_mut(&mut |input| input.visit_all_exprs_mut(f));
    }

    pub fn for_each_input_mut(&mut self, f: &mut dyn FnMut(&mut Self)) {
        match self {
            Self::Scan { .. }
            | Self::Values { .. }
            | Self::Series { .. }
            | Self::Unnest { .. }
            | Self::Working { .. } => {}
            Self::Filter { input, .. }
            | Self::Project { input, .. }
            | Self::Lateral { input, .. }
            | Self::Aggregate { input, .. }
            | Self::Window { input, .. }
            | Self::Sort { input, .. }
            | Self::Limit { input, .. } => f(input),
            Self::Join { left, right, .. } => {
                f(left);
                f(right);
            }
            Self::Union { inputs, .. } => inputs.iter_mut().for_each(|(plan, _)| f(plan)),
            Self::SetOp { left, right, .. } => {
                f(&mut left.0);
                f(&mut right.0);
            }
            Self::Recursive { base, step, .. } => {
                f(&mut base.0);
                f(&mut step.0);
            }
        }
    }

    /// The columns that the plan uses but does not make: those of an outer
    /// query, if this is a correlated subquery.
    pub fn free_columns(&self) -> Vec<ColId> {
        let (mut used, mut made) = (Vec::new(), Vec::new());
        self.collect_columns(&mut used, &mut made);
        let mut free: Vec<_> = used.into_iter().filter(|id| !made.contains(id)).collect();
        free.sort_unstable();
        free.dedup();
        free
    }

    fn collect_columns(&self, used: &mut Vec<ColId>, made: &mut Vec<ColId>) {
        self.visit_exprs(&mut |expr| expr.collect_columns(used));
        match self {
            Self::Union { inputs, .. } => inputs.iter().for_each(|(_, ids)| used.extend(ids)),
            Self::SetOp { left, right, .. } => used.extend(left.1.iter().chain(&right.1)),
            Self::Recursive { base, step, .. } => used.extend(base.1.iter().chain(&step.1)),
            _ => {}
        }
        if !matches!(self, Self::Filter { .. } | Self::Sort { .. } | Self::Limit { .. }) {
            made.extend(self.columns());
        }
        self.inputs().iter().for_each(|input| input.collect_columns(used, made));
    }

    /// One line about this node.
    pub fn describe(&self, columns: &Columns) -> (String, String) {
        let list = |exprs: &[Scalar], separator: &str| {
            let parts: Vec<_> = exprs.iter().map(|e| e.show(columns)).collect();
            parts.join(separator)
        };
        let named = |(id, expr): &(ColId, Scalar)| {
            let (name, text) = (columns.label(*id), expr.show(columns));
            if name == text { name } else { format!("{text} AS {name}") }
        };
        match self {
            Self::Scan { table, alias, columns: wanted, .. } => {
                let ids: Vec<_> = wanted.iter().map(|(_, id)| *id).collect();
                let name = if table.name == *alias {
                    alias.clone()
                } else {
                    format!("{} AS {alias}", table.name)
                };
                let names: Vec<_> = ids.iter().map(|&id| columns.get(id).name.clone()).collect();
                ("Scan".into(), format!("{name} ({})", names.join(", ")))
            }
            Self::Values { rows, .. } => {
                let s = if rows.len() == 1 { "" } else { "s" };
                ("Values".into(), format!("{} row{s}", rows.len()))
            }
            Self::Series { args, .. } => ("Series".into(), list(args, ", ")),
            Self::Unnest { args, .. } => ("Unnest".into(), list(args, ", ")),
            Self::Filter { predicates, .. } => ("Filter".into(), list(predicates, " AND ")),
            Self::Project { exprs, .. } => {
                let parts: Vec<_> = exprs.iter().map(named).collect();
                ("Project".into(), parts.join(", "))
            }
            Self::Join { kind, on, .. } if on.is_empty() && *kind == JoinType::Inner => {
                ("Cross Join".into(), String::new())
            }
            Self::Join { kind, on, .. } => (format!("{} Join", kind.name()), list(on, " AND ")),
            Self::Lateral { outer, .. } => {
                (if *outer { "Lateral Left Join" } else { "Lateral Join" }.into(), String::new())
            }
            Self::Aggregate { groups, aggregates, .. } => {
                let mut text = String::new();
                if !groups.is_empty() {
                    let parts: Vec<_> = groups.iter().map(named).collect();
                    let _ = write!(text, "by {}", parts.join(", "));
                }
                let parts: Vec<_> = aggregates.iter().map(|(_, a)| a.show(columns)).collect();
                if !parts.is_empty() {
                    let gap = if text.is_empty() { "" } else { ": " };
                    let _ = write!(text, "{gap}{}", parts.join(", "));
                }
                let name = if aggregates.is_empty() { "Distinct" } else { "Aggregate" };
                (name.into(), text)
            }
            Self::Window { calls, .. } => {
                let parts: Vec<_> = calls.iter().map(|(_, c)| c.show(columns)).collect();
                ("Window".into(), parts.join(", "))
            }
            Self::Sort { keys, .. } => ("Sort".into(), show_keys(keys, columns)),
            Self::Limit { limit, offset, .. } => {
                let mut text = limit.map_or(String::new(), |n| n.to_string());
                if *offset > 0 {
                    let _ = write!(text, " offset {offset}");
                }
                ("Limit".into(), text.trim().into())
            }
            Self::Union { .. } => ("Union All".into(), String::new()),
            Self::SetOp { op, all, .. } => {
                let name = if *op == SetOp::Except { "Except" } else { "Intersect" };
                (format!("{name}{}", if *all { " All" } else { "" }), String::new())
            }
            Self::Recursive { all, .. } => {
                ("Recursive Union".into(), if *all { "all" } else { "distinct" }.into())
            }
            Self::Working { name, .. } => ("Working Table".into(), name.clone()),
        }
    }
}

pub fn show_keys(keys: &[SortKey], columns: &Columns) -> String {
    let show = |key: &SortKey| {
        let order = if key.descending { " DESC" } else { "" };
        let nulls = match (key.nulls_first, key.descending) {
            (true, true) => " NULLS FIRST",
            (false, false) => " NULLS LAST",
            _ => "",
        };
        format!("{}{order}{nulls}", key.expr.show(columns))
    };
    keys.iter().map(show).collect::<Vec<_>>().join(", ")
}

impl AggregateFunction {
    /// Whether it takes its values from `WITHIN GROUP (ORDER BY …)`.
    pub fn is_ordered(self) -> bool {
        matches!(self, Self::Percentile { .. } | Self::Mode)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::CountRows | Self::Count => "count",
            Self::Sum => "sum",
            Self::Avg => "avg",
            Self::Min => "min",
            Self::Max => "max",
            Self::StringAgg => "string_agg",
            Self::ArrayAgg(_) => "array_agg",
            Self::BoolAnd => "bool_and",
            Self::BoolOr => "bool_or",
            Self::Spread { root: true, sample: true } => "stddev",
            Self::Spread { root: true, sample: false } => "stddev_pop",
            Self::Spread { root: false, sample: true } => "variance",
            Self::Spread { root: false, sample: false } => "var_pop",
            Self::Percentile { between: true, .. } => "percentile_cont",
            Self::Percentile { between: false, .. } => "percentile_disc",
            Self::Mode => "mode",
        }
    }
}

impl Aggregate {
    pub fn show(&self, columns: &Columns) -> String {
        let arg = self.arg.as_ref().map_or("*".into(), |a| a.show(columns));
        let distinct = if self.distinct { "DISTINCT " } else { "" };
        let mut order = String::new();
        if let AggregateFunction::Percentile { at, .. } = self.function {
            order = format!(" AT {}", at.0);
        } else if !self.order.is_empty() {
            order = format!(" ORDER BY {}", show_keys(&self.order, columns));
        }
        let mut text = format!("{}({distinct}{arg}{order})", self.function.name());
        if let Some(filter) = &self.filter {
            let _ = write!(text, " FILTER ({})", filter.show(columns));
        }
        text
    }
}

impl WindowFunction {
    /// Whether it looks at some of the rows, and not always at the partition.
    pub fn has_frame(self) -> bool {
        matches!(self, Self::FirstValue | Self::LastValue | Self::NthValue | Self::Aggregate(_))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::RowNumber => "row_number",
            Self::Rank => "rank",
            Self::DenseRank => "dense_rank",
            Self::Ntile => "ntile",
            Self::Lag => "lag",
            Self::Lead => "lead",
            Self::FirstValue => "first_value",
            Self::LastValue => "last_value",
            Self::NthValue => "nth_value",
            Self::PercentRank => "percent_rank",
            Self::CumeDist => "cume_dist",
            Self::Aggregate(function) => function.name(),
        }
    }
}

impl WindowCall {
    pub fn show(&self, columns: &Columns) -> String {
        let list =
            |exprs: &[Scalar]| exprs.iter().map(|e| e.show(columns)).collect::<Vec<_>>().join(", ");
        let mut over = Vec::new();
        if !self.partition.is_empty() {
            over.push(format!("PARTITION BY {}", list(&self.partition)));
        }
        if !self.order.is_empty() {
            over.push(format!("ORDER BY {}", show_keys(&self.order, columns)));
        }
        let mut args = &self.args[..];
        if let Some(frame) = &self.frame {
            let unit = match frame.unit {
                FrameUnit::Rows => "ROWS",
                FrameUnit::Range => "RANGE",
                FrameUnit::Groups => "GROUPS",
            };
            let bound = |bound| match bound {
                FrameBound::First => "start".into(),
                FrameBound::Before(n) => format!("{n} before"),
                FrameBound::Current => "current".into(),
                FrameBound::After(n) => format!("{n} after"),
                FrameBound::Last => "end".into(),
                FrameBound::Value(i) => self.args[i].show(columns),
            };
            over.push(format!("{unit} {} to {}", bound(frame.start), bound(frame.end)));
            let extra = matches!(frame.start, FrameBound::Value(_))
                || matches!(frame.end, FrameBound::Value(_));
            args = if extra { &args[..frame.own] } else { args };
        }
        format!("{}({}) OVER ({})", self.function.name(), list(args), over.join(" "))
    }
}

/// The value of an expression without columns, as the given type.
pub fn constant(expr: &ast::Expr, ty: Type) -> Result<Value> {
    let scalar = bind::bind_constant(expr, &[])?;
    let scalar = bind::coerce(scalar, ty, &Columns::default())
        .map_err(|_| err!(Type, "{expr} is not of type {ty}"))
        .map_err(|e| e.at(expr.span))?;
    scalar.eval(&[], &NoEnv).map_err(|e| e.at(expr.span))
}
