//! Binding: gives every name in a syntax tree a meaning, and checks types.

use std::borrow::Cow;
use std::sync::Arc;

use super::scalar::{Scalar, Subquery, SubqueryKind};
use super::*;
use crate::array::{Array, Element};
use crate::catalog::{Catalog, Column, suggest};
use crate::date;
use crate::db::insert_targets;
use crate::error::{Error, ErrorKind, Span, fail};
use crate::exec::eval::cast;
use crate::exec::func::{self, Arg, FUNCTIONS, Function};
use crate::sql::ast::{
    BinaryOp, Cte, Delete, Expr, ExprKind, Grouping, Ident, JoinKind, JoinOn, Merge, MergeAction,
    Query, Select, SelectItem, SetExpr, TableRef, UnaryOp, Update,
};

/// A common table expression is bound anew at each use, so a chain of them can
/// grow very quickly. This stops it.
const MAX_COLUMNS: usize = 20_000;

/// A plan and the names of its columns.
#[derive(Clone, Debug)]
pub struct BoundQuery {
    pub plan: Logical,
    pub outputs: Vec<(Arc<str>, ColId)>,
}

/// One table, or something like it, in a `FROM` clause.
#[derive(Clone, Debug)]
struct Source {
    alias: String,
    columns: Vec<(Arc<str>, ColId)>,
}

/// The names that an expression can use.
#[derive(Clone, Default)]
struct Scope<'a> {
    sources: Vec<Source>,
    /// Columns that `USING` merged into one from another table.
    hidden: Vec<ColId>,
    /// Columns that belong to no table, made by `USING` in a full join.
    merged: Vec<(Arc<str>, ColId)>,
    /// The query around a subquery.
    outer: Option<&'a Scope<'a>>,
}

/// Which calls an expression may contain, and those found so far.
struct Calls {
    /// The clause, for errors.
    place: &'static str,
    aggregates: Option<Vec<(ColId, Aggregate)>>,
    windows: Option<Vec<(ColId, WindowCall)>>,
    /// Calls of `grouping()`, which only make sense once the groups are known.
    groupings: Vec<(ColId, Vec<Scalar>, Span)>,
    /// The `WINDOW` clause.
    named: Vec<(Ident, ast::WindowSpec)>,
}

impl Calls {
    fn none(place: &'static str) -> Self {
        let (groupings, named) = (Vec::new(), Vec::new());
        Self { place, aggregates: None, windows: None, groupings, named }
    }
}

#[derive(Clone)]
struct CteBinding {
    name: String,
    kind: CteKind,
}

#[derive(Clone)]
// There are few of them, and they do not live long.
#[allow(clippy::large_enum_variant)]
enum CteKind {
    Query {
        cte: Cte,
        recursive: bool,
    },
    /// The query being defined, seen from inside itself.
    Working {
        id: u32,
        columns: Vec<(Arc<str>, Option<Type>)>,
    },
}

/// One `WHEN` of a `MERGE`.
pub struct Case {
    pub action: Action,
    /// The columns that get a value, and where the first of those is in a row.
    pub targets: Vec<usize>,
    pub start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nothing,
    Delete,
    Update,
    Insert,
}

/// What `OLD` and `NEW` stand for in a trigger.
#[derive(Clone, Copy)]
pub struct RowNames<'a> {
    pub table: &'a Table,
    pub old: bool,
    pub new: bool,
}

/// The columns of a made up table, and its rows.
pub type Tables = (&'static [(&'static str, Type)], Vec<Vec<Value>>);

pub struct Binder<'a> {
    pub catalog: &'a Catalog,
    params: &'a [Value],
    /// The plan will run again with other parameters, so their values must not
    /// become a part of it. `NULL` may, because it changes types.
    pub reusable: bool,
    /// The row that set a trigger off, whose columns are the parameters.
    pub row: Option<RowNames<'a>>,
    /// Instead of values, parameters have a column each, to find out what type
    /// they need. Such a plan cannot run.
    pub open: Option<Vec<ColId>>,
    pub columns: Columns,
    ctes: Vec<CteBinding>,
    views: Vec<String>,
    next_working: u32,
    /// Whether a list of `VALUES` goes straight into a table.
    inserts: bool,
}

/// Binds an expression that may not refer to anything.
pub fn bind_constant(expr: &Expr, params: &[Value]) -> Result<Scalar> {
    let catalog = Catalog::default();
    let mut binder = Binder::new(&catalog, params);
    let scalar = binder.expr(expr, &Scope::default(), &mut Calls::none("a constant expression"))?;
    if !scalar.is_pure() {
        return Err(err!(Unsupported, "only constants are allowed here").at(expr.span));
    }
    Ok(scalar)
}

/// Binds the `DEFAULT` of a column, which can be `now()`.
pub fn bind_default(expr: &Expr, column: &Column) -> Result<Scalar> {
    let catalog = Catalog::default();
    let mut binder = Binder::new(&catalog, &[]);
    let scalar = binder.expr(expr, &Scope::default(), &mut Calls::none("DEFAULT"))?;
    if scalar.has_subquery() {
        return Err(err!(Unsupported, "DEFAULT cannot contain a subquery").at(expr.span));
    }
    binder.assign(scalar, column, expr.span)
}

/// Binds what a generated column is computed from, over the places of a row.
pub fn bind_generated(table: &Table, column: usize, expr: &Expr) -> Result<Scalar> {
    let definition = &table.definition.columns[column];
    let name = &definition.name;
    if definition.default.is_some() || definition.primary_key {
        let error = err!(Constraint, "{name} is computed, so it cannot be a key or have a default");
        return Err(error.at(name.span));
    }
    let scalar = in_index(
        table,
        expr,
        |binder, scope| {
            let scalar = binder.expr(expr, scope, &mut Calls::none("a generated column"))?;
            binder.assign(scalar, &table.columns[column], expr.span)
        },
        |scalar, _| Ok(scalar),
        std::slice::from_mut,
    )?;
    let generated = |slot: &usize| table.definition.columns[*slot].generated.is_some();
    if scalar.any(&|part| matches!(part, Scalar::Slot(slot) if generated(slot))) {
        let error = err!(Unsupported, "a generated column cannot use another one");
        return Err(error.at(expr.span));
    }
    Ok(scalar)
}

/// Binds something in an index, which sees one row of its table.
fn in_index<T>(
    table: &Table,
    expr: &Expr,
    bind: impl FnOnce(&mut Binder, &Scope) -> Result<Scalar>,
    then: impl FnOnce(Scalar, &Columns) -> Result<T>,
    parts: impl FnOnce(&mut T) -> &mut [Scalar],
) -> Result<T> {
    let catalog = Catalog::default();
    let mut binder = Binder::new(&catalog, &[]);
    let (bound, _) = binder.scan(&Arc::new(table.clone()), &table.name, false);
    let ids: Vec<_> = bound.outputs.iter().map(|(_, id)| *id).collect();
    let source = Source { alias: table.name.clone(), columns: bound.outputs };
    let scope = Scope { sources: vec![source], ..Scope::default() };
    let scalar = bind(&mut binder, &scope)?;
    if !scalar.is_pure() {
        let error = err!(Unsupported, "only the row itself can be used here");
        return Err(error.at(expr.span));
    }
    let mut bound = then(scalar, &binder.columns)?;
    for part in parts(&mut bound) {
        part.substitute(&|id| ids.iter().position(|i| *i == id).map(Scalar::Slot));
    }
    Ok(bound)
}

/// Binds the `WHERE` of an index, over the places of a row.
pub fn index_filter(table: &Table, expr: &Expr) -> Result<Vec<Scalar>> {
    in_index(
        table,
        expr,
        |binder, scope| binder.condition(expr, scope, &mut Calls::none("an index")),
        |condition, columns| Ok(super::rules::normal(condition, columns)),
        |parts| parts,
    )
}

/// Binds an expression that is indexed, over the places of a row.
pub fn index_expr(table: &Table, expr: &Expr) -> Result<(Scalar, Type)> {
    in_index(
        table,
        expr,
        |binder, scope| binder.expr(expr, scope, &mut Calls::none("an index")),
        |scalar, columns| {
            let scalar = super::rules::normal_expr(scalar, columns);
            match scalar.ty(columns) {
                Some(ty) if !scalar.columns().is_empty() => Ok((scalar, ty)),
                _ => Err(err!(Type, "{expr} is the same for every row").at(expr.span)),
            }
        },
        |(scalar, _)| std::slice::from_mut(scalar),
    )
}

/// An expression, or what `DEFAULT` stands for.
pub fn or_default<'e>(expr: &'e Expr, table: &'e Table, column: usize) -> Cow<'e, Expr> {
    if expr.kind != ExprKind::Default {
        return Cow::Borrowed(expr);
    }
    let nothing = Expr { kind: ExprKind::Literal(Value::Null), span: expr.span };
    let default = table.definition.columns[column].default.clone();
    Cow::Owned(default.map_or(nothing, |default| Expr { span: expr.span, ..default }))
}

/// The same `VALUES`, if `DEFAULT` is in it. A row without values has nothing
/// but defaults.
fn with_defaults(query: &Query, table: &Table, targets: &[usize]) -> Option<Query> {
    let SetExpr::Values(rows) = &query.body else { return None };
    let is_default = |expr: &Expr| expr.kind == ExprKind::Default;
    if !rows.iter().any(|row| row.is_empty() || row.iter().any(is_default)) {
        return None;
    }
    let all = vec![Expr { kind: ExprKind::Default, span: Span::default() }; targets.len()];
    let rows = rows.iter().map(|row| {
        let row = if row.is_empty() { &all } else { row };
        let cells = row.iter().enumerate().map(|(i, expr)| match targets.get(i) {
            Some(&column) => or_default(expr, table, column).into_owned(),
            None => expr.clone(),
        });
        cells.collect()
    });
    Some(Query { body: SetExpr::Values(rows.collect()), ..query.clone() })
}

/// A column that can be given a value.
pub fn writable<'t>(table: &'t Table, column: usize, name: &Ident) -> Result<&'t Column> {
    let found = &table.columns[column];
    if found.generated.is_some() {
        let error = err!(Constraint, "{name} is computed, so it cannot be given a value");
        return Err(error.at(name.span));
    }
    Ok(found)
}

impl<'a> Binder<'a> {
    pub fn new(catalog: &'a Catalog, params: &'a [Value]) -> Self {
        Self {
            catalog,
            params,
            reusable: false,
            row: None,
            open: None,
            columns: Columns::default(),
            ctes: Vec::new(),
            views: Vec::new(),
            next_working: 0,
            inserts: false,
        }
    }

    pub fn query(&mut self, query: &Query) -> Result<BoundQuery> {
        self.bind_query(query, None)
    }

    // Queries.

    fn bind_query(&mut self, query: &Query, outer: Option<&Scope>) -> Result<BoundQuery> {
        if self.columns.len() > MAX_COLUMNS {
            fail!(Unsupported, "this query expands to too many columns");
        }
        let visible = self.ctes.len();
        for cte in &query.with {
            let kind = CteKind::Query { cte: cte.clone(), recursive: query.recursive };
            self.ctes.push(CteBinding { name: cte.name.name.clone(), kind });
        }
        let bound = self.bind_body(query, outer);
        self.ctes.truncate(visible);
        let BoundQuery { mut plan, outputs } = bound?;
        let limit = self.row_count(query.limit.as_ref())?;
        let offset = self.row_count(query.offset.as_ref())?.unwrap_or(0);
        if limit.is_some() || offset > 0 {
            // Limiting first is cheaper than computing columns for rows that
            // are then thrown away.
            plan = match plan {
                Logical::Project { input, exprs } => {
                    let input = Box::new(Logical::Limit { input, limit, offset });
                    Logical::Project { input, exprs }
                }
                other => Logical::Limit { input: Box::new(other), limit, offset },
            };
        }
        Ok(BoundQuery { plan, outputs })
    }

    /// A column of `OLD` or `NEW`, which come one after the other.
    fn of_changed_row(&self, which: &Ident, name: &Ident) -> Result<Scalar> {
        let row = self.row.expect("it was asked for");
        let is_new = which.name == "new";
        if !(if is_new { row.new } else { row.old }) {
            let (what, has) = if is_new { ("DELETE", "NEW") } else { ("INSERT", "OLD") };
            return Err(err!(Name, "a trigger for {what} has no {has} row").at(which.span));
        }
        let column = row.table.column(name)?;
        let place = if is_new { row.table.columns.len() + column } else { column };
        Ok(match self.params.get(place) {
            Some(value) if !self.reusable => Scalar::Const(value.clone()),
            _ => Scalar::Param(place, row.table.columns[column].ty),
        })
    }

    /// Binds the `WHEN` of a trigger.
    pub fn row_condition(&mut self, when: &Expr) -> Result<Scalar> {
        let condition = self.condition(when, &Scope::default(), &mut Calls::none("WHEN"))?;
        if condition.has_subquery() {
            let error = err!(Unsupported, "WHEN cannot contain a subquery").at(when.span);
            return Err(error.hint("put it into the WHERE of a statement of the trigger"));
        }
        Ok(condition)
    }

    fn row_count(&mut self, expr: Option<&Expr>) -> Result<Option<u64>> {
        let Some(expr) = expr else { return Ok(None) };
        if self.open.is_some() {
            let count = self.expr(expr, &Scope::default(), &mut Calls::none("LIMIT"))?;
            self.columns.want(&count, Type::Integer);
            return Ok(None);
        }
        // The number of rows shapes the plan, so a reusable one cannot take it
        // from a parameter.
        let params = if self.reusable { &[] } else { self.params };
        let value = bind_constant(expr, params)?.eval(&[], &NoEnv)?;
        match value {
            Value::Null => Ok(None),
            Value::Integer(n) if n >= 0 => Ok(Some(n as u64)),
            _ => Err(err!(Type, "{value} is not a number of rows").at(expr.span)),
        }
    }

    fn bind_body(&mut self, query: &Query, outer: Option<&Scope>) -> Result<BoundQuery> {
        if let SetExpr::Select(select) = &query.body {
            return self.select(select, &query.order_by, outer);
        }
        let BoundQuery { plan, outputs } = self.set_expr(&query.body, outer)?;
        if query.order_by.is_empty() {
            return Ok(BoundQuery { plan, outputs });
        }
        let source = Source { alias: String::new(), columns: outputs.clone() };
        let scope = Scope { sources: vec![source], ..Scope::default() };
        let mut keys = Vec::new();
        for item in &query.order_by {
            let expr = match ordinal(&item.expr, outputs.len(), "ORDER BY")? {
                Some(i) => Scalar::Column(outputs[i].1),
                None => self.expr(&item.expr, &scope, &mut Calls::none("ORDER BY"))?,
            };
            keys.push(sort_key(expr, item));
        }
        Ok(BoundQuery { plan: Logical::Sort { input: Box::new(plan), keys }, outputs })
    }

    fn set_expr(&mut self, body: &SetExpr, outer: Option<&Scope>) -> Result<BoundQuery> {
        match body {
            SetExpr::Select(select) => self.select(select, &[], outer),
            SetExpr::Nested(query) => self.bind_query(query, outer),
            SetExpr::Values(rows) => self.values(rows, outer),
            SetExpr::Operation { op, all, left, right } => {
                let left = self.set_expr(left, outer)?;
                let right = self.set_expr(right, outer)?;
                self.combine(*op, *all, left, right)
            }
        }
    }

    fn values(&mut self, rows: &[Vec<Expr>], outer: Option<&Scope>) -> Result<BoundQuery> {
        let scope = Scope { outer, ..Scope::default() };
        let width = rows[0].len();
        let mut bound = Vec::new();
        for row in rows {
            if row.len() != width {
                let span = row[0].span;
                return Err(err!(Type, "this row has {} values, not {width}", row.len()).at(span));
            }
            let mut scalars = Vec::new();
            for expr in row {
                scalars.push(self.expr(expr, &scope, &mut Calls::none("VALUES"))?);
            }
            bound.push(scalars);
        }
        let column = |i: usize| bound.iter().zip(rows).map(move |(b, r)| (&b[i], r[i].span));
        // On the way into a table, each value goes to the type of its column.
        let shared = |i| if self.inserts { Ok(None) } else { self.shared_type(column(i)) };
        let types: Vec<_> = (0..width).map(shared).collect::<Result<_>>()?;
        for row in &mut bound {
            for (scalar, ty) in row.iter_mut().zip(&types) {
                if let Some(ty) = ty {
                    *scalar = coerce(std::mem::take(scalar), *ty, &self.columns)?;
                }
            }
        }
        let names = (1..=width).map(|i| Arc::<str>::from(format!("column{i}")));
        let outputs: Vec<_> =
            names.zip(types).map(|(n, ty)| (n.clone(), self.columns.add(n, ty))).collect();
        let columns = outputs.iter().map(|(_, id)| *id).collect();
        Ok(BoundQuery { plan: Logical::Values { columns, rows: bound }, outputs })
    }

    fn combine(
        &mut self,
        op: SetOp,
        all: bool,
        left: BoundQuery,
        right: BoundQuery,
    ) -> Result<BoundQuery> {
        let (l, r) = (left.outputs.len(), right.outputs.len());
        if l != r {
            fail!(Type, "both sides of {} need as many columns; they have {l} and {r}", op.name());
        }
        let mut types = Vec::new();
        for ((_, l), (_, r)) in left.outputs.iter().zip(&right.outputs) {
            types.push(unify(self.columns.get(*l).ty, self.columns.get(*r).ty)?);
        }
        let left_plan = self.convert(left.plan, &left.outputs, &types)?;
        let right_plan = self.convert(right.plan, &right.outputs, &types)?;
        let outputs: Vec<_> = left
            .outputs
            .iter()
            .zip(types)
            .map(|((name, _), ty)| (name.clone(), self.columns.add(name.clone(), ty)))
            .collect();
        let columns: Vec<_> = outputs.iter().map(|(_, id)| *id).collect();
        let plan = match op {
            SetOp::Union => {
                let union = Logical::Union {
                    inputs: vec![left_plan, right_plan],
                    columns: columns.clone(),
                };
                if all { union } else { distinct(union, &columns) }
            }
            _ => {
                let boxed = |(plan, ids): (Logical, Vec<ColId>)| (Box::new(plan), ids);
                Logical::SetOp {
                    op,
                    all,
                    left: boxed(left_plan),
                    right: boxed(right_plan),
                    columns,
                }
            }
        };
        Ok(BoundQuery { plan, outputs })
    }

    /// Gives the columns of a query the wanted types.
    fn convert(
        &mut self,
        plan: Logical,
        outputs: &[(Arc<str>, ColId)],
        types: &[Option<Type>],
    ) -> Result<(Logical, Vec<ColId>)> {
        let ids: Vec<_> = outputs.iter().map(|(_, id)| *id).collect();
        let fits = |(id, ty): (&ColId, &Option<Type>)| {
            let own = self.columns.get(*id).ty;
            own.is_none() || own == *ty
        };
        if ids.iter().zip(types).all(fits) {
            return Ok((plan, ids));
        }
        let mut exprs: Vec<(ColId, Scalar)> = Vec::new();
        let mut converted = Vec::new();
        for ((name, id), ty) in outputs.iter().zip(types) {
            let mut expr = Scalar::Column(*id);
            if let Some(ty) = ty {
                expr = coerce(expr, *ty, &self.columns)?;
            }
            let id =
                if expr == Scalar::Column(*id) { *id } else { self.columns.add(name.clone(), *ty) };
            converted.push(id);
            exprs.push((id, expr));
        }
        Ok((Logical::Project { input: Box::new(plan), exprs }, converted))
    }

    fn select(
        &mut self,
        select: &Select,
        order_by: &[ast::OrderItem],
        outer: Option<&Scope>,
    ) -> Result<BoundQuery> {
        let spread = spread::expand(select)?;
        let select = spread.as_ref().unwrap_or(select);
        let (mut plan, mut scope) = match &select.from {
            Some(from) => self.table_ref(from, outer)?,
            None => (Logical::Values { columns: vec![], rows: vec![vec![]] }, Scope::default()),
        };
        scope.outer = outer;
        // SELECT * does not show it.
        let hidden = scope.sources.iter().filter(|source| source.alias == spread::SPREAD);
        let hidden: Vec<_> = hidden.flat_map(|s| s.columns.iter().map(|(_, id)| *id)).collect();
        scope.hidden.extend(hidden);
        if let Some(filter) = &select.filter {
            let filter = self.condition(filter, &scope, &mut Calls::none("WHERE"))?;
            plan = plan.filter(vec![filter]);
        }

        let mut calls = Calls {
            place: "SELECT",
            aggregates: Some(Vec::new()),
            windows: Some(Vec::new()),
            groupings: Vec::new(),
            named: select.windows.clone(),
        };
        let mut items = Vec::new();
        // The spans of items, to point at one that is not grouped.
        let mut spans = Vec::new();
        for item in &select.items {
            self.select_item(item, &scope, &mut calls, &mut items)?;
            let span = match item {
                SelectItem::Expr { expr, .. } => expr.span,
                SelectItem::Wildcard(span) => *span,
                SelectItem::TableWildcard(table) => table.span,
            };
            spans.resize(items.len(), span);
        }

        let own = plan.columns();
        let sets = grouping_sets(&select.group_by)?;
        let several = sets.len() > 1;
        let mut groups: Vec<(ColId, Scalar)> = Vec::new();
        // The place in `groups` of each expression, in the order of `sets`.
        let mut places = Vec::new();
        for expr in sets.iter().flatten() {
            let group = match ordinal(expr, items.len(), "GROUP BY")? {
                Some(i) => items[i].1.clone(),
                None => self.group_expr(expr, &scope, &items)?,
            };
            if calls.aggregates.iter().flatten().any(|(id, _)| group.columns().contains(id)) {
                return Err(err!(Name, "GROUP BY cannot contain an aggregate").at(expr.span));
            }
            let place = groups.iter().position(|(_, g)| *g == group);
            places.push(place.unwrap_or(groups.len()));
            if place.is_none() {
                // A column that is NULL in some sets is not the column itself.
                let known = if several { &[][..] } else { &own };
                groups.push((self.column_for(&group, known, expr.to_string()), group));
            }
        }
        calls.place = "HAVING";
        let windows = calls.windows.take();
        let mut having = match &select.having {
            Some(having) => Some(self.condition(having, &scope, &mut calls)?),
            None => None,
        };
        calls.windows = windows;
        calls.place = "ORDER BY";
        let mut keys = Vec::new();
        // Keys that name a selected column, by its place.
        let mut selected = Vec::new();
        for item in order_by {
            let place = selected_item(&item.expr, &items)?;
            let expr = match place {
                Some(_) => Scalar::default(),
                None => self.expr(&item.expr, &scope, &mut calls)?,
            };
            keys.push(sort_key(expr, item));
            selected.push(place);
        }
        calls.place = "DISTINCT ON";
        let mut first_of = Vec::new();
        for expr in &select.distinct_on {
            let named = match ordinal(expr, items.len(), "DISTINCT ON")? {
                Some(place) => Some(place),
                None => selected_item(expr, &items)?,
            };
            first_of.push(match named {
                Some(place) => items[place].1.clone(),
                None => self.expr(expr, &scope, &mut calls)?,
            });
        }

        let mut places = places.into_iter();
        let sets: Vec<Vec<usize>> =
            sets.iter().map(|set| places.by_ref().take(set.len()).collect()).collect();
        let groupings = std::mem::take(&mut calls.groupings);
        if let (true, Some((_, _, span))) = (sets.is_empty(), groupings.first()) {
            return Err(err!(Name, "grouping() needs a GROUP BY").at(*span));
        }
        let aggregates = calls.aggregates.unwrap_or_default();
        let mut windows = calls.windows.unwrap_or_default();
        if !sets.is_empty() || !aggregates.is_empty() || having.is_some() {
            // From here on only the groups and the aggregates exist.
            let mut made: Vec<_> = aggregates.iter().map(|(id, _)| *id).collect();
            made.extend(windows.iter().map(|(id, _)| *id));
            let given = plan.columns();
            made.extend(groupings.iter().map(|(id, ..)| *id));
            let set = several.then(|| self.columns.add("grouping set", Some(Type::Integer)));
            let mut meanings = Vec::new();
            for (id, args, span) in &groupings {
                meanings.push((*id, meaning(args, &groups, &sets, set, *span)?));
            }
            let mut regroup = |expr: &mut Scalar, span| {
                self.regroup(expr, &mut groups, &made, &given, several, span)?;
                expr.substitute(&|id| {
                    meanings.iter().find(|(other, _)| *other == id).map(|(_, to)| to.clone())
                });
                Result::Ok(())
            };
            for ((_, expr), span) in items.iter_mut().zip(&spans) {
                regroup(expr, *span)?;
            }
            if let (Some(expr), Some(source)) = (&mut having, &select.having) {
                regroup(expr, source.span)?;
            }
            for (key, item) in keys.iter_mut().zip(order_by) {
                regroup(&mut key.expr, item.expr.span)?;
            }
            for (expr, source) in first_of.iter_mut().zip(&select.distinct_on) {
                regroup(expr, source.span)?;
            }
            for (_, call) in &mut windows {
                let exprs = call.args.iter_mut().chain(&mut call.partition);
                for expr in exprs.chain(call.order.iter_mut().map(|key| &mut key.expr)) {
                    regroup(expr, Span::default())?;
                }
            }
            let mut always = Vec::new();
            if let Some(set) = set {
                (plan, always) = self.expand(plan, &mut groups, &sets, set);
            }
            plan = Logical::Aggregate { input: Box::new(plan), groups, aggregates, always };
            plan = plan.filter(having.into_iter().collect());
        }
        if !windows.is_empty() {
            plan = Logical::Window { input: Box::new(plan), calls: windows };
        }
        if !first_of.is_empty() {
            let order = keys.iter().zip(&selected).map(|(key, place)| {
                let expr = place.map_or(&key.expr, |i| &items[i].1).clone();
                SortKey { expr, ..*key }
            });
            let order: Vec<_> = order.collect();
            if !order.iter().take(first_of.len()).all(|key| first_of.contains(&key.expr)) {
                let error = err!(Name, "ORDER BY must begin with the columns of DISTINCT ON");
                return Err(error.at(order_by[0].expr.span));
            }
            plan = self.first_rows(plan, first_of, order);
        }

        let own = plan.columns();
        let mut exprs: Vec<(ColId, Scalar)> = Vec::new();
        let mut outputs = Vec::new();
        for (name, expr) in items {
            let id = match exprs.iter().find(|(_, e)| *e == expr) {
                Some((id, _)) => *id,
                None => {
                    let id = self.column_for(&expr, &own, name.clone());
                    exprs.push((id, expr));
                    id
                }
            };
            outputs.push((name, id));
        }
        let shown = exprs.len();
        // Sort by the output columns, and by extra ones where those are not
        // enough.
        for ((key, item), place) in keys.iter_mut().zip(order_by).zip(selected) {
            if let Some(i) = place {
                key.expr = Scalar::Column(outputs[i].1);
                continue;
            }
            let expr = std::mem::take(&mut key.expr);
            let id = match exprs.iter().find(|(_, e)| *e == expr) {
                Some((id, _)) => *id,
                None if select.distinct => {
                    let error = err!(Name, "with DISTINCT, ORDER BY can only use selected columns");
                    return Err(error.at(item.expr.span));
                }
                None => {
                    let id = self.column_for(&expr, &own, item.expr.to_string());
                    exprs.push((id, expr));
                    id
                }
            };
            key.expr = Scalar::Column(id);
        }
        let pass: Vec<_> =
            exprs[..shown].iter().map(|(id, _)| (*id, Scalar::Column(*id))).collect();
        let extra = exprs.len() > shown;
        plan = Logical::Project { input: Box::new(plan), exprs };
        if select.distinct {
            let ids: Vec<_> = pass.iter().map(|(id, _)| *id).collect();
            plan = distinct(plan, &ids);
        }
        if !keys.is_empty() {
            plan = Logical::Sort { input: Box::new(plan), keys };
        }
        if extra {
            plan = Logical::Project { input: Box::new(plan), exprs: pass };
        }
        Ok(BoundQuery { plan, outputs })
    }

    /// `DISTINCT ON`: the first row for each value of `of`.
    fn first_rows(&mut self, plan: Logical, of: Vec<Scalar>, order: Vec<SortKey>) -> Logical {
        let call = WindowCall {
            function: WindowFunction::RowNumber,
            args: Vec::new(),
            partition: of,
            order,
            frame: None,
        };
        let place = self.columns.add("row_number", Some(Type::Integer));
        let plan = Logical::Window { input: Box::new(plan), calls: vec![(place, call)] };
        plan.filter(vec![Scalar::binary(BinaryOp::Eq, Scalar::Column(place), number(1))])
    }

    /// The id for the result of an expression. A plain column of the input keeps
    /// its own. One of an outer query must not, or it would seem to come from
    /// in here.
    fn column_for(&mut self, expr: &Scalar, own: &[ColId], name: impl Into<Arc<str>>) -> ColId {
        match expr {
            Scalar::Column(id) if own.contains(id) => *id,
            // A parameter keeps its id, since its type may come to light later.
            Scalar::Column(id) if self.open.as_ref().is_some_and(|open| open.contains(id)) => *id,
            _ => {
                let ty = expr.ty(&self.columns);
                self.columns.add(name, ty)
            }
        }
    }

    fn select_item(
        &mut self,
        item: &SelectItem,
        scope: &Scope,
        calls: &mut Calls,
        items: &mut Vec<(Arc<str>, Scalar)>,
    ) -> Result<()> {
        let column = |(name, id): &(Arc<str>, ColId)| (name.clone(), Scalar::Column(*id));
        match item {
            SelectItem::Wildcard(span) => {
                if scope.sources.is_empty() {
                    return Err(err!(Name, "there is no table to select * from").at(*span));
                }
                items.extend(scope.merged.iter().map(column));
                let all = scope.sources.iter().flat_map(|s| &s.columns);
                items.extend(all.filter(|(_, id)| !scope.hidden.contains(id)).map(column));
            }
            SelectItem::TableWildcard(table) => {
                let source = scope.sources.iter().find(|s| s.alias == table.name);
                let source = source.ok_or_else(|| no_source(table, scope))?;
                items.extend(source.columns.iter().map(column));
            }
            SelectItem::Expr { expr, alias } => {
                let scalar = self.expr(expr, scope, calls)?;
                let name =
                    alias.as_ref().map_or_else(|| default_name(expr), |a| a.name.as_str().into());
                items.push((name, scalar));
            }
        }
        Ok(())
    }

    /// `GROUP BY` sees input columns first, and then names given in `SELECT`.
    fn group_expr(
        &mut self,
        expr: &Expr,
        scope: &Scope,
        items: &[(Arc<str>, Scalar)],
    ) -> Result<Scalar> {
        let result = self.expr(expr, scope, &mut Calls::none("GROUP BY"));
        if let (Err(error), ExprKind::Column { table: None, name }) = (&result, &expr.kind)
            && error.kind() == ErrorKind::Name
            && let Some((_, item)) = items.iter().find(|(n, _)| **n == name.name)
        {
            return Ok(item.clone());
        }
        result
    }

    /// `ORDER BY` sees names given in `SELECT` first, and then input columns.
    /// Rewrites an expression over input rows to one over groups.
    fn regroup(
        &mut self,
        expr: &mut Scalar,
        groups: &mut Vec<(ColId, Scalar)>,
        made: &[ColId],
        given: &[ColId],
        several: bool,
        span: Span,
    ) -> Result<()> {
        replace_groups(expr, groups);
        for id in expr.columns() {
            let grouped = groups.iter().any(|(g, _)| *g == id);
            if grouped || made.contains(&id) || !given.contains(&id) {
                continue;
            }
            // All columns of a table are fixed once its primary key is, so
            // grouping by the key allows every one of them.
            if several || !self.is_determined(id, groups) {
                let name = self.columns.label(id);
                let error = err!(Name, "column {name} is not in GROUP BY").at(span);
                return Err(error.hint(format!(
                    "a group can have many values of {name}; group by it too, or pick one with \
                     an aggregate such as max({name})"
                )));
            }
            groups.push((id, Scalar::Column(id)));
        }
        Ok(())
    }

    /// Lets every row take part once in each grouping set: joins it with the
    /// numbers of the sets, and makes the keys that a set leaves out `NULL`.
    /// Then one pass of plain grouping does them all. Also gives the groups
    /// that exist even without rows, for the sets without keys.
    fn expand(
        &mut self,
        plan: Logical,
        groups: &mut Vec<(ColId, Scalar)>,
        sets: &[Vec<usize>],
        set: ColId,
    ) -> (Logical, Vec<Vec<Value>>) {
        for (i, (_, expr)) in groups.iter_mut().enumerate() {
            let within = (0..sets.len()).filter(|n| sets[*n].contains(&i)).map(number);
            let within: Vec<_> = within.collect();
            if within.len() < sets.len() {
                let kept = Scalar::InList { expr: Box::new(Scalar::Column(set)), list: within };
                let otherwise = Box::new(Scalar::Const(Value::Null));
                *expr = Scalar::Case { branches: vec![(kept, std::mem::take(expr))], otherwise };
            }
        }
        // Keeps equal keys of different sets apart.
        groups.push((set, Scalar::Column(set)));
        let empty = (0..sets.len()).filter(|n| sets[*n].is_empty());
        let always = empty
            .map(|n| {
                let mut key = vec![Value::Null; groups.len()];
                key[groups.len() - 1] = Value::Integer(n as i64);
                key
            })
            .collect();
        let rows = (0..sets.len()).map(|n| vec![number(n)]).collect();
        let numbers = Logical::Values { columns: vec![set], rows };
        let (left, right) = (Box::new(plan), Box::new(numbers));
        (Logical::Join { kind: JoinType::Inner, left, right, on: Vec::new() }, always)
    }

    fn is_determined(&self, id: ColId, groups: &[(ColId, Scalar)]) -> bool {
        let Some(origin) = &self.columns.get(id).origin else { return false };
        let key = &origin.table.primary_key;
        let grouped = |part: &usize| {
            groups.iter().any(|(_, group)| {
                let Scalar::Column(group) = group else { return false };
                self.columns.get(*group).origin.as_ref().is_some_and(|other| {
                    other.instance == origin.instance && other.ordinal == *part
                })
            })
        };
        !key.is_empty() && key.iter().all(grouped)
    }

    // Tables.

    fn table_ref<'s>(
        &mut self,
        table: &TableRef,
        outer: Option<&Scope>,
    ) -> Result<(Logical, Scope<'s>)> {
        match table {
            TableRef::Table { name, alias } => {
                let alias = alias.as_ref().unwrap_or(name);
                let bound = self.named(name, alias)?;
                let source = Source { alias: alias.name.clone(), columns: bound.outputs };
                Ok((bound.plan, Scope { sources: vec![source], ..Scope::default() }))
            }
            TableRef::Derived { query, alias, columns, .. } => {
                let mut bound = self.bind_query(query, outer)?;
                bound.outputs = rename(bound.outputs, columns, alias)?;
                let bound = self.name_columns(bound, &alias.name);
                let source = Source { alias: alias.name.clone(), columns: bound.outputs };
                Ok((bound.plan, Scope { sources: vec![source], ..Scope::default() }))
            }
            TableRef::Function { name, args, counted, alias, columns } => {
                if name.name == "unnest" {
                    return self.unnest(name, args, *counted, (alias.as_ref(), columns), outer);
                }
                if *counted {
                    let error = err!(Unsupported, "only unnest() can count its rows");
                    return Err(error.at(name.span));
                }
                if name.name != "generate_series" {
                    let error = err!(Name, "there is no table function {name}").at(name.span);
                    return Err(error
                        .hint("there are generate_series(start, stop, step) and unnest(array)"));
                }
                if !(2..=3).contains(&args.len()) {
                    return Err(err!(Type, "{name} takes 2 or 3 numbers").at(name.span));
                }
                let scope = Scope { outer, ..Scope::default() };
                let mut bound = Vec::new();
                for arg in args {
                    let scalar = self.expr(arg, &scope, &mut Calls::none("FROM"))?;
                    bound.push(scalar);
                }
                // Such as generate_series('2024-01-01'::date, now(), '1 day').
                let is_time = |arg: &Scalar| {
                    matches!(arg.ty(&self.columns), Some(Type::Date | Type::Timestamp))
                };
                let (ty, step) = if bound.iter().any(is_time) {
                    if bound.len() == 2 {
                        let error = err!(Type, "{name} needs a step between times").at(name.span);
                        return Err(error.hint("such as INTERVAL '1 day'"));
                    }
                    (Type::Timestamp, Type::Interval)
                } else {
                    (Type::Integer, Type::Integer)
                };
                for (i, (scalar, arg)) in bound.iter_mut().zip(args).enumerate() {
                    let ty = if i == 2 { step } else { ty };
                    *scalar = self.coerce_at(std::mem::take(scalar), ty, arg.span)?;
                }
                let alias = alias.as_ref().unwrap_or(name);
                let label: Arc<str> = alias.name.as_str().into();
                let id = self.columns.add(label.clone(), Some(ty));
                let outputs = rename(vec![(label, id)], columns, alias)?;
                let plan = Logical::Series { column: id, args: bound };
                let bound = self.name_columns(BoundQuery { plan, outputs }, &alias.name);
                let source = Source { alias: alias.name.clone(), columns: bound.outputs };
                Ok((bound.plan, Scope { sources: vec![source], ..Scope::default() }))
            }
            TableRef::Join { kind, left, right, on } => self.join(*kind, left, right, on, outer),
        }
    }

    /// `unnest(array, …)`, which gives a row for each item.
    fn unnest<'s>(
        &mut self,
        name: &Ident,
        args: &[Expr],
        counted: bool,
        (alias, columns): (Option<&Ident>, &[Ident]),
        outer: Option<&Scope>,
    ) -> Result<(Logical, Scope<'s>)> {
        if args.is_empty() {
            return Err(err!(Type, "unnest() takes an array").at(name.span));
        }
        let scope = Scope { outer, ..Scope::default() };
        let alias = alias.unwrap_or(name);
        let mut arrays = Vec::new();
        let mut outputs = Vec::new();
        for arg in args {
            let scalar = self.expr(arg, &scope, &mut Calls::none("FROM"))?;
            let mut array = [(scalar, Arg::List, arg.span)];
            self.unify_items("unnest", &mut array)?;
            let [(array, ..)] = array;
            let ty = match array.ty(&self.columns) {
                Some(Type::Array(of)) => Some(of.ty()),
                _ => None,
            };
            let label: Arc<str> = if args.len() == 1 { &*alias.name } else { "unnest" }.into();
            outputs.push((label.clone(), self.columns.add(label, ty)));
            arrays.push(array);
        }
        if counted {
            let id = self.columns.add("ordinality", Some(Type::Integer));
            outputs.push(("ordinality".into(), id));
        }
        let ids = outputs.iter().map(|(_, id)| *id).collect();
        let outputs = rename(outputs, columns, alias)?;
        let plan = Logical::Unnest { columns: ids, args: arrays };
        let bound = self.name_columns(BoundQuery { plan, outputs }, &alias.name);
        let source = Source { alias: alias.name.clone(), columns: bound.outputs };
        Ok((bound.plan, Scope { sources: vec![source], ..Scope::default() }))
    }

    /// Gives the arrays and the items of a call one type.
    fn unify_items(&self, name: &str, args: &mut [(Scalar, Arg, Span)]) -> Result<()> {
        let mut shared = None;
        let mut any_text = false;
        for (arg, kind, span) in args.iter() {
            let ty = match (kind, arg.ty(&self.columns)) {
                (_, None) => continue,
                (Arg::Item, Some(Type::Array(_))) => return Err(func::nested().at(*span)),
                (_, Some(Type::Text)) if matches!(arg, Scalar::Const(_)) => {
                    any_text |= *kind == Arg::Item;
                    continue;
                }
                (Arg::Item, Some(ty)) | (Arg::List, Some(ty)) if *kind == Arg::Item => ty,
                (Arg::List, Some(Type::Array(of))) => of.ty(),
                (Arg::List, Some(ty)) => {
                    return Err(err!(Type, "{name}() needs an array, not {ty}").at(*span));
                }
                _ => continue,
            };
            shared = unify(shared, Some(ty)).map_err(|e| e.at(*span))?;
        }
        let is_const = |(arg, ..): &(Scalar, Arg, Span)| arg.ty(&self.columns).is_some();
        if shared.is_none() && !any_text && !args.iter().any(is_const) {
            return Ok(());
        }
        let item = shared.unwrap_or(Type::Text);
        for (arg, kind, span) in args {
            let ty = match kind {
                Arg::Item => item,
                Arg::List => item.array().ok_or_else(func::nested)?,
                _ => continue,
            };
            *arg = self.coerce_at(std::mem::take(arg), ty, *span)?;
        }
        Ok(())
    }

    /// A function that takes arrays, or makes one.
    fn call_with_arrays(
        &self,
        function: Function,
        name: &str,
        mut args: Vec<(Scalar, Arg, Span)>,
    ) -> Result<Scalar> {
        self.unify_items(name, &mut args)?;
        let args: Vec<_> = args.into_iter().map(|(arg, ..)| arg).collect();
        let mut args = args;
        if let (Function::ArrayAppend, [list, item]) | (Function::ArrayPrepend, [item, list]) =
            (function, &mut args[..])
            && let Some(ty) = list.ty(&self.columns).or_else(|| item.ty(&self.columns)?.array())
            && let Type::Array(of) = ty
        {
            // An array that is NULL counts as empty here, as in PostgreSQL.
            let empty = Scalar::Const(Array::value(of, Vec::new()));
            *list = Scalar::Call(Function::Coalesce, vec![std::mem::take(list), empty]);
        }
        let known = |arg: &Scalar| matches!(arg, Scalar::Const(value) if !value.is_null());
        if function == Function::ArrayOf && !args.iter().any(known) {
            // Without this, an array with nothing but NULL would not know its type.
            let ty = args.iter().find_map(|arg| arg.ty(&self.columns)).unwrap_or(Type::Text);
            let ty = ty.array().ok_or_else(func::nested)?;
            return Ok(Scalar::Cast(Box::new(Scalar::Call(function, args)), ty));
        }
        Ok(Scalar::Call(function, args))
    }

    /// `||` between two arrays, or an array and an item.
    fn join_arrays(
        &self,
        left: Scalar,
        right: Scalar,
        plain: [bool; 2],
        span: Span,
    ) -> Result<Scalar> {
        let is_list = |arg: &Scalar, plain| match arg.ty(&self.columns) {
            Some(Type::Array(_)) | None => true,
            Some(Type::Text) => plain,
            _ => false,
        };
        let (function, kinds) = match (is_list(&left, plain[0]), is_list(&right, plain[1])) {
            (true, true) => (Function::ArrayCat, [Arg::List, Arg::List]),
            (true, false) => (Function::ArrayAppend, [Arg::List, Arg::Item]),
            _ => (Function::ArrayPrepend, [Arg::Item, Arg::List]),
        };
        let [a, b] = kinds;
        self.call_with_arrays(function, "||", vec![(left, a, span), (right, b, span)])
    }

    /// `value op ANY (array)`, or `ALL`.
    fn in_array(
        &self,
        (op, all): (BinaryOp, bool),
        value: (Scalar, Span),
        array: (Scalar, Span),
    ) -> Result<Scalar> {
        let mut args = [(array.0, Arg::List, array.1), (value.0, Arg::Item, value.1)];
        self.unify_items(if all { "ALL" } else { "ANY" }, &mut args)?;
        let [(array, ..), (value, ..)] = args;
        let varies = |part: &Scalar| {
            !matches!(part, Scalar::Const(_) | Scalar::Cast(..))
                && !matches!(part, Scalar::Call(function, _) if function.is_pure())
        };
        let written = matches!(array, Scalar::Call(Function::ArrayOf, _));
        if !written && array.any(&varies) {
            let has = Scalar::Call(Function::ArrayHas, vec![array, value]);
            return match (op, all) {
                (BinaryOp::Eq, false) => Ok(has),
                (BinaryOp::NotEq, true) => Ok(has.negated()),
                _ => Err(err!(Unsupported, "an array that varies can only be = ANY or <> ALL")
                    .hint("write ANY (SELECT * FROM unnest(array))")),
            };
        }
        let items: Vec<Scalar> = match array {
            Scalar::Call(Function::ArrayOf, items) => items,
            array => match array.eval(&[], &NoEnv)? {
                Value::Array(array) => array.items.iter().cloned().map(Scalar::Const).collect(),
                _ => return Ok(Scalar::Const(Value::Null)),
            },
        };
        if items.is_empty() {
            return Ok(Scalar::Const(Value::Boolean(all)));
        }
        if op == if all { BinaryOp::NotEq } else { BinaryOp::Eq } {
            let found = Scalar::InList { expr: Box::new(value), list: items };
            return Ok(if all { found.negated() } else { found });
        }
        let join = if all { BinaryOp::And } else { BinaryOp::Or };
        let each = items.into_iter().map(|item| Scalar::binary(op, value.clone(), item));
        Ok(each.reduce(|a, b| Scalar::binary(join, a, b)).expect("there is one"))
    }

    /// Turns the result of a query into a table with a name. Plans show its
    /// columns with that name.
    fn name_columns(&mut self, bound: BoundQuery, table: &str) -> BoundQuery {
        let BoundQuery { mut plan, mut outputs } = bound;
        // A column that was selected twice is two columns from here on. They
        // are equal, but a grouping set can hold one and not the other.
        let mut exprs: Vec<(ColId, Scalar)> = Vec::with_capacity(outputs.len());
        let mut repeats = false;
        for (_, id) in &mut outputs {
            let source = *id;
            if exprs.iter().any(|(other, _)| *other == source) {
                *id = self.columns.list.len() as ColId;
                self.columns.list.push(self.columns.get(source).clone());
                repeats = true;
            }
            exprs.push((*id, Scalar::Column(source)));
        }
        if repeats {
            plan = Logical::Project { input: Box::new(plan), exprs };
        }
        for (name, id) in &outputs {
            let info = &mut self.columns.list[*id as usize];
            if info.table.is_none() {
                info.name.clone_from(name);
                info.table = Some(table.into());
            }
        }
        BoundQuery { plan, outputs }
    }

    fn join<'s>(
        &mut self,
        kind: JoinKind,
        left: &TableRef,
        right: &TableRef,
        on: &JoinOn,
        outer: Option<&Scope>,
    ) -> Result<(Logical, Scope<'s>)> {
        let (left, left_scope) = self.table_ref(left, outer)?;
        let sees =
            matches!(right, TableRef::Derived { lateral: true, .. } | TableRef::Function { .. });
        let (right, right_scope) = if sees {
            let before = Scope { outer, ..left_scope.clone() };
            self.table_ref(right, Some(&before))?
        } else {
            self.table_ref(right, outer)?
        };
        let given = left.columns();
        let lateral = sees && right.free_columns().iter().any(|id| given.contains(id));
        if lateral && !matches!(kind, JoinKind::Inner | JoinKind::Left) {
            let alias = &right_scope.sources[0].alias;
            let error = err!(Unsupported, "{alias} uses rows that this join may leave out");
            return Err(error.hint("a lateral query needs an INNER or LEFT JOIN"));
        }
        let mut scope = both(&left_scope, &right_scope)?;

        let mut merged = Vec::new();
        let shared;
        let on = match on {
            JoinOn::Natural => {
                shared = JoinOn::Using(shared_names(&left_scope, &right_scope));
                &shared
            }
            other => other,
        };
        let on = match on {
            JoinOn::Natural => unreachable!("it was just replaced"),
            JoinOn::Nothing => Vec::new(),
            JoinOn::Expr(expr) => {
                let scope = Scope { outer, ..scope.clone() };
                vec![self.condition(expr, &scope, &mut Calls::none("ON"))?]
            }
            JoinOn::Using(names) => {
                let mut on = Vec::new();
                for name in names {
                    let l = Scalar::Column(lookup(&left_scope, None, name)?);
                    let r = Scalar::Column(lookup(&right_scope, None, name)?);
                    let equal = self.compare(BinaryOp::Eq, l.clone(), r.clone());
                    on.push(equal.map_err(|e| e.at(name.span))?);
                    // The column of the side that is never missing speaks for
                    // both. In a full join there is no such side.
                    let (Scalar::Column(l_id), Scalar::Column(r_id)) = (&l, &r) else {
                        unreachable!("both were just made")
                    };
                    match kind {
                        JoinKind::Inner | JoinKind::Left => scope.hidden.push(*r_id),
                        JoinKind::Right => scope.hidden.push(*l_id),
                        JoinKind::Full => {
                            scope.hidden.extend([*l_id, *r_id]);
                            let ty = unify(l.ty(&self.columns), r.ty(&self.columns))?;
                            let id = self.columns.add(&*name.name, ty);
                            merged.push((id, Scalar::Call(Function::Coalesce, vec![l, r])));
                            scope.merged.push((name.name.as_str().into(), id));
                        }
                    }
                }
                on
            }
        };
        if lateral {
            let columns = right.columns();
            let outer = kind == JoinKind::Left;
            return Ok((Logical::lateral(left, right.filter(on), columns, outer), scope));
        }
        let (kind, left, right) = match kind {
            JoinKind::Inner => (JoinType::Inner, left, right),
            JoinKind::Left => (JoinType::Left, left, right),
            JoinKind::Right => (JoinType::Left, right, left),
            JoinKind::Full => (JoinType::Full, left, right),
        };
        let mut plan = Logical::Join { kind, left: Box::new(left), right: Box::new(right), on };
        if !merged.is_empty() {
            let mut exprs: Vec<_> =
                plan.columns().into_iter().map(|id| (id, Scalar::Column(id))).collect();
            exprs.extend(merged);
            plan = Logical::Project { input: Box::new(plan), exprs };
        }
        Ok((plan, scope))
    }

    /// A common table expression, a table, a view or a system table.
    fn named(&mut self, name: &Ident, alias: &Ident) -> Result<BoundQuery> {
        if let Some(at) = self.ctes.iter().rposition(|c| c.name == name.name) {
            return self.cte(at, alias);
        }
        if let Some(view) = self.catalog.views.get(&name.name) {
            if self.views.contains(&view.name) {
                return Err(err!(Name, "view {name} refers to itself").at(name.span));
            }
            // A view must not see the names of the query that uses it.
            let hidden = std::mem::take(&mut self.ctes);
            self.views.push(view.name.clone());
            let bound = self.bind_query(&view.query, None);
            self.views.pop();
            self.ctes = hidden;
            let bound = bound.map_err(|error| {
                // The error points into the text of the view, not of the query.
                err!(Name, "view {name} no longer works: {}", error.message()).at(name.span)
            })?;
            let outputs = rename(bound.outputs, &view.columns, alias)?;
            return Ok(self.name_columns(BoundQuery { plan: bound.plan, outputs }, &alias.name));
        }
        if let Some(bound) = self.system_table(&name.name)? {
            return Ok(bound);
        }
        let table = self.catalog.table(name)?.clone();
        Ok(self.scan(&table, &alias.name, false).0)
    }

    /// Reads a whole table. Later rules drop the columns that nobody needs.
    pub fn scan(
        &mut self,
        table: &Arc<Table>,
        alias: &str,
        with_rowid: bool,
    ) -> (BoundQuery, Option<ColId>) {
        let instance = self.columns.new_instance();
        let label: Arc<str> = alias.into();
        let mut outputs = Vec::with_capacity(table.columns.len());
        for (ordinal, column) in table.columns.iter().enumerate() {
            let id = self.columns.push(ColumnInfo {
                name: column.name.clone(),
                table: Some(label.clone()),
                ty: Some(column.ty),
                origin: Some(Origin { table: table.clone(), ordinal, instance }),
            });
            outputs.push((column.name.clone(), id));
        }
        let rowid = with_rowid.then(|| self.columns.add("rowid", Some(Type::Integer)));
        let mut columns: Vec<_> = outputs.iter().enumerate().map(|(i, (_, id))| (i, *id)).collect();
        // Nobody can ask for these by name. A rule finds uses for them.
        for ordinal in table.computed_in_use() {
            let column = table.at(ordinal);
            let id = self.columns.push(ColumnInfo {
                name: column.name.clone(),
                table: Some(label.clone()),
                ty: Some(column.ty),
                origin: Some(Origin { table: table.clone(), ordinal, instance }),
            });
            columns.push((ordinal, id));
        }
        let plan = Logical::Scan { table: table.clone(), alias: alias.into(), columns, rowid };
        (BoundQuery { plan, outputs }, rowid)
    }

    fn cte(&mut self, at: usize, alias: &Ident) -> Result<BoundQuery> {
        let binding = self.ctes[at].clone();
        // The query sees only what was defined before it.
        let later = self.ctes.split_off(at);
        let bound = match binding.kind {
            CteKind::Working { id, columns } => {
                let outputs: Vec<_> = columns
                    .into_iter()
                    .map(|(name, ty)| (name.clone(), self.columns.add(name, ty)))
                    .collect();
                let columns = outputs.iter().map(|(_, id)| *id).collect();
                let plan = Logical::Working { id, name: binding.name, columns };
                Ok(BoundQuery { plan, outputs })
            }
            CteKind::Query { cte, recursive: true } if mentions(&cte.query, &cte.name.name) => {
                self.recursive(&cte)
            }
            CteKind::Query { cte, .. } => self.bind_query(&cte.query, None).and_then(|bound| {
                let outputs = rename(bound.outputs, &cte.columns, &cte.name)?;
                Ok(BoundQuery { plan: bound.plan, outputs })
            }),
        };
        self.ctes.extend(later);
        Ok(self.name_columns(bound?, &alias.name))
    }

    fn recursive(&mut self, cte: &Cte) -> Result<BoundQuery> {
        let shape = || {
            err!(Unsupported, "a recursive query must be: first rows UNION [ALL] next rows")
                .at(cte.name.span)
        };
        let query = &cte.query;
        let SetExpr::Operation { op: SetOp::Union, all, left, right } = &query.body else {
            return Err(shape());
        };
        if !query.with.is_empty()
            || !query.order_by.is_empty()
            || query.limit.is_some()
            || query.offset.is_some()
        {
            return Err(shape().hint("put ORDER BY and LIMIT in the query that uses it"));
        }
        let base = self.set_expr(left, None)?;
        let names = rename(base.outputs.clone(), &cte.columns, &cte.name)?;
        let columns: Vec<_> =
            names.iter().map(|(name, id)| (name.clone(), self.columns.get(*id).ty)).collect();
        self.next_working += 1;
        let id = self.next_working;
        let kind = CteKind::Working { id, columns: columns.clone() };
        self.ctes.push(CteBinding { name: cte.name.name.clone(), kind });
        let step = self.set_expr(right, None);
        self.ctes.pop();
        let step = step?;
        if step.outputs.len() != columns.len() {
            return Err(err!(
                Type,
                "both sides of the recursive query {} need as many columns",
                cte.name
            )
            .at(cte.name.span));
        }
        let types: Vec<_> = columns.iter().map(|(_, ty)| *ty).collect();
        for ((name, ty), (_, step)) in columns.iter().zip(&step.outputs) {
            let next = self.columns.get(*step).ty;
            if next.is_some() && unify(*ty, next).ok() != Some(*ty) {
                let shown = |ty: Option<Type>| ty.map_or("NULL", Type::name);
                return Err(err!(
                    Type,
                    "column {name} of {} starts as {} and becomes {}",
                    cte.name,
                    shown(*ty),
                    shown(next)
                )
                .at(cte.name.span)
                .hint("CAST the column in the first rows"));
            }
        }
        let step = self.convert(step.plan, &step.outputs, &types)?;
        let outputs: Vec<_> = columns
            .into_iter()
            .map(|(name, ty)| (name.clone(), self.columns.add(name.clone(), ty)))
            .collect();
        let base_ids = base.outputs.iter().map(|(_, id)| *id).collect();
        let plan = Logical::Recursive {
            id,
            columns: outputs.iter().map(|(_, id)| *id).collect(),
            base: (Box::new(base.plan), base_ids),
            step: (Box::new(step.0), step.1),
            all: *all,
        };
        Ok(BoundQuery { plan, outputs })
    }

    /// Tables about the database itself, made up on the spot.
    fn system_table(&mut self, name: &str) -> Result<Option<BoundQuery>> {
        use Type::{Boolean, Integer, Text};
        let int = |n: usize| Value::Integer(n as i64);
        let tables = self.catalog.tables.values();
        let (names, rows): (&[(&str, Type)], Vec<Vec<Value>>) = match name {
            "quarry_tables" => (
                &[
                    ("name", Text),
                    ("kind", Text),
                    ("columns", Integer),
                    ("root_page", Integer),
                    ("sql", Text),
                ],
                tables
                    .map(|t| {
                        vec![
                            Value::text(&*t.name),
                            "table".into(),
                            int(t.columns.len()),
                            int(t.root as usize),
                            Value::text(t.to_sql()),
                        ]
                    })
                    .chain(self.catalog.views.values().map(|v| {
                        let (name, sql) =
                            (Value::text(&*v.name), Value::text(v.definition().to_string()));
                        vec![name, "view".into(), Value::Null, Value::Null, sql]
                    }))
                    .collect(),
            ),
            "quarry_columns" => (
                &[
                    ("table_name", Text),
                    ("position", Integer),
                    ("name", Text),
                    ("type", Text),
                    ("not_null", Boolean),
                    ("primary_key", Boolean),
                ],
                tables
                    .flat_map(|t| {
                        t.columns.iter().enumerate().map(|(i, c)| {
                            vec![
                                Value::text(&*t.name),
                                int(i + 1),
                                Value::text(&*c.name),
                                c.ty.name().into(),
                                c.not_null.into(),
                                t.primary_key.contains(&i).into(),
                            ]
                        })
                    })
                    .collect(),
            ),
            "quarry_triggers" => (
                &[("name", Text), ("table_name", Text), ("sql", Text)],
                tables
                    .flat_map(|t| {
                        t.triggers.iter().map(|trigger| {
                            let sql = ast::Statement::CreateTrigger((**trigger).clone());
                            let name = Value::text(&*trigger.name.name);
                            vec![name, Value::text(&*t.name), Value::text(sql.to_string())]
                        })
                    })
                    .collect(),
            ),
            "quarry_indexes" => (
                &[
                    ("name", Text),
                    ("table_name", Text),
                    ("columns", Text),
                    ("condition", Text),
                    ("is_unique", Boolean),
                    ("root_page", Integer),
                ],
                tables
                    .flat_map(|t| {
                        t.indexes.iter().map(|i| {
                            vec![
                                Value::text(&*i.name),
                                Value::text(&*t.name),
                                Value::text(i.shown_columns(t)),
                                match &i.filter {
                                    Some(filter) => Value::text(filter.expr.to_string()),
                                    None => Value::Null,
                                },
                                i.unique.into(),
                                int(i.root as usize),
                            ]
                        })
                    })
                    .collect(),
            ),
            _ => {
                let views = if postgres::wants_views(name) { self.view_columns() } else { vec![] };
                match postgres::table(name, self.catalog, &views) {
                    Some(table) => table,
                    None => return Ok(None),
                }
            }
        };
        let outputs: Vec<_> = names
            .iter()
            .map(|(name, ty)| (Arc::from(*name), self.columns.add(*name, Some(*ty))))
            .collect();
        let columns = outputs.iter().map(|(_, id)| *id).collect();
        let rows = rows.into_iter().map(|r| r.into_iter().map(Scalar::Const).collect()).collect();
        Ok(Some(BoundQuery { plan: Logical::Values { columns, rows }, outputs }))
    }

    /// The columns of each view that still works.
    fn view_columns(&self) -> Vec<(String, postgres::ViewColumns)> {
        let mut found = Vec::new();
        for name in self.catalog.views.keys().filter(|name| !self.views.contains(name)) {
            let mut binder = Binder::new(self.catalog, &[]);
            binder.views.clone_from(&self.views);
            let ident = Ident::new(name.as_str());
            if let Ok(bound) = binder.named(&ident, &ident) {
                let typed = |(name, id): (Arc<str>, ColId)| (name, binder.columns.get(id).ty);
                found.push((name.clone(), bound.outputs.into_iter().map(typed).collect()));
            }
        }
        found
    }

    // Changes to tables.

    /// The rows that `UPDATE` changes, with [`target`](Self::target).
    pub fn change(
        &mut self,
        table: &Arc<Table>,
        update: &Update,
    ) -> Result<(BoundQuery, Vec<usize>)> {
        let Update { alias, set, from, filter, .. } = update;
        self.target(table, alias.as_ref(), from.as_ref(), filter.as_ref(), set)
    }

    /// The rows that `DELETE` removes.
    pub fn removal(
        &mut self,
        table: &Arc<Table>,
        delete: &Delete,
    ) -> Result<(BoundQuery, Vec<usize>)> {
        let Delete { alias, using, filter, .. } = delete;
        self.target(table, alias.as_ref(), using.as_ref(), filter.as_ref(), &[])
    }

    /// The rows that `UPDATE` or `DELETE` touches: the row id, all columns as
    /// they are, and the new values.
    fn target(
        &mut self,
        table: &Arc<Table>,
        alias: Option<&Ident>,
        from: Option<&TableRef>,
        filter: Option<&Expr>,
        set: &[(Ident, Expr)],
    ) -> Result<(BoundQuery, Vec<usize>)> {
        let alias = alias.map_or(&table.name, |a| &a.name).clone();
        let (BoundQuery { mut plan, outputs }, rowid) = self.scan(table, &alias, true);
        let mut scope =
            Scope { sources: vec![Source { alias, columns: outputs.clone() }], ..Scope::default() };
        if let Some(from) = from {
            let (others, other_scope) = self.table_ref(from, None)?;
            scope = both(&scope, &other_scope)?;
            let (left, right) = (Box::new(plan), Box::new(others));
            plan = Logical::Join { kind: JoinType::Inner, left, right, on: Vec::new() };
        }
        if let Some(filter) = filter {
            plan = plan.filter(vec![self.condition(filter, &scope, &mut Calls::none("WHERE"))?]);
        }
        let rowid = rowid.expect("the scan was asked for it");
        let mut exprs = vec![(rowid, Scalar::Column(rowid))];
        exprs.extend(outputs.iter().map(|(_, id)| (*id, Scalar::Column(*id))));
        let mut targets = Vec::new();
        for (name, expr) in set {
            let column = table.column(name)?;
            if targets.contains(&column) {
                return Err(err!(Name, "column {name} is set twice").at(name.span));
            }
            targets.push(column);
            let expr = &*or_default(expr, table, column);
            let scalar = self.expr(expr, &scope, &mut Calls::none("SET"))?;
            let column = writable(table, column, name)?;
            let scalar = self.assign(scalar, column, expr.span)?;
            exprs.push((self.columns.add(&*name.name, Some(column.ty)), scalar));
        }
        let named = exprs.iter().map(|(id, _)| (self.columns.get(*id).name.clone(), *id));
        let outputs = named.collect();
        let plan = Logical::Project { input: Box::new(plan), exprs };
        Ok((BoundQuery { plan, outputs }, targets))
    }

    /// What `MERGE` has to do: for each row the id and the columns of its match,
    /// the number of the case that fits, and the values for each case.
    pub fn merge(&mut self, table: &Arc<Table>, merge: &Merge) -> Result<(BoundQuery, Vec<Case>)> {
        let alias = merge.alias.as_ref().map_or(&table.name, |a| &a.name).clone();
        let (BoundQuery { plan: right, outputs }, rowid) = self.scan(table, &alias, true);
        let rowid = rowid.expect("the scan was asked for it");
        let own =
            Scope { sources: vec![Source { alias, columns: outputs.clone() }], ..Scope::default() };
        let (left, others) = self.table_ref(&merge.source, None)?;
        let all = both(&own, &others)?;
        let on = vec![self.condition(&merge.on, &all, &mut Calls::none("ON"))?];
        let (left, right) = (Box::new(left), Box::new(right));
        let joined = Logical::Join { kind: JoinType::Left, left, right, on };

        let missing = || Scalar::IsNull(Box::new(Scalar::Column(rowid)));
        let number = |i: usize| Scalar::Const(Value::Integer(i as i64));
        let mut fits = Vec::new();
        for (i, case) in merge.cases.iter().enumerate() {
            let scope = if case.matched { &all } else { &others };
            let mut test = if case.matched { missing().negated() } else { missing() };
            if let Some(filter) = &case.filter {
                let filter = self.condition(filter, scope, &mut Calls::none("WHEN"))?;
                test = Scalar::binary(BinaryOp::And, test, filter);
            }
            fits.push((test, number(i)));
        }
        let chosen = self.columns.add("case", Some(Type::Integer));
        let nothing = || Box::new(Scalar::Const(Value::Null));
        let columns = joined.columns();
        let mut exprs: Vec<_> = columns.iter().map(|id| (*id, Scalar::Column(*id))).collect();
        exprs.push((chosen, Scalar::Case { branches: fits, otherwise: nothing() }));
        let plan = Logical::Project { input: Box::new(joined), exprs };

        let mut exprs = vec![(rowid, Scalar::Column(rowid))];
        exprs.extend(outputs.iter().map(|(_, id)| (*id, Scalar::Column(*id))));
        exprs.push((chosen, Scalar::Column(chosen)));
        let mut cases = Vec::new();
        for (i, case) in merge.cases.iter().enumerate() {
            let mut values: Vec<(Ident, Expr)> = Vec::new();
            let action = match &case.action {
                MergeAction::Nothing => Action::Nothing,
                MergeAction::Delete => Action::Delete,
                MergeAction::Update(set) => {
                    values.clone_from(set);
                    Action::Update
                }
                MergeAction::Insert { columns, values: given } => {
                    let targets = insert_targets(table, columns)?;
                    if targets.len() != given.len() {
                        let (found, wanted) = (given.len(), targets.len());
                        let name = &table.name;
                        fail!(Type, "table {name} expects {wanted} values here, not {found}");
                    }
                    let names = targets.iter().map(|&at| Ident::new(&*table.columns[at].name));
                    values.extend(names.zip(given.iter().cloned()));
                    Action::Insert
                }
            };
            let scope = if case.matched { &all } else { &others };
            let start = exprs.len();
            let mut targets = Vec::new();
            for (name, expr) in &values {
                let at = table.column(name)?;
                if targets.contains(&at) {
                    return Err(err!(Name, "column {name} is set twice").at(name.span));
                }
                targets.push(at);
                let expr = &*or_default(expr, table, at);
                let scalar = self.expr(expr, scope, &mut Calls::none("MERGE"))?;
                let column = writable(table, at, name)?;
                let scalar = self.assign(scalar, column, expr.span)?;
                // What belongs to another case may fail for this row.
                let is_it = Scalar::binary(BinaryOp::Eq, Scalar::Column(chosen), number(i));
                let branches = vec![(is_it, scalar)];
                let scalar = Scalar::Case { branches, otherwise: nothing() };
                exprs.push((self.columns.add(&*name.name, Some(column.ty)), scalar));
            }
            cases.push(Case { action, targets, start });
        }
        let named = exprs.iter().map(|(id, _)| (self.columns.get(*id).name.clone(), *id));
        let outputs = named.collect();
        Ok((BoundQuery { plan: Logical::Project { input: Box::new(plan), exprs }, outputs }, cases))
    }

    /// The rows that `INSERT` adds, with the types of the columns they go to.
    pub fn insert_source(
        &mut self,
        table: &Table,
        targets: &[usize],
        query: &Query,
    ) -> Result<BoundQuery> {
        let filled = with_defaults(query, table, targets);
        let query = filled.as_ref().unwrap_or(query);
        let source = match &query.body {
            SetExpr::Values(rows) if query.order_by.is_empty() && query.limit.is_none() => {
                &rows[..]
            }
            _ => &[],
        };
        self.inserts = !source.is_empty();
        let bound = self.query(query);
        self.inserts = false;
        let BoundQuery { plan, outputs } = bound?;
        if outputs.len() != targets.len() {
            let (found, wanted) = (outputs.len(), targets.len());
            fail!(Type, "table {} expects {wanted} values here, not {found}", table.name);
        }
        // Convert literals inside VALUES, so that a wrong one is found early
        // and a text can stand for a date.
        let mut fitted = false;
        let (plan, outputs) = match plan {
            Logical::Values { mut rows, columns } => {
                fitted = true;
                for (y, row) in rows.iter_mut().enumerate() {
                    for (x, (scalar, &column)) in row.iter_mut().zip(targets).enumerate() {
                        let span = source.get(y).map_or(Span::default(), |row| row[x].span);
                        let column = &table.columns[column];
                        let expr = std::mem::take(scalar);
                        *scalar = self.assign(expr, column, span)?;
                    }
                }
                for (id, &column) in columns.iter().zip(targets) {
                    self.columns.list[*id as usize].ty = Some(table.columns[column].ty);
                }
                (Logical::Values { rows, columns }, outputs)
            }
            plan => (plan, outputs),
        };
        let mut exprs = Vec::new();
        for ((_, id), &column) in outputs.iter().zip(targets) {
            let column = &table.columns[column];
            let mut expr = Scalar::Column(*id);
            if !fitted {
                expr = self.assign(expr, column, Span::default())?;
            }
            exprs.push((self.columns.add(column.name.clone(), Some(column.ty)), expr));
        }
        let outputs = exprs.iter().map(|(id, _)| (self.columns.get(*id).name.clone(), *id));
        let outputs = outputs.collect();
        Ok(BoundQuery { plan: Logical::Project { input: Box::new(plan), exprs }, outputs })
    }

    /// Fits a value to the column that it will be stored in.
    pub fn assign(&mut self, mut expr: Scalar, column: &Column, span: Span) -> Result<Scalar> {
        let Column { name, ty, .. } = column;
        let found = expr.ty(&self.columns);
        let loses = [(Type::Real, Type::Decimal), (Type::Timestamp, Type::Date)];
        if found.is_some_and(|found| loses.contains(&(found, *ty))) {
            expr = Scalar::Cast(Box::new(expr), *ty);
        }
        let expr = coerce(expr, *ty, &self.columns).map_err(|error| {
            let found = found.map_or("NULL", Type::name);
            let hint = error.hint_text().map(String::from);
            let error =
                err!(Type, "column {name} has type {ty}, but the value is {found}").at(span);
            match hint {
                Some(hint) => error.hint(hint),
                None if found == "REAL" || found == "NUMERIC" => {
                    error.hint("round it with CAST(… AS INTEGER)")
                }
                None => error,
            }
        })?;
        Ok(match column.size {
            // Rounds to the decimal places of the column.
            Some(size) if let Scalar::Const(Value::Decimal(number)) = expr => {
                Scalar::Const(func::fit(number, size).map_err(|error| error.at(span))?)
            }
            Some((digits, scale)) if !matches!(expr, Scalar::Const(Value::Null)) => {
                let limits = [digits, scale].map(|n| Scalar::Const(Value::Integer(n)));
                Scalar::Call(Function::Numeric, std::iter::once(expr).chain(limits).collect())
            }
            _ => expr,
        })
    }

    /// Expressions over one row of a table, resolved to positions: first the
    /// table's columns, then those of `extra`, for `ON CONFLICT` and `CHECK`.
    pub fn row_exprs(
        &mut self,
        table: &Arc<Table>,
        extra: Option<&str>,
        exprs: &[(&Expr, Goal)],
        place: &'static str,
    ) -> Result<Vec<Scalar>> {
        let mut sources = Vec::new();
        let mut ids = Vec::new();
        for alias in std::iter::once(table.name.as_str()).chain(extra) {
            let (bound, _) = self.scan(table, alias, false);
            ids.extend(bound.outputs.iter().map(|(_, id)| *id));
            sources.push(Source { alias: alias.into(), columns: bound.outputs });
        }
        let mut scope = Scope { sources, ..Scope::default() };
        if let Some(extra) = scope.sources.get(1) {
            // A bare name means the row in the table.
            scope.hidden = extra.columns.iter().map(|(_, id)| *id).collect();
        }
        let mut bound = Vec::new();
        for (expr, goal) in exprs {
            let mut scalar = self.expr(expr, &scope, &mut Calls::none(place))?;
            if scalar.has_subquery() {
                return Err(err!(Unsupported, "{place} cannot contain a subquery").at(expr.span));
            }
            scalar = match goal {
                Goal::Condition => self.coerce_at(scalar, Type::Boolean, expr.span)?,
                Goal::Store(column) => self.assign(scalar, column, expr.span)?,
            };
            scalar.substitute(&|id| ids.iter().position(|i| *i == id).map(Scalar::Slot));
            bound.push(scalar);
        }
        Ok(bound)
    }

    /// `RETURNING`: expressions over a row of the table.
    pub fn returning(
        &mut self,
        table: &Arc<Table>,
        alias: Option<&Ident>,
        items: &[SelectItem],
    ) -> Result<Vec<(Arc<str>, Scalar)>> {
        let alias = alias.map_or(table.name.as_str(), |a| &a.name);
        let (bound, _) = self.scan(table, alias, false);
        let ids: Vec<_> = bound.outputs.iter().map(|(_, id)| *id).collect();
        let source = Source { alias: alias.into(), columns: bound.outputs };
        let scope = Scope { sources: vec![source], ..Scope::default() };
        let mut bound = Vec::new();
        for item in items {
            self.select_item(item, &scope, &mut Calls::none("RETURNING"), &mut bound)?;
        }
        for (_, scalar) in &mut bound {
            if scalar.has_subquery() {
                fail!(Unsupported, "RETURNING cannot contain a subquery");
            }
            scalar.substitute(&|id| ids.iter().position(|i| *i == id).map(Scalar::Slot));
        }
        Ok(bound)
    }

    // Expressions.

    fn condition(&mut self, expr: &Expr, scope: &Scope, calls: &mut Calls) -> Result<Scalar> {
        let scalar = self.expr(expr, scope, calls)?;
        self.columns.want(&scalar, Type::Boolean);
        match scalar.ty(&self.columns) {
            None | Some(Type::Boolean) => Ok(scalar),
            Some(ty) => {
                Err(err!(Type, "a condition must be true or false, not {ty}").at(expr.span))
            }
        }
    }

    fn coerce_at(&self, expr: Scalar, ty: Type, span: Span) -> Result<Scalar> {
        coerce(expr, ty, &self.columns).map_err(|e| e.at(span))
    }

    fn compare(&self, op: BinaryOp, left: Scalar, right: Scalar) -> Result<Scalar> {
        let (left, right) = self.same_type(left, right)?;
        Ok(Scalar::binary(op, left, right))
    }

    fn same_type(&self, left: Scalar, right: Scalar) -> Result<(Scalar, Scalar)> {
        let (l, r) = (left.ty(&self.columns), right.ty(&self.columns));
        // A quoted text can stand for a date or a number: day > '2024-01-01'.
        if let Some(ty) = l.filter(|ty| *ty != Type::Text)
            && matches!(right, Scalar::Const(Value::Text(_)))
        {
            return Ok((left, coerce(right, ty, &self.columns)?));
        }
        if let Some(ty) = r.filter(|ty| *ty != Type::Text)
            && matches!(left, Scalar::Const(Value::Text(_)))
        {
            return Ok((coerce(left, ty, &self.columns)?, right));
        }
        match unify(l, r)? {
            Some(ty) => Ok((coerce(left, ty, &self.columns)?, coerce(right, ty, &self.columns)?)),
            None => Ok((left, right)),
        }
    }

    /// The one type for all of these. A quoted text can stand for a date here
    /// too, if there is a real date among them.
    fn shared_type<'s>(
        &self,
        exprs: impl Iterator<Item = (&'s Scalar, Span)> + Clone,
    ) -> Result<Option<Type>> {
        let is_quotable = |ty| is_moment(ty) || matches!(ty, Type::Array(_));
        let dated = exprs.clone().any(|(e, _)| e.ty(&self.columns).is_some_and(is_quotable));
        let mut shared = None;
        for (expr, span) in exprs {
            if !(dated && matches!(expr, Scalar::Const(Value::Text(_)))) {
                shared = unify(shared, expr.ty(&self.columns)).map_err(|e| e.at(span))?;
            }
        }
        Ok(shared)
    }

    fn expr(&mut self, expr: &Expr, scope: &Scope, calls: &mut Calls) -> Result<Scalar> {
        // Errors about types point at the innermost expression that has a
        // place in the text.
        self.expr_kind(expr, scope, calls).map_err(|error| error.at(expr.span))
    }

    fn boxed(&mut self, expr: &Expr, scope: &Scope, calls: &mut Calls) -> Result<Box<Scalar>> {
        self.expr(expr, scope, calls).map(Box::new)
    }

    fn expr_kind(&mut self, expr: &Expr, scope: &Scope, calls: &mut Calls) -> Result<Scalar> {
        if let Some(expanded) = row_values::expand(expr)? {
            return self.expr_kind(&expanded, scope, calls);
        }
        let not = |scalar: Scalar, negated| if negated { scalar.negated() } else { scalar };
        Ok(match &expr.kind {
            ExprKind::Row(_) => {
                return Err(err!(Type, "a row of values can only be compared")
                    .hint("as in (a, b) < (1, 2) or (a, b) IN ((1, 2), (3, 4))"));
            }
            ExprKind::Literal(value) => Scalar::Const(value.clone()),
            ExprKind::Default => {
                return Err(err!(Syntax, "DEFAULT can only stand for a value that is stored"));
            }
            ExprKind::Param(index) if self.open.is_some() => {
                let columns = self.open.get_or_insert_default();
                while columns.len() <= *index {
                    columns.push(self.columns.add(format!("${}", columns.len() + 1), None));
                }
                Scalar::Column(columns[*index])
            }
            ExprKind::Param(index) => match self.params.get(*index) {
                Some(value) => match value.type_of().filter(|_| self.reusable) {
                    Some(ty) => Scalar::Param(*index, ty),
                    None => Scalar::Const(value.clone()),
                },
                None => fail!(Name, "parameter ${} has no value", index + 1),
            },
            ExprKind::Column { table: Some(table), name }
                if self.row.is_some() && (table.name == "old" || table.name == "new") =>
            {
                self.of_changed_row(table, name)?
            }
            ExprKind::Column { table, name } => {
                Scalar::Column(lookup(scope, table.as_ref(), name)?)
            }
            ExprKind::Unary { op: UnaryOp::Not, expr } => {
                self.condition(expr, scope, calls)?.negated()
            }
            ExprKind::Unary { op: UnaryOp::Negate, expr } => {
                let scalar = self.boxed(expr, scope, calls)?;
                match scalar.ty(&self.columns) {
                    Some(ty) if !ty.is_numeric() && ty != Type::Interval => {
                        fail!(Type, "{ty} has no negative")
                    }
                    _ => Scalar::Negate(scalar),
                }
            }
            ExprKind::Binary { op: op @ (BinaryOp::And | BinaryOp::Or), left, right } => {
                let left = self.condition(left, scope, calls)?;
                Scalar::binary(*op, left, self.condition(right, scope, calls)?)
            }
            ExprKind::Binary { op, left, right } => {
                // '{a}' can be an array, but '{a}'::text cannot.
                let plain = [left, right].map(|side| matches!(side.kind, ExprKind::Literal(_)));
                let left = self.expr(left, scope, calls)?;
                let right = self.expr(right, scope, calls)?;
                let is_array =
                    |side: &Scalar| matches!(side.ty(&self.columns), Some(Type::Array(_)));
                match op {
                    BinaryOp::Concat if is_array(&left) || is_array(&right) => {
                        self.join_arrays(left, right, plain, expr.span)?
                    }
                    BinaryOp::Concat => {
                        let text = |e: Scalar| match e.ty(&self.columns) {
                            Some(Type::Text) | None => e,
                            _ => Scalar::Cast(Box::new(e), Type::Text),
                        };
                        Scalar::binary(*op, text(left), text(right))
                    }
                    BinaryOp::Add
                    | BinaryOp::Subtract
                    | BinaryOp::Multiply
                    | BinaryOp::Divide
                    | BinaryOp::Modulo => self.arithmetic(*op, left, right)?,
                    _ => self.compare(*op, left, right)?,
                }
            }
            ExprKind::IsNull { expr, negated } => {
                not(Scalar::IsNull(self.boxed(expr, scope, calls)?), *negated)
            }
            ExprKind::Like { expr, pattern, negated, ignore_case } => {
                let expr = self.boxed(expr, scope, calls)?;
                let pattern = self.boxed(pattern, scope, calls)?;
                for side in [&expr, &pattern] {
                    self.columns.want(side, Type::Text);
                    if let Some(ty) = side.ty(&self.columns).filter(|ty| *ty != Type::Text) {
                        fail!(Type, "LIKE compares texts, not {ty}");
                    }
                }
                not(Scalar::Like { expr, pattern, ignore_case: *ignore_case }, *negated)
            }
            ExprKind::Between { expr, low, high, negated } => {
                let value = self.expr(expr, scope, calls)?;
                let low = self.expr(low, scope, calls)?;
                let high = self.expr(high, scope, calls)?;
                let above = self.compare(BinaryOp::GreaterEq, value.clone(), low)?;
                let below = self.compare(BinaryOp::LessEq, value, high)?;
                not(Scalar::binary(BinaryOp::And, above, below), *negated)
            }
            ExprKind::InList { expr, list, negated } => {
                let mut value = self.expr(expr, scope, calls)?;
                if list.is_empty() {
                    return Ok(Scalar::Const(Value::Boolean(*negated)));
                }
                let mut items = Vec::new();
                for item in list {
                    let scalar = self.expr(item, scope, calls)?;
                    let (v, scalar) = self.same_type(value, scalar).map_err(|e| e.at(item.span))?;
                    value = v;
                    items.push(scalar);
                }
                // An early item may have the narrower type.
                if let Some(ty) = value.ty(&self.columns) {
                    items = items
                        .into_iter()
                        .map(|item| coerce(item, ty, &self.columns))
                        .collect::<Result<_>>()?;
                }
                not(Scalar::InList { expr: Box::new(value), list: items }, *negated)
            }
            ExprKind::InArray { op, all, expr, array } => {
                let value = (self.expr(expr, scope, calls)?, expr.span);
                let array = (self.expr(array, scope, calls)?, array.span);
                self.in_array((*op, *all), value, array)?
            }
            ExprKind::Quantified { .. } => unreachable!("it was expanded"),
            ExprKind::InQuery { expr, query, negated } => {
                let value = self.expr(expr, scope, calls)?;
                let bound = self.bind_query(query, Some(scope))?;
                let (plan, id) = one_column(bound, query)?;
                let (value, wanted) = self.same_type(value, Scalar::Column(id))?;
                let (plan, id) = match wanted {
                    Scalar::Column(id) => (plan, id),
                    converted => {
                        let id = self.column_for(&converted, &[], "value");
                        let exprs = vec![(id, converted)];
                        (Logical::Project { input: Box::new(plan), exprs }, id)
                    }
                };
                let kind = SubqueryKind::In(value);
                let subquery = Subquery { kind, plan, column: Some(id), index: None };
                not(Scalar::Subquery(Box::new(subquery)), *negated)
            }
            ExprKind::Exists(query) => {
                let plan = self.bind_query(query, Some(scope))?.plan;
                let subquery =
                    Subquery { kind: SubqueryKind::Exists, plan, column: None, index: None };
                Scalar::Subquery(Box::new(subquery))
            }
            ExprKind::Subquery(query) => {
                let bound = self.bind_query(query, Some(scope))?;
                let (plan, id) = one_column(bound, query)?;
                let subquery =
                    Subquery { kind: SubqueryKind::Scalar, plan, column: Some(id), index: None };
                Scalar::Subquery(Box::new(subquery))
            }
            ExprKind::Case { operand, branches, otherwise } => {
                self.case(operand.as_deref(), branches, otherwise.as_deref(), scope, calls)?
            }
            ExprKind::Cast { expr, ty } => {
                let scalar = self.expr(expr, scope, calls)?;
                self.columns.want(&scalar, *ty);
                match scalar.ty(&self.columns) {
                    Some(from) if from == *ty => scalar,
                    Some(from) if !crate::exec::eval::can_cast(from, *ty) => {
                        fail!(Type, "{from} cannot become {ty}")
                    }
                    _ => Scalar::Cast(Box::new(scalar), *ty),
                }
            }
            ExprKind::Call(call) => self.call(call, scope, calls)?,
        })
    }

    fn arithmetic(&self, op: BinaryOp, left: Scalar, right: Scalar) -> Result<Scalar> {
        use Type::{Date, Decimal, Integer, Interval, Real, Timestamp};
        let (l, r) = (left.ty(&self.columns), right.ty(&self.columns));
        let is_sum = matches!(op, BinaryOp::Add | BinaryOp::Subtract);
        Ok(match (l, r) {
            (Some(Date), Some(Integer) | None) | (Some(Integer) | None, Some(Date))
                if op == BinaryOp::Add =>
            {
                Scalar::binary(op, left, right)
            }
            (Some(Date), Some(Integer | Date) | None) if op == BinaryOp::Subtract => {
                Scalar::binary(op, left, right)
            }
            (Some(Integer | Real | Decimal) | None, Some(Integer | Real | Decimal) | None) => {
                let (left, right) = self.same_type(left, right)?;
                Scalar::binary(op, left, right)
            }
            (Some(Interval), Some(Interval) | None) | (None, Some(Interval)) if is_sum => {
                Scalar::binary(op, left, right)
            }
            (Some(Date | Timestamp), Some(Interval) | None) if is_sum => {
                Scalar::binary(op, coerce(left, Timestamp, &self.columns)?, right)
            }
            (Some(Interval) | None, Some(Date | Timestamp)) if op == BinaryOp::Add => {
                Scalar::binary(op, left, coerce(right, Timestamp, &self.columns)?)
            }
            (Some(Timestamp), Some(Date | Timestamp)) | (Some(Date), Some(Timestamp))
                if op == BinaryOp::Subtract =>
            {
                let left = coerce(left, Timestamp, &self.columns)?;
                Scalar::binary(op, left, coerce(right, Timestamp, &self.columns)?)
            }
            (Some(Interval), Some(Integer | Real | Decimal))
                if matches!(op, BinaryOp::Multiply | BinaryOp::Divide) =>
            {
                Scalar::binary(op, left, coerce(right, Real, &self.columns)?)
            }
            (Some(Integer | Real | Decimal), Some(Interval)) if op == BinaryOp::Multiply => {
                Scalar::binary(op, coerce(left, Real, &self.columns)?, right)
            }
            (l, r) => {
                let name = |ty: Option<Type>| ty.map_or("NULL", Type::name);
                let error = err!(Type, "cannot compute {} {} {}", name(l), op.symbol(), name(r));
                let texts = [l, r].contains(&Some(Type::Text));
                let timed = [l, r].contains(&Some(Timestamp));
                return Err(if texts && op == BinaryOp::Add {
                    error.hint("join texts with ||")
                } else if timed {
                    error.hint("add an interval, such as INTERVAL '2 hours'")
                } else {
                    error
                });
            }
        })
    }

    fn case(
        &mut self,
        operand: Option<&Expr>,
        branches: &[(Expr, Expr)],
        otherwise: Option<&Expr>,
        scope: &Scope,
        calls: &mut Calls,
    ) -> Result<Scalar> {
        let operand = match operand {
            Some(operand) => Some(self.expr(operand, scope, calls)?),
            None => None,
        };
        let mut bound = Vec::new();
        for (when, then) in branches {
            let condition = match &operand {
                Some(operand) => {
                    let value = self.expr(when, scope, calls)?;
                    self.compare(BinaryOp::Eq, operand.clone(), value)
                        .map_err(|e| e.at(when.span))?
                }
                None => self.condition(when, scope, calls)?,
            };
            let result = self.expr(then, scope, calls)?;
            bound.push((condition, result));
        }
        let last = otherwise.map(|expr| expr.span).unwrap_or_default();
        let mut otherwise = match otherwise {
            Some(expr) => self.expr(expr, scope, calls)?,
            None => Scalar::Const(Value::Null),
        };
        let results = bound.iter().zip(branches).map(|((_, r), (_, then))| (r, then.span));
        if let Some(ty) = self.shared_type(results.chain([(&otherwise, last)]))? {
            for (_, result) in &mut bound {
                *result = coerce(std::mem::take(result), ty, &self.columns)?;
            }
            otherwise = coerce(otherwise, ty, &self.columns)?;
        }
        Ok(Scalar::Case { branches: bound, otherwise: Box::new(otherwise) })
    }

    fn call(&mut self, call: &ast::Call, scope: &Scope, calls: &mut Calls) -> Result<Scalar> {
        let name = call.name.name.as_str();
        let aggregate = aggregate_named(name, call.star);
        if let Some(over) = &call.over {
            return self.window(call, over, aggregate, scope, calls);
        }
        if name == "grouping" && !call.args.is_empty() {
            if calls.aggregates.is_none() {
                return Err(err!(Name, "grouping() is not allowed in {}", calls.place));
            }
            let mut inner = Calls::none("grouping()");
            let args = call.args.iter().map(|arg| self.expr(arg, scope, &mut inner));
            let args = args.collect::<Result<_>>()?;
            let id = self.columns.add(call.to_string(), Some(Type::Integer));
            calls.groupings.push((id, args, call.name.span));
            return Ok(Scalar::Column(id));
        }
        if let Some(function) = aggregate {
            if calls.aggregates.is_none() {
                return Err(err!(Name, "{name}() is not allowed in {}", calls.place)
                    .hint("aggregates run after WHERE and GROUP BY; filter them with HAVING"));
            }
            let aggregate = if function.is_ordered() {
                self.ordered_aggregate(function, call, scope)?
            } else {
                self.aggregate(function, call, scope)?
            };
            let function = aggregate.function;
            let name = call.to_string();
            let found = calls.aggregates.as_mut().expect("checked above");
            if let Some((id, _)) = found.iter().find(|(_, a)| *a == aggregate) {
                return Ok(Scalar::Column(*id));
            }
            let ty = aggregate_type(function, aggregate.arg.as_ref(), &self.columns);
            let id = self.columns.add(name, ty);
            found.push((id, aggregate));
            return Ok(Scalar::Column(id));
        }
        if window_named(name).is_some() {
            let error = err!(Name, "{name}() needs an OVER clause");
            return Err(error.hint(format!("for example {name}() OVER (ORDER BY …)")));
        }
        if let Some(meaning) = postgres::call(call) {
            return self.expr(&meaning?, scope, calls);
        }
        let Some(signature) = func::find(name) else {
            let aggregates = ["count", "sum", "avg", "min", "max", "string_agg"];
            let names: Vec<_> = FUNCTIONS.iter().map(|s| s.name).chain(aggregates).collect();
            let error = err!(Name, "there is no function {name}").at(call.name.span);
            return Err(suggest(error, name, &names));
        };
        if call.star || call.distinct || call.filter.is_some() {
            fail!(Syntax, "{name}() is not an aggregate");
        }
        let given = call.args.len();
        let most = signature.args.len();
        let least = most - signature.optional;
        if given < least || (given > most && !signature.variadic) {
            let count =
                if least == most { least.to_string() } else { format!("{least} or {most}") };
            fail!(Type, "{name}() takes {count} arguments, not {given}");
        }
        let mut args = Vec::new();
        for expr in &call.args {
            args.push(self.expr(expr, scope, calls)?);
        }
        let wanted = |i: usize| signature.args[i.min(most - 1)];
        if signature.args.iter().any(|arg| matches!(arg, Arg::List | Arg::Item)) {
            let mut typed = Vec::new();
            for (i, (arg, expr)) in args.into_iter().zip(&call.args).enumerate() {
                let arg = match wanted(i) {
                    Arg::Is(ty) => self.coerce_at(arg, ty, expr.span)?,
                    _ => arg,
                };
                typed.push((arg, wanted(i), expr.span));
            }
            return self.call_with_arrays(signature.function, name, typed);
        }
        let any = args.iter().zip(&call.args).enumerate().filter(|(i, _)| wanted(*i) == Arg::Any);
        let shared = self.shared_type(any.map(|(_, (arg, expr))| (arg, expr.span)))?;
        for (i, arg) in args.iter_mut().enumerate() {
            let ty = match wanted(i) {
                Arg::Is(ty) => Some(ty),
                // The other number cannot be the result, so this one may stay.
                Arg::Any if i == 0 && signature.function == Function::Nullif => {
                    shared.filter(|ty| !ty.is_numeric() || arg.ty(&self.columns).is_none())
                }
                Arg::Any => shared,
                Arg::List | Arg::Item => unreachable!("they were handled above"),
                Arg::Number | Arg::Fraction => match arg.ty(&self.columns) {
                    None => None,
                    Some(Type::Integer) if wanted(i) == Arg::Fraction => Some(Type::Real),
                    Some(ty) if ty.is_numeric() => None,
                    Some(ty) => {
                        let span = call.args[i].span;
                        return Err(err!(Type, "{name}() needs a number, not {ty}").at(span));
                    }
                },
                Arg::Moment => match arg.ty(&self.columns) {
                    None => Some(Type::Timestamp),
                    Some(Type::Text) => match arg {
                        Scalar::Const(Value::Text(text)) if date::parse(text).is_none() => {
                            Some(Type::Timestamp)
                        }
                        _ => Some(Type::Date),
                    },
                    Some(ty) if is_moment(ty) => None,
                    Some(ty) => {
                        let error = err!(Type, "{name}() needs a date or a time, not {ty}");
                        return Err(error.at(call.args[i].span));
                    }
                },
            };
            if let Some(ty) = ty {
                *arg = self.coerce_at(std::mem::take(arg), ty, call.args[i].span)?;
            }
        }
        Ok(Scalar::Call(signature.function, args))
    }

    /// An aggregate that is about the order of the values, such as a median.
    fn ordered_aggregate(
        &mut self,
        function: AggregateFunction,
        call: &ast::Call,
        scope: &Scope,
    ) -> Result<Aggregate> {
        let name = &call.name;
        let [item] = &call.order_by[..] else {
            let error = err!(Syntax, "{name}() needs one column to put in order").at(name.span);
            return Err(error.hint(format!("write {name}(…) WITHIN GROUP (ORDER BY …)")));
        };
        if !call.within || call.distinct {
            let error = err!(Syntax, "{name}() takes its values from WITHIN GROUP").at(name.span);
            return Err(error.hint(format!("write {name}(…) WITHIN GROUP (ORDER BY …)")));
        }
        let mut inner = Calls::none("an aggregate");
        let key = sort_key(self.expr(&item.expr, scope, &mut inner)?, item);
        let mut arg = key.expr.clone();
        let mut function = function;
        match (&mut function, &call.args[..]) {
            (AggregateFunction::Percentile { at, between }, [place]) => {
                let value = self.expr(place, scope, &mut inner)?;
                let value = coerce(value, Type::Real, &self.columns).map_err(|e| e.at(place.span));
                match value? {
                    Scalar::Const(Value::Real(place)) if (0.0..=1.0).contains(&place) => {
                        *at = Fraction(place);
                    }
                    _ => {
                        let error = err!(Type, "{name}() needs a number from 0 to 1");
                        return Err(error.at(place.span));
                    }
                }
                if *between {
                    match arg.ty(&self.columns) {
                        None | Some(Type::Real | Type::Interval) => {}
                        Some(Type::Integer | Type::Decimal) => {
                            arg = Scalar::Cast(Box::new(arg), Type::Real);
                        }
                        Some(ty) => {
                            let error = err!(Type, "{name}() needs numbers, not {ty}");
                            return Err(error
                                .at(item.expr.span)
                                .hint("percentile_disc() takes any"));
                        }
                    }
                }
            }
            (AggregateFunction::Mode, []) => {}
            (_, args) => {
                let wanted = usize::from(function != AggregateFunction::Mode);
                fail!(Type, "{name}() takes {wanted} arguments, not {}", args.len());
            }
        }
        let filter = match &call.filter {
            Some(filter) => Some(self.condition(filter, scope, &mut Calls::none("FILTER"))?),
            None => None,
        };
        let order = vec![key];
        Ok(Aggregate { function, arg: Some(arg), separator: None, distinct: false, filter, order })
    }

    fn aggregate(
        &mut self,
        mut function: AggregateFunction,
        call: &ast::Call,
        scope: &Scope,
    ) -> Result<Aggregate> {
        let name = &call.name;
        if call.within {
            return Err(err!(Syntax, "{name}() has no WITHIN GROUP").at(name.span));
        }
        let wanted = match function {
            AggregateFunction::CountRows => 0,
            AggregateFunction::StringAgg => 2,
            _ => 1,
        };
        if call.args.len() != wanted {
            fail!(Type, "{name}() takes {wanted} arguments, not {}", call.args.len());
        }
        let mut inner = Calls::none("an aggregate");
        let mut arg = match call.args.first() {
            Some(arg) => Some(self.expr(arg, scope, &mut inner)?),
            None => None,
        };
        let ty = arg.as_ref().and_then(|a| a.ty(&self.columns));
        match function {
            AggregateFunction::Sum | AggregateFunction::Avg | AggregateFunction::Spread { .. } => {
                match ty {
                    None | Some(Type::Real) => {}
                    Some(Type::Integer | Type::Decimal | Type::Interval)
                        if function == AggregateFunction::Sum => {}
                    Some(Type::Decimal | Type::Interval) if function == AggregateFunction::Avg => {}
                    Some(Type::Integer | Type::Decimal) => {
                        arg = arg.map(|a| Scalar::Cast(Box::new(a), Type::Real));
                    }
                    Some(ty) => fail!(Type, "{name}() needs numbers, not {ty}"),
                }
            }
            AggregateFunction::BoolAnd | AggregateFunction::BoolOr => {
                if let Some(ty) = ty.filter(|ty| *ty != Type::Boolean) {
                    fail!(Type, "{name}() needs conditions, not {ty}");
                }
            }
            AggregateFunction::ArrayAgg(_) => {
                let of = Element::of(ty.unwrap_or(Type::Text));
                function = AggregateFunction::ArrayAgg(of.ok_or_else(func::nested)?);
            }
            AggregateFunction::StringAgg if ty != Some(Type::Text) => {
                arg = arg.map(|a| Scalar::Cast(Box::new(a), Type::Text));
            }
            _ => {}
        }
        let separator = match call.args.get(1) {
            Some(expr) => match self.expr(expr, scope, &mut inner)? {
                Scalar::Const(Value::Text(text)) => Some(text),
                _ => return Err(err!(Type, "the separator must be a text").at(expr.span)),
            },
            None => None,
        };
        let filter = match &call.filter {
            Some(filter) => Some(self.condition(filter, scope, &mut Calls::none("FILTER"))?),
            None => None,
        };
        let mut order = Vec::new();
        for item in &call.order_by {
            order.push(sort_key(self.expr(&item.expr, scope, &mut inner)?, item));
        }
        if call.distinct && order.iter().any(|key| Some(&key.expr) != arg.as_ref()) {
            fail!(Unsupported, "with DISTINCT, {name}() can only ORDER BY its first argument");
        }
        // To all others it is the same.
        if !matches!(function, AggregateFunction::StringAgg | AggregateFunction::ArrayAgg(_)) {
            order.clear();
        }
        // The smallest of the distinct values is the smallest of all values.
        let same = matches!(function, AggregateFunction::Min | AggregateFunction::Max);
        Ok(Aggregate { function, arg, separator, distinct: call.distinct && !same, filter, order })
    }

    /// The rows that a window function sees. Distances in values are computed
    /// for each row, so they go to the end of the arguments.
    fn frame(
        &mut self,
        frame: &ast::Frame,
        args: &mut Vec<Scalar>,
        order: &[SortKey],
    ) -> Result<Frame> {
        let own = args.len();
        let mut limit = |bound: &ast::FrameBound| {
            let (expr, back) = match bound {
                ast::FrameBound::UnboundedPreceding => return Ok(FrameBound::First),
                ast::FrameBound::CurrentRow => return Ok(FrameBound::Current),
                ast::FrameBound::UnboundedFollowing => return Ok(FrameBound::Last),
                ast::FrameBound::Preceding(expr) => (expr, true),
                ast::FrameBound::Following(expr) => (expr, false),
            };
            let params = if self.reusable { &[] } else { self.params };
            let distance = bind_constant(expr, params)?.eval(&[], &NoEnv)?;
            let wrong = |what| err!(Type, "the distance of a frame must be {what}").at(expr.span);
            if frame.unit != FrameUnit::Range {
                return match distance {
                    Value::Integer(n) if n >= 0 => {
                        let n = n.min(1 << 40);
                        Ok(if back { FrameBound::Before(n) } else { FrameBound::After(n) })
                    }
                    _ => Err(wrong("a whole number, and not negative")),
                };
            }
            let [key] = order else {
                return Err(err!(Type, "RANGE with a distance needs one ORDER BY").at(expr.span));
            };
            let fits = match &distance {
                Value::Interval(i) => i.length() >= 0,
                value => {
                    value.type_of().is_some_and(Type::is_numeric) && *value >= Value::Integer(0)
                }
            };
            if !fits {
                return Err(wrong("a number or an interval, and not negative"));
            }
            let op = if back == key.descending { BinaryOp::Add } else { BinaryOp::Subtract };
            let furthest = self.arithmetic(op, key.expr.clone(), Scalar::Const(distance));
            let furthest = furthest.map_err(|error| error.at(expr.span))?;
            let (own_value, furthest) = self.same_type(key.expr.clone(), furthest)?;
            if args.len() == own {
                args.push(own_value);
            }
            args.push(furthest);
            Ok(FrameBound::Value(args.len() - 1))
        };
        let (start, end) = (limit(&frame.start)?, limit(&frame.end)?);
        Ok(Frame { unit: frame.unit, start, end, without: frame.without, own })
    }

    fn window(
        &mut self,
        call: &ast::Call,
        over: &ast::WindowSpec,
        aggregate: Option<AggregateFunction>,
        scope: &Scope,
        calls: &mut Calls,
    ) -> Result<Scalar> {
        let name = &call.name;
        let Some(mut found) = calls.windows.take() else {
            return Err(err!(Name, "window functions are not allowed in {}", calls.place)
                .hint("compute it in a subquery and use its result outside"));
        };
        let whole;
        let over = if over.base.is_some() {
            whole = named_window(over, &calls.named)?;
            &whole
        } else {
            over
        };
        if call.distinct || call.filter.is_some() || !call.order_by.is_empty() {
            fail!(Unsupported, "window functions cannot use DISTINCT, FILTER or an inner ORDER BY");
        }
        let mut args = Vec::new();
        for arg in &call.args {
            args.push(self.expr(arg, scope, calls)?);
        }
        let function = match (aggregate, window_named(&name.name)) {
            (Some(function), _) if function.is_ordered() => {
                return Err(err!(Unsupported, "{name}() cannot have an OVER clause").at(name.span));
            }
            (Some(AggregateFunction::StringAgg), _) | (None, None) => {
                return Err(err!(Name, "{name} is not a window function").at(name.span));
            }
            (Some(function), _) => {
                let wanted = usize::from(function != AggregateFunction::CountRows);
                if args.len() != wanted {
                    fail!(Type, "{name}() takes {wanted} arguments, not {}", args.len());
                }
                let ty = args.first().and_then(|a| a.ty(&self.columns));
                let takes_reals =
                    matches!(function, AggregateFunction::Avg | AggregateFunction::Spread { .. });
                if (takes_reals || function == AggregateFunction::Sum)
                    && let Some(ty) = ty.filter(|ty| !ty.is_numeric() && *ty != Type::Interval)
                {
                    fail!(Type, "{name}() needs numbers, not {ty}");
                }
                let is_exact = matches!(ty, Some(Type::Decimal | Type::Interval))
                    && function == AggregateFunction::Avg;
                if takes_reals && !is_exact {
                    args =
                        args.into_iter().map(|a| Scalar::Cast(Box::new(a), Type::Real)).collect();
                }
                WindowFunction::Aggregate(function)
            }
            (None, Some((function, least, most))) => {
                if !(least..=most).contains(&args.len()) {
                    fail!(Type, "{name}() does not take {} arguments", args.len());
                }
                let number = match function {
                    WindowFunction::Ntile => 0,
                    _ => 1,
                };
                if matches!(
                    function,
                    WindowFunction::Ntile
                        | WindowFunction::Lag
                        | WindowFunction::Lead
                        | WindowFunction::NthValue
                ) && let Some(arg) = args.get_mut(number)
                {
                    *arg = coerce(std::mem::take(arg), Type::Integer, &self.columns)?;
                }
                if args.len() == 3 {
                    let fallback = args.pop().expect("there are three");
                    let (value, fallback) = self.same_type(args[0].clone(), fallback)?;
                    args[0] = value;
                    args.push(fallback);
                }
                function
            }
        };
        let mut partition = Vec::new();
        for expr in &over.partition_by {
            partition.push(self.expr(expr, scope, calls)?);
        }
        let mut order = Vec::new();
        for item in &over.order_by {
            order.push(sort_key(self.expr(&item.expr, scope, calls)?, item));
        }
        let frame = match &over.frame {
            Some(frame) if function.has_frame() => Some(self.frame(frame, &mut args, &order)?),
            _ => None,
        };
        let bound = WindowCall { function, args, partition, order, frame };
        let id = match found.iter().find(|(_, w)| *w == bound) {
            Some((id, _)) => *id,
            None => {
                let ty = match function {
                    WindowFunction::Aggregate(AggregateFunction::CountRows) => Some(Type::Integer),
                    WindowFunction::Aggregate(f) => {
                        aggregate_type(f, bound.args.first(), &self.columns)
                    }
                    WindowFunction::Lag
                    | WindowFunction::Lead
                    | WindowFunction::FirstValue
                    | WindowFunction::LastValue
                    | WindowFunction::NthValue => bound.args[0].ty(&self.columns),
                    WindowFunction::PercentRank | WindowFunction::CumeDist => Some(Type::Real),
                    _ => Some(Type::Integer),
                };
                let id = self.columns.add(call.to_string(), ty);
                found.push((id, bound));
                id
            }
        };
        calls.windows = Some(found);
        Ok(Scalar::Column(id))
    }
}

impl Default for Scalar {
    fn default() -> Self {
        Self::Const(Value::Null)
    }
}

fn aggregate_named(name: &str, star: bool) -> Option<AggregateFunction> {
    Some(match name {
        "count" if star => AggregateFunction::CountRows,
        "count" => AggregateFunction::Count,
        "sum" => AggregateFunction::Sum,
        "avg" => AggregateFunction::Avg,
        "min" => AggregateFunction::Min,
        "max" => AggregateFunction::Max,
        "string_agg" | "group_concat" => AggregateFunction::StringAgg,
        // The type comes from the argument.
        "array_agg" => AggregateFunction::ArrayAgg(Element::Text),
        "bool_and" => AggregateFunction::BoolAnd,
        "bool_or" => AggregateFunction::BoolOr,
        "stddev" | "stddev_samp" => AggregateFunction::Spread { root: true, sample: true },
        "stddev_pop" => AggregateFunction::Spread { root: true, sample: false },
        "variance" | "var_samp" => AggregateFunction::Spread { root: false, sample: true },
        "var_pop" => AggregateFunction::Spread { root: false, sample: false },
        // The place comes from the argument.
        "percentile_cont" => AggregateFunction::Percentile { at: Fraction(0.0), between: true },
        "percentile_disc" => AggregateFunction::Percentile { at: Fraction(0.0), between: false },
        "mode" => AggregateFunction::Mode,
        _ => return None,
    })
}

/// A window that begins with one of the `WINDOW` clause.
fn named_window(
    over: &ast::WindowSpec,
    named: &[(Ident, ast::WindowSpec)],
) -> Result<ast::WindowSpec> {
    let Some(name) = &over.base else { return Ok(over.clone()) };
    let Some(at) = named.iter().position(|(other, _)| other == name) else {
        return Err(err!(Name, "there is no window {name}").at(name.span));
    };
    // One can build only on those before it.
    let base = named_window(&named[at].1, &named[..at])?;
    if !over.partition_by.is_empty() || (!over.order_by.is_empty() && !base.order_by.is_empty()) {
        return Err(err!(Name, "window {name} has these already").at(name.span));
    }
    let order_by = if over.order_by.is_empty() { &base.order_by } else { &over.order_by }.clone();
    let frame = over.frame.clone().or(base.frame);
    Ok(ast::WindowSpec { base: None, partition_by: base.partition_by, order_by, frame })
}

/// A window function, with the fewest and the most arguments.
fn window_named(name: &str) -> Option<(WindowFunction, usize, usize)> {
    Some(match name {
        "row_number" => (WindowFunction::RowNumber, 0, 0),
        "rank" => (WindowFunction::Rank, 0, 0),
        "dense_rank" => (WindowFunction::DenseRank, 0, 0),
        "ntile" => (WindowFunction::Ntile, 1, 1),
        "lag" => (WindowFunction::Lag, 1, 3),
        "lead" => (WindowFunction::Lead, 1, 3),
        "first_value" => (WindowFunction::FirstValue, 1, 1),
        "last_value" => (WindowFunction::LastValue, 1, 1),
        "nth_value" => (WindowFunction::NthValue, 2, 2),
        "percent_rank" => (WindowFunction::PercentRank, 0, 0),
        "cume_dist" => (WindowFunction::CumeDist, 0, 0),
        _ => return None,
    })
}

fn aggregate_type(
    function: AggregateFunction,
    arg: Option<&Scalar>,
    columns: &Columns,
) -> Option<Type> {
    match function {
        AggregateFunction::CountRows | AggregateFunction::Count => Some(Type::Integer),
        AggregateFunction::Avg => match arg.and_then(|a| a.ty(columns)) {
            Some(ty @ (Type::Decimal | Type::Interval)) => Some(ty),
            _ => Some(Type::Real),
        },
        AggregateFunction::Percentile { between: true, .. } => {
            match arg.and_then(|a| a.ty(columns)) {
                Some(Type::Interval) => Some(Type::Interval),
                _ => Some(Type::Real),
            }
        }
        AggregateFunction::Spread { .. } => Some(Type::Real),
        AggregateFunction::StringAgg => Some(Type::Text),
        AggregateFunction::ArrayAgg(of) => Some(Type::Array(of)),
        AggregateFunction::BoolAnd | AggregateFunction::BoolOr => Some(Type::Boolean),
        AggregateFunction::Sum
        | AggregateFunction::Min
        | AggregateFunction::Max
        | AggregateFunction::Percentile { .. }
        | AggregateFunction::Mode => arg.and_then(|a| a.ty(columns)),
    }
}

fn distinct(plan: Logical, columns: &[ColId]) -> Logical {
    let mut groups: Vec<(ColId, Scalar)> = Vec::new();
    for &id in columns {
        if !groups.iter().any(|(g, _)| *g == id) {
            groups.push((id, Scalar::Column(id)));
        }
    }
    let (input, aggregates, always) = (Box::new(plan), Vec::new(), Vec::new());
    Logical::Aggregate { input, groups, aggregates, always }
}

/// Replaces the largest parts that equal a group by the group's column.
fn number(n: usize) -> Scalar {
    Scalar::Const(Value::Integer(n as i64))
}

/// Every set of expressions to group by. None at all means no `GROUP BY`.
fn grouping_sets(parts: &[Grouping]) -> Result<Vec<Vec<&Expr>>> {
    const MOST: usize = 256;
    if parts.is_empty() {
        return Ok(Vec::new());
    }
    let mut all: Vec<Vec<&Expr>> = vec![Vec::new()];
    for part in parts {
        let sets: Vec<Vec<&Expr>> = match part {
            Grouping::By(expr) => vec![vec![expr]],
            Grouping::Sets(lists) => lists.iter().map(|list| list.iter().collect()).collect(),
            Grouping::Rollup(lists) => {
                (0..=lists.len()).rev().map(|n| lists[..n].iter().flatten().collect()).collect()
            }
            Grouping::Cube(lists) if lists.len() < 9 => {
                let last = lists.len();
                let chosen = |bits: usize| {
                    let on = (0..last).filter(move |i| bits >> (last - 1 - i) & 1 == 1);
                    on.flat_map(|i| &lists[i]).collect()
                };
                (0..1usize << last).rev().map(chosen).collect()
            }
            Grouping::Cube(_) => fail!(Unsupported, "there are too many grouping sets"),
        };
        all = all
            .iter()
            .flat_map(|done| sets.iter().map(move |set| [&done[..], set].concat()))
            .collect();
        if all.len() > MOST {
            fail!(Unsupported, "there are too many grouping sets");
        }
    }
    Ok(all)
}

/// What `grouping(a, b)` stands for: a bit for each argument that the set of
/// this row does not group by.
fn meaning(
    args: &[Scalar],
    groups: &[(ColId, Scalar)],
    sets: &[Vec<usize>],
    set: Option<ColId>,
    span: Span,
) -> Result<Scalar> {
    let mut places = Vec::new();
    for arg in args {
        let place = groups.iter().position(|(_, group)| group == arg);
        places.push(place.ok_or_else(|| {
            err!(Name, "grouping() takes expressions that are in GROUP BY").at(span)
        })?);
    }
    let bits = |keys: &Vec<usize>| {
        places.iter().fold(0, |bits, place| bits * 2 + usize::from(!keys.contains(place)))
    };
    let Some(set) = set else { return Ok(number(bits(&sets[0]))) };
    let branch = |(n, keys)| {
        (Scalar::binary(BinaryOp::Eq, Scalar::Column(set), number(n)), number(bits(keys)))
    };
    Ok(Scalar::Case {
        branches: sets.iter().enumerate().map(branch).collect(),
        otherwise: Box::new(Scalar::Const(Value::Null)),
    })
}

fn replace_groups(expr: &mut Scalar, groups: &[(ColId, Scalar)]) {
    // Visiting goes from the inside out. A small part may be a group as well as
    // the whole, so look at the whole first.
    if let Some((id, _)) = groups.iter().find(|(_, group)| group == expr) {
        *expr = Scalar::Column(*id);
        return;
    }
    let again = |part: &mut Scalar| replace_groups(part, groups);
    match expr {
        Scalar::Binary { left, right, .. } => {
            again(left);
            again(right);
        }
        Scalar::Not(e) | Scalar::Negate(e) | Scalar::IsNull(e) | Scalar::Cast(e, _) => again(e),
        Scalar::Like { expr, pattern, .. } => {
            again(expr);
            again(pattern);
        }
        Scalar::InList { expr, list } => {
            again(expr);
            list.iter_mut().for_each(again);
        }
        Scalar::Case { branches, otherwise } => {
            for (when, then) in branches {
                again(when);
                again(then);
            }
            again(otherwise);
        }
        Scalar::Call(_, args) => args.iter_mut().for_each(again),
        Scalar::Subquery(subquery) => {
            if let SubqueryKind::In(expr) = &mut subquery.kind {
                again(expr);
            }
            subquery.plan.visit_all_exprs_mut(&mut |expr| replace_groups(expr, groups));
        }
        _ => {}
    }
}

fn sort_key(expr: Scalar, item: &ast::OrderItem) -> SortKey {
    let nulls_first = item.nulls_first.unwrap_or(!item.descending);
    SortKey { expr, descending: item.descending, nulls_first }
}

/// A bare number in `ORDER BY` or `GROUP BY` counts the selected columns.
fn ordinal(expr: &Expr, count: usize, clause: &str) -> Result<Option<usize>> {
    let ExprKind::Literal(Value::Integer(n)) = expr.kind else { return Ok(None) };
    if n < 1 || n > count as i64 {
        return Err(err!(Name, "{clause} {n} is not one of the {count} columns").at(expr.span));
    }
    Ok(Some(n as usize - 1))
}

fn default_name(expr: &Expr) -> Arc<str> {
    match &expr.kind {
        ExprKind::Column { name, .. } => name.name.as_str().into(),
        // This is what x::NUMERIC(10, 2) stands for.
        ExprKind::Call(call) if call.name.name == "numeric" && call.args.len() == 3 => {
            default_name(&call.args[0])
        }
        ExprKind::Call(call) => call.name.name.as_str().into(),
        ExprKind::Case { .. } => "case".into(),
        ExprKind::Cast { expr, .. } => default_name(expr),
        _ => expr.to_string().into(),
    }
}

fn rename(
    outputs: Vec<(Arc<str>, ColId)>,
    names: &[Ident],
    table: &Ident,
) -> Result<Vec<(Arc<str>, ColId)>> {
    if names.is_empty() {
        return Ok(outputs);
    }
    if names.len() != outputs.len() {
        let (given, wanted) = (names.len(), outputs.len());
        return Err(err!(Name, "{table} has {wanted} columns, but {given} names").at(table.span));
    }
    Ok(outputs
        .into_iter()
        .zip(names)
        .map(|((_, id), name)| (name.name.as_str().into(), id))
        .collect())
}

fn one_column(bound: BoundQuery, query: &Query) -> Result<(Logical, ColId)> {
    match bound.outputs[..] {
        [(_, id)] => Ok((bound.plan, id)),
        _ => {
            let span = match &query.body {
                SetExpr::Select(select) => match select.items.first() {
                    Some(SelectItem::Expr { expr, .. }) => expr.span,
                    Some(SelectItem::Wildcard(span)) => *span,
                    _ => Span::default(),
                },
                _ => Span::default(),
            };
            let count = bound.outputs.len();
            Err(err!(Type, "this subquery must give one column, not {count}").at(span))
        }
    }
}

fn no_source(table: &Ident, scope: &Scope) -> Error {
    let error = err!(Name, "there is no table {table} in this query").at(table.span);
    let names: Vec<_> = scope.sources.iter().map(|s| s.alias.as_str()).collect();
    suggest(error, &table.name, &names)
}

/// Finds a column by name, in this query or in the ones around it.
fn lookup(scope: &Scope, table: Option<&Ident>, name: &Ident) -> Result<ColId> {
    let mut level = Some(scope);
    while let Some(scope) = level {
        if let Some(table) = table {
            if let Some(source) = scope.sources.iter().find(|s| s.alias == table.name) {
                let found = source.columns.iter().find(|(n, _)| **n == name.name);
                return found.map(|(_, id)| *id).ok_or_else(|| {
                    let names: Vec<_> = source.columns.iter().map(|(n, _)| &**n).collect();
                    let error = err!(Name, "{table} has no column {name}").at(name.span);
                    suggest(error, &name.name, &names)
                });
            }
        } else {
            let columns = || {
                let shown = scope.sources.iter().flat_map(|s| &s.columns);
                shown.filter(|(_, id)| !scope.hidden.contains(id)).chain(&scope.merged)
            };
            let mut found = columns().filter(|(n, _)| **n == name.name).map(|(_, id)| *id);
            if let Some(first) = found.next() {
                if found.any(|id| id != first) {
                    let owners = scope
                        .sources
                        .iter()
                        .filter(|s| s.columns.iter().any(|(n, _)| **n == name.name));
                    let choices: Vec<_> = owners.map(|s| format!("{}.{name}", s.alias)).collect();
                    let error = err!(Name, "column {name} is ambiguous").at(name.span);
                    return Err(error.hint(format!("write {}", choices.join(" or "))));
                }
                return Ok(first);
            }
        }
        level = scope.outer;
    }
    if let Some(table) = table {
        return Err(no_source(table, scope));
    }
    let names: Vec<_> = scope.sources.iter().flat_map(|s| &s.columns).map(|(n, _)| &**n).collect();
    let error = err!(Name, "there is no column {name}").at(name.span);
    Err(suggest(error, &name.name, &names))
}

/// The selected column that an `ORDER BY` key names, if it does.
fn selected_item(key: &Expr, items: &[(Arc<str>, Scalar)]) -> Result<Option<usize>> {
    if let ExprKind::Column { table: None, name } = &key.kind {
        return Ok(items.iter().position(|(n, _)| **n == name.name));
    }
    ordinal(key, items.len(), "ORDER BY")
}

/// Whether a query reads from a table of this name.
fn mentions(query: &Query, name: &str) -> bool {
    fn table(source: &TableRef, name: &str) -> bool {
        match source {
            TableRef::Table { name: other, .. } => other.name == name,
            TableRef::Function { .. } => false,
            TableRef::Derived { query, .. } => mentions(query, name),
            TableRef::Join { left, right, .. } => table(left, name) || table(right, name),
        }
    }
    fn body(set: &SetExpr, name: &str) -> bool {
        match set {
            SetExpr::Select(select) => select.from.as_ref().is_some_and(|from| table(from, name)),
            SetExpr::Values(_) => false,
            SetExpr::Operation { left, right, .. } => body(left, name) || body(right, name),
            SetExpr::Nested(query) => mentions(query, name),
        }
    }
    body(&query.body, name) || query.with.iter().any(|cte| mentions(&cte.query, name))
}

/// The names on two sides of a join, together.
fn both<'s>(left: &Scope, right: &Scope) -> Result<Scope<'s>> {
    for source in &right.sources {
        if left.sources.iter().any(|s| s.alias == source.alias) {
            let alias = &source.alias;
            let error = err!(Name, "two tables in FROM are called {alias}");
            return Err(error.hint(format!("give one another name: {alias} AS other")));
        }
    }
    let join = |a: &[_], b: &[_]| [a, b].concat();
    Ok(Scope {
        sources: [&left.sources[..], &right.sources].concat(),
        hidden: join(&left.hidden, &right.hidden),
        merged: [&left.merged[..], &right.merged].concat(),
        outer: None,
    })
}

/// The names that both sides of a join have, for `NATURAL`.
fn shared_names(left: &Scope, right: &Scope) -> Vec<Ident> {
    let names = |scope: &Scope| -> Vec<String> {
        let all = scope.sources.iter().flat_map(|s| &s.columns);
        let shown = all.filter(|(_, id)| !scope.hidden.contains(id)).chain(&scope.merged);
        shown.map(|(name, _)| name.to_string()).collect()
    };
    let right = names(right);
    let mut shared: Vec<Ident> = Vec::new();
    for name in names(left) {
        if right.contains(&name) && !shared.iter().any(|s| s.name == name) {
            shared.push(Ident::new(&name));
        }
    }
    shared
}

/// Dates and all that has to do with time. A quoted text can stand for one.
fn is_moment(ty: Type) -> bool {
    matches!(ty, Type::Date | Type::Timestamp | Type::Interval)
}

/// The one type that can hold values of both.
fn unify(a: Option<Type>, b: Option<Type>) -> Result<Option<Type>> {
    match (a, b) {
        (None, ty) | (ty, None) => Ok(ty),
        (Some(a), Some(b)) if a == b => Ok(Some(a)),
        (Some(Type::Integer), Some(Type::Decimal)) | (Some(Type::Decimal), Some(Type::Integer)) => {
            Ok(Some(Type::Decimal))
        }
        (Some(Type::Date), Some(Type::Timestamp)) | (Some(Type::Timestamp), Some(Type::Date)) => {
            Ok(Some(Type::Timestamp))
        }
        (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => Ok(Some(Type::Real)),
        (Some(Type::Array(x)), Some(Type::Array(y))) => {
            let shared = unify(Some(x.ty()), Some(y.ty())).ok().flatten().and_then(Type::array);
            let wrong = || err!(Type, "{} and {} do not go together", x.ty(), y.ty());
            shared.map(Some).ok_or_else(wrong)
        }
        (Some(a), Some(b)) => Err(err!(Type, "{a} and {b} do not go together")
            .hint("convert one of them with CAST(… AS …)")),
    }
}

/// What an expression over a row is for.
pub enum Goal<'a> {
    /// It says yes or no.
    Condition,
    /// Its value goes into this column.
    Store(&'a Column),
}

/// Converts an expression to a type, if that needs no guessing.
pub fn coerce(expr: Scalar, to: Type, columns: &Columns) -> Result<Scalar> {
    match (expr.ty(columns), &expr) {
        (None, _) => {
            columns.want(&expr, to);
            Ok(expr)
        }
        (Some(from), _) if from == to => Ok(expr),
        (Some(Type::Integer | Type::Decimal), Scalar::Const(value)) if to == Type::Real => {
            Ok(Scalar::Const(cast(value, to)?))
        }
        (Some(Type::Integer | Type::Decimal), _) if to == Type::Real => {
            Ok(Scalar::Cast(Box::new(expr), to))
        }
        (Some(Type::Integer), Scalar::Const(value)) if to == Type::Decimal => {
            Ok(Scalar::Const(cast(value, to)?))
        }
        (Some(Type::Integer), _) if to == Type::Decimal => Ok(Scalar::Cast(Box::new(expr), to)),
        (Some(Type::Date), Scalar::Const(value)) if to == Type::Timestamp => {
            Ok(Scalar::Const(cast(value, to)?))
        }
        (Some(Type::Date), _) if to == Type::Timestamp => Ok(Scalar::Cast(Box::new(expr), to)),
        (_, Scalar::Const(Value::Text(text))) if matches!(to, Type::Timestamp | Type::Interval) => {
            let hint = if to == Type::Timestamp {
                "times are written as '2024-02-29 18:30:00'"
            } else {
                "intervals are written as '2 days 3 hours'"
            };
            let value = cast(&Value::Text(text.clone()), to).map_err(|error| error.hint(hint))?;
            Ok(Scalar::Const(value))
        }
        (_, Scalar::Const(value @ Value::Text(text)))
            if matches!(to, Type::Integer | Type::Real | Type::Decimal | Type::Boolean) =>
        {
            let wrong = |_| err!(Type, "'{text}' cannot stand for a value of type {to}");
            Ok(Scalar::Const(cast(value, to).map_err(wrong)?))
        }
        (_, Scalar::Const(Value::Text(text))) if to == Type::Date => match date::parse(text) {
            Some(day) => Ok(Scalar::Const(Value::Date(day))),
            None => {
                Err(err!(Type, "'{text}' is not a date").hint("dates are written as '2024-02-29'"))
            }
        },
        (_, Scalar::Const(value @ Value::Text(_))) if matches!(to, Type::Array(_)) => {
            Ok(Scalar::Const(cast(value, to)?))
        }
        // An array of integers can become one of other numbers, as an integer can.
        (Some(Type::Array(from)), _)
            if let Type::Array(of) = to
                && matches!(
                    (from.ty(), of.ty()),
                    (Type::Integer | Type::Decimal, Type::Real)
                        | (Type::Integer, Type::Decimal)
                        | (Type::Date, Type::Timestamp)
                ) =>
        {
            Ok(Scalar::Cast(Box::new(expr), to))
        }
        (Some(from), _) => Err(err!(Type, "expected {to}, found {from}")),
    }
}
