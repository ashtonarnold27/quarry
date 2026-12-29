//! Rewrites a logical plan into a cheaper one with the same result.

use super::computed::use_computed;
use super::scalar::{Scalar, Subquery, SubqueryKind};
use super::*;
use crate::exec::func::Function;
use crate::sql::ast::BinaryOp;
use crate::util::FastSet;

/// A plan as text, to show what a rule changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Sketch {
    pub name: String,
    pub detail: String,
    pub children: Vec<Sketch>,
}

impl Sketch {
    pub fn of(plan: &Logical, columns: &Columns) -> Self {
        let (name, detail) = plan.describe(columns);
        let mut children: Vec<_> = plan.inputs().iter().map(|p| Self::of(p, columns)).collect();
        plan.visit_exprs(&mut |expr| {
            for subquery in expr.subqueries() {
                let outer = columns.labels(&subquery.plan.free_columns());
                let detail = if outer.is_empty() {
                    "runs once".into()
                } else {
                    format!("runs again for each {outer}")
                };
                let children_of = vec![Self::of(&subquery.plan, columns)];
                children.push(Self { name: "Subquery".into(), detail, children: children_of });
            }
        });
        Self { name, detail, children }
    }
}

/// The plan after one rule.
#[derive(Clone, Debug)]
pub struct Step {
    pub name: &'static str,
    pub about: &'static str,
    pub plan: Sketch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleOptions {
    pub simplify: bool,
    pub decorrelate: bool,
    pub push_down: bool,
    pub prune: bool,
}

impl Default for RuleOptions {
    fn default() -> Self {
        Self { simplify: true, decorrelate: true, push_down: true, prune: true }
    }
}

/// Runs every rule once, in an order in which each one helps the next.
/// `needed` are the columns that the reader of the result wants. `steps`, if
/// given, collects how the plan looked after each rule.
pub fn optimize(
    mut plan: Logical,
    needed: &[ColId],
    columns: &mut Columns,
    options: RuleOptions,
    mut steps: Option<&mut Vec<Step>>,
) -> Logical {
    let mut note = |name, about, plan: &Logical, columns: &Columns| {
        let Some(steps) = &mut steps else { return };
        let plan = Sketch::of(plan, columns);
        if steps.last().is_none_or(|last| last.plan != plan) {
            steps.push(Step { name, about, plan });
        }
    };
    note("As written", "The query, word for word.", &plan, columns);
    if options.simplify {
        plan = simplify(plan, columns);
        note(
            "Simplify expressions",
            "Compute constants now, once, and not again for every row.",
            &plan,
            columns,
        );
    }
    if options.decorrelate {
        plan = decorrelate(plan, columns);
        note(
            "Turn subqueries into joins",
            "A join answers the subquery for all rows together, not once per row.",
            &plan,
            columns,
        );
    }
    if options.push_down {
        plan = push_down(plan, Vec::new());
        note(
            "Push filters down",
            "Drop rows as early as possible. Where a filter would drop the unmatched rows of an \
             outer join anyway, an inner join will do.",
            &plan,
            columns,
        );
        plan = infer(plan);
        note(
            "Infer filters",
            "If a = b and b = 5, then a = 5. Each table can filter by itself before the join.",
            &plan,
            columns,
        );
    }
    if columns.any_computed() {
        use_computed(&mut plan);
        note(
            "Use computed columns",
            "An index already holds this expression, so it is as good as a column.",
            &plan,
            columns,
        );
    }
    if options.prune {
        plan = prune(plan, &needed.iter().copied().collect());
        note(
            "Read only what is needed",
            "Leave out columns that nobody uses, and joins that change nothing.",
            &plan,
            columns,
        );
    }
    // The subqueries that are left are plans of their own.
    plan.visit_own_subqueries(&mut |subquery| {
        let inner = std::mem::replace(
            &mut subquery.plan,
            Logical::Values { columns: Vec::new(), rows: Vec::new() },
        );
        let needed: Vec<_> = match &subquery.kind {
            SubqueryKind::Rows(columns) => columns.clone(),
            _ => subquery.column.into_iter().collect(),
        };
        subquery.plan = optimize(inner, &needed, columns, options, None);
    });
    plan
}

impl Logical {
    /// Visits the subqueries of this plan, but not those inside of them.
    fn visit_own_subqueries(&mut self, f: &mut dyn FnMut(&mut Subquery)) {
        self.visit_exprs_mut(&mut |expr| {
            expr.visit_mut(&mut |part| {
                if let Scalar::Subquery(subquery) = part {
                    f(subquery);
                }
            });
        });
        self.for_each_input_mut(&mut |input| input.visit_own_subqueries(f));
    }

    /// The same columns, but no rows.
    fn emptied(&self) -> Self {
        Self::Values { columns: self.columns(), rows: Vec::new() }
    }
}

// Simplify.

fn simplify(mut plan: Logical, columns: &Columns) -> Logical {
    plan.visit_all_exprs_mut(&mut |expr| {
        simplify_expr(expr);
        expr.visit_mut(&mut |part| whole_numbers(part, columns));
    });
    simplify_filters(plan)
}

fn simplify_filters(plan: Logical) -> Logical {
    let mut plan = plan.map_inputs(simplify_filters);
    // Conditions inside of a subquery may soon belong to a join.
    plan.visit_exprs_mut(&mut |expr| {
        expr.visit_mut(&mut |part| {
            if let Scalar::Subquery(subquery) = part {
                let inner = std::mem::replace(
                    &mut subquery.plan,
                    Logical::Values { columns: Vec::new(), rows: Vec::new() },
                );
                subquery.plan = simplify_filters(inner);
            }
        });
    });
    match plan {
        Logical::Filter { input, predicates } => match simplify_conditions(predicates) {
            Some(predicates) => input.filter(predicates),
            None => input.emptied(),
        },
        Logical::Join { kind, left, right, on } => match simplify_conditions(on) {
            Some(on) => Logical::Join { kind, left, right, on },
            None => {
                let never = vec![Scalar::Const(Value::Boolean(false))];
                Logical::Join { kind, left, right, on: never }
            }
        },
        other => other,
    }
}

/// Splits conditions at `AND` and drops those that are always true. Gives none
/// if one of them can never be true.
fn simplify_conditions(conditions: Vec<Scalar>) -> Option<Vec<Scalar>> {
    let mut parts = Vec::new();
    for condition in conditions {
        for part in factor(only_true(condition)) {
            part.conjuncts(&mut parts);
        }
    }
    let mut kept: Vec<Scalar> = Vec::new();
    for part in parts {
        match part {
            Scalar::Const(Value::Boolean(true)) => {}
            Scalar::Const(_) => return None,
            part if kept.contains(&part) => {}
            part => kept.push(part),
        }
    }
    Some(kept)
}

/// A condition that chooses rows need not tell `NULL` from false.
fn only_true(condition: Scalar) -> Scalar {
    match condition {
        Scalar::Const(Value::Null) => Scalar::Const(Value::Boolean(false)),
        Scalar::Binary { op: op @ (BinaryOp::And | BinaryOp::Or), left, right } => {
            let mut both = Scalar::binary(op, only_true(*left), only_true(*right));
            simplify_part(&mut both);
            both
        }
        other => other,
    }
}

/// (a AND b) OR (a AND c) is a AND (b OR c), and `a` may then find its way into
/// an index or a join.
fn factor(condition: Scalar) -> Vec<Scalar> {
    if !matches!(condition, Scalar::Binary { op: BinaryOp::Or, .. }) {
        return vec![condition];
    }
    let mut branches = Vec::new();
    disjuncts(&condition, &mut branches);
    let shared: Vec<Scalar> = {
        let in_all = |part: &&Scalar| branches[1..].iter().all(|b| b.contains(part));
        branches[0].iter().filter(in_all).cloned().collect()
    };
    if shared.is_empty() || condition.is_volatile() {
        return vec![condition];
    }
    let rest = branches.into_iter().map(|mut branch| {
        branch.retain(|part| !shared.contains(part));
        Scalar::all(branch)
    });
    let mut rest = rest.reduce(|a, b| Scalar::binary(BinaryOp::Or, a, b)).unwrap_or_default();
    rest.visit_mut(&mut simplify_expr);
    let mut all = shared;
    all.push(rest);
    all
}

fn disjuncts(condition: &Scalar, out: &mut Vec<Vec<Scalar>>) {
    if let Scalar::Binary { op: BinaryOp::Or, left, right } = condition {
        disjuncts(left, out);
        disjuncts(right, out);
    } else {
        let mut parts = Vec::new();
        condition.clone().conjuncts(&mut parts);
        out.push(parts);
    }
}

/// What (a.x = 1 AND b.y = 2) OR (a.x = 3 AND b.y = 4) says about `a` alone:
/// a.x = 1 OR a.x = 3. `other` are the columns that it must not mention. Gives
/// none if some branch says nothing.
pub fn implied(condition: &Scalar, own: &[ColId], other: &[ColId]) -> Option<Scalar> {
    if !matches!(condition, Scalar::Binary { op: BinaryOp::Or, .. })
        || condition.is_volatile()
        || condition.has_subquery()
    {
        return None;
    }
    let mut branches = Vec::new();
    disjuncts(condition, &mut branches);
    let mut all: Vec<Scalar> = Vec::new();
    for mut branch in branches {
        branch.retain(|part| {
            let used = part.columns();
            used.iter().any(|id| own.contains(id)) && !used.iter().any(|id| other.contains(id))
        });
        if branch.is_empty() {
            return None;
        }
        let part = Scalar::all(branch);
        if !all.contains(&part) {
            all.push(part);
        }
    }
    all.into_iter().reduce(|a, b| Scalar::binary(BinaryOp::Or, a, b))
}

/// Simplifies an expression whose parts are simple already.
fn simplify_part(expr: &mut Scalar) {
    use BinaryOp::*;
    let truth = |e: &Scalar| match e {
        Scalar::Const(Value::Boolean(b)) => Some(*b),
        _ => None,
    };
    let is_const = |e: &Scalar| matches!(e, Scalar::Const(_));
    let is_null = |e: &Scalar| matches!(e, Scalar::Const(Value::Null));
    let null = Scalar::Const(Value::Null);
    let new = match expr {
        Scalar::Binary { op: And, left, right } => match (truth(left), truth(right)) {
            (Some(false), _) | (_, Some(false)) => Some(Scalar::Const(Value::Boolean(false))),
            (Some(true), _) => Some(std::mem::take(&mut **right)),
            (_, Some(true)) => Some(std::mem::take(&mut **left)),
            _ if is_null(left) && is_null(right) => Some(null),
            _ => None,
        },
        Scalar::Binary { op: Or, left, right } => match (truth(left), truth(right)) {
            (Some(true), _) | (_, Some(true)) => Some(Scalar::Const(Value::Boolean(true))),
            (Some(false), _) => Some(std::mem::take(&mut **right)),
            (_, Some(false)) => Some(std::mem::take(&mut **left)),
            _ if is_null(left) && is_null(right) => Some(null),
            _ => None,
        },
        Scalar::Binary { op, left, right } => {
            if is_const(left) && is_const(right) {
                fold(expr)
            } else if (is_null(left) || is_null(right)) && !matches!(op, IsDistinct | IsNotDistinct)
            {
                Some(null)
            } else if is_const(left) && op.is_comparison() {
                // Columns go on the left, so that later rules know where to look.
                let (left, right) = (std::mem::take(&mut **left), std::mem::take(&mut **right));
                Some(Scalar::binary(op.flipped(), right, left))
            } else {
                None
            }
        }
        Scalar::Not(inner) => match &mut **inner {
            Scalar::Const(_) => fold(expr),
            Scalar::Not(inner) => Some(std::mem::take(&mut **inner)),
            Scalar::Binary { op, left, right } => {
                let op = match op {
                    Eq => NotEq,
                    NotEq => Eq,
                    Less => GreaterEq,
                    LessEq => Greater,
                    Greater => LessEq,
                    GreaterEq => Less,
                    IsDistinct => IsNotDistinct,
                    IsNotDistinct => IsDistinct,
                    And => Or,
                    Or => And,
                    _ => unreachable!("NOT applies to conditions only"),
                };
                let (mut left, mut right) =
                    (std::mem::take(&mut **left), std::mem::take(&mut **right));
                if matches!(op, And | Or) {
                    left = left.negated();
                    right = right.negated();
                    simplify_part(&mut left);
                    simplify_part(&mut right);
                }
                Some(Scalar::binary(op, left, right))
            }
            _ => None,
        },
        Scalar::Negate(inner) | Scalar::Cast(inner, _) | Scalar::IsNull(inner)
            if is_const(inner) =>
        {
            fold(expr)
        }
        Scalar::Like { expr: text, pattern, ignore_case } => {
            if is_null(text) || is_null(pattern) {
                Some(null)
            } else if is_const(text) && is_const(pattern) {
                fold(expr)
            } else if let (false, Scalar::Const(Value::Text(p))) = (*ignore_case, &**pattern)
                && !p.contains(['%', '_', '\\'])
            {
                let (text, pattern) = (std::mem::take(&mut **text), std::mem::take(&mut **pattern));
                Some(Scalar::binary(Eq, text, pattern))
            } else {
                None
            }
        }
        Scalar::InList { expr: value, list } => {
            if is_null(value) {
                Some(null)
            } else if is_const(value) && list.iter().all(is_const) {
                fold(expr)
            } else if let [_] = list[..] {
                let item = list.pop().expect("there is one");
                Some(Scalar::binary(Eq, std::mem::take(&mut **value), item))
            } else {
                None
            }
        }
        Scalar::Case { branches, otherwise } => {
            branches.retain(|(when, _)| !is_null(when) && truth(when) != Some(false));
            match branches.first() {
                None => Some(std::mem::take(&mut **otherwise)),
                Some((when, _)) if truth(when) == Some(true) => Some(branches.remove(0).1),
                _ => None,
            }
        }
        Scalar::Call(function, args) => {
            if *function == Function::Coalesce {
                args.retain(|a| !is_null(a));
                match &args[..] {
                    [] => Some(null),
                    [only] => Some(only.clone()),
                    _ => None,
                }
            } else if function.is_pure() && args.iter().all(is_const) {
                fold(expr)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(new) = new {
        *expr = new;
    }
}

/// One condition in the form that all conditions of a query get.
pub fn normal(mut condition: Scalar, columns: &Columns) -> Vec<Scalar> {
    simplify_expr(&mut condition);
    condition.visit_mut(&mut |part| whole_numbers(part, columns));
    simplify_conditions(vec![condition])
        .unwrap_or_else(|| vec![Scalar::Const(Value::Boolean(false))])
}

/// An expression in the form that those of a query get.
pub fn normal_expr(mut expr: Scalar, columns: &Columns) -> Scalar {
    simplify_expr(&mut expr);
    expr.visit_mut(&mut |part| whole_numbers(part, columns));
    expr
}

fn simplify_expr(expr: &mut Scalar) {
    expr.visit_mut(&mut simplify_part);
}

/// Computes a constant. One that fails is left for the executor, which may
/// never get to it.
fn fold(expr: &Scalar) -> Option<Scalar> {
    expr.eval(&[], &NoEnv).ok().map(Scalar::Const)
}

/// An integer column compared with 5.0 had to become a decimal number first, which hides
/// it from indexes. Compare it with 5 instead.
fn whole_numbers(expr: &mut Scalar, columns: &Columns) {
    /// Up to here every whole real is one integer exactly.
    const EXACT: f64 = 9_007_199_254_740_992.0;
    let Scalar::Binary { op, left, right } = expr else { return };
    if op.is_comparison()
        && let (Scalar::Cast(inner, Type::Real | Type::Decimal), Scalar::Const(value)) =
            (&mut **left, &**right)
        && let Scalar::Column(id) = **inner
        && columns.get(id).ty == Some(Type::Integer)
        && let Some(whole) = match value {
            Value::Real(r) => (r.fract() == 0.0 && r.abs() < EXACT).then_some(*r as i64),
            Value::Decimal(d) if d.trunc() == *d => d.to_integer(),
            _ => None,
        }
    {
        let whole = Scalar::Const(Value::Integer(whole));
        *expr = Scalar::binary(*op, Scalar::Column(id), whole);
    }
}

// Subqueries.

fn decorrelate(plan: Logical, columns: &mut Columns) -> Logical {
    let mut plan = plan.map_inputs(|input| decorrelate(input, columns));
    plan.visit_exprs_mut(&mut |expr| {
        expr.visit_mut(&mut |part| {
            if let Scalar::Subquery(subquery) = part {
                let inner = std::mem::replace(
                    &mut subquery.plan,
                    Logical::Values { columns: Vec::new(), rows: Vec::new() },
                );
                subquery.plan = decorrelate(inner, columns);
            }
        });
    });
    match plan {
        Logical::Filter { mut input, predicates } => {
            let mut kept = Vec::new();
            for predicate in predicates {
                match semi_join(&mut input, predicate) {
                    None => {}
                    Some(mut predicate) => {
                        join_scalars(&mut input, &mut predicate, columns);
                        kept.push(predicate);
                    }
                }
            }
            input.filter(kept)
        }
        Logical::Project { mut input, mut exprs } => {
            for (_, expr) in &mut exprs {
                join_scalars(&mut input, expr, columns);
            }
            Logical::Project { input, exprs }
        }
        Logical::Lateral { input, rows, outer } => join_rows(input, rows, outer, columns),
        other => other,
    }
}

/// Turns a lateral subquery into a plain join, if it can.
fn join_rows(input: Box<Logical>, rows: Scalar, outer: bool, columns: &mut Columns) -> Logical {
    let Scalar::Subquery(subquery) = &rows else { unreachable!("it is always a subquery") };
    if let Some((right, on)) = pull_up(subquery.plan.clone(), false) {
        let kind = if outer { JoinType::Left } else { JoinType::Inner };
        return Logical::Join { kind, left: input, right: Box::new(right), on };
    }
    // An aggregate gives one row for each row of the input, whatever it finds.
    if let Logical::Project { input: inner, exprs } = &subquery.plan
        && !exprs.iter().any(|(_, expr)| expr.has_subquery())
        && let Logical::Aggregate { input: source, groups, aggregates, .. } = &**inner
        && groups.is_empty()
        && let Some((right, on, counts)) =
            unnest_aggregate(source, aggregates, &subquery.plan.free_columns(), columns)
    {
        let mut all: Vec<_> =
            input.columns().into_iter().map(|id| (id, Scalar::Column(id))).collect();
        all.extend(exprs.iter().cloned().map(|(id, mut expr)| {
            or_zero(&mut expr, &counts);
            (id, expr)
        }));
        let kind = JoinType::Left;
        let join = Logical::Join { kind, left: input, right: Box::new(right), on };
        return Logical::Project { input: Box::new(join), exprs: all };
    }
    Logical::Lateral { input, rows, outer }
}

/// Turns `EXISTS` or `IN` into a join. Gives the predicate back if it cannot.
fn semi_join(input: &mut Box<Logical>, predicate: Scalar) -> Option<Scalar> {
    let (subquery, kind) = match &predicate {
        Scalar::Subquery(subquery) => (subquery, JoinType::Semi),
        Scalar::Not(inner) => match &**inner {
            Scalar::Subquery(subquery) => (subquery, JoinType::Anti),
            _ => return Some(predicate),
        },
        _ => return Some(predicate),
    };
    let Some((inner, mut on)) = pull_up(subquery.plan.clone(), true) else {
        return Some(predicate);
    };
    match &subquery.kind {
        SubqueryKind::Scalar | SubqueryKind::Rows(_) => return Some(predicate),
        // Without a link to the outer row there is one answer for all rows.
        SubqueryKind::Exists if on.is_empty() => return Some(predicate),
        SubqueryKind::Exists => {}
        SubqueryKind::In(value) => {
            let column = subquery.column.expect("IN has a column");
            if kind == JoinType::Anti {
                // `x NOT IN (…, NULL)` is never true. A join cannot express
                // that, so both sides must be free of NULL.
                let known = |plan: &Logical, expr: &Scalar| match expr {
                    Scalar::Column(id) => never_null(plan).contains(id),
                    Scalar::Const(value) => !value.is_null(),
                    _ => false,
                };
                if !known(input, value) || !known(&inner, &Scalar::Column(column)) {
                    return Some(predicate);
                }
            }
            on.push(Scalar::binary(BinaryOp::Eq, value.clone(), Scalar::Column(column)));
        }
    }
    let left = std::mem::replace(input, Box::new(inner.emptied()));
    **input = Logical::Join { kind, left, right: Box::new(inner), on };
    None
}

/// Takes the conditions that mention outer columns out of a subquery, so that
/// they can become join conditions. `any_order` says that neither the number
/// nor the order of the rows matters.
fn pull_up(plan: Logical, any_order: bool) -> Option<(Logical, Vec<Scalar>)> {
    let free = plan.free_columns();
    if free.is_empty() {
        return Some((plan, Vec::new()));
    }
    let is_free = |expr: &Scalar| expr.columns().iter().any(|id| free.contains(id));
    match plan {
        Logical::Filter { input, predicates } => {
            let (mut out, kept): (Vec<_>, Vec<_>) = predicates.into_iter().partition(is_free);
            if out.iter().any(Scalar::has_subquery) {
                return None;
            }
            let (input, inner) = pull_up(*input, any_order)?;
            out.extend(inner);
            Some((input.filter(kept), out))
        }
        Logical::Project { input, mut exprs } => {
            if exprs.iter().any(|(_, expr)| is_free(expr)) {
                return None;
            }
            let (input, out) = pull_up(*input, any_order)?;
            expose(&mut exprs, &input, &out);
            Some((Logical::Project { input: Box::new(input), exprs }, out))
        }
        Logical::Join { kind: JoinType::Inner, left, right, on } => {
            let (mut out, kept): (Vec<_>, Vec<_>) = on.into_iter().partition(is_free);
            if out.iter().any(Scalar::has_subquery) {
                return None;
            }
            let (left, l) = pull_up(*left, any_order)?;
            let (right, r) = pull_up(*right, any_order)?;
            out.extend(l.into_iter().chain(r));
            let (left, right) = (Box::new(left), Box::new(right));
            Some((Logical::Join { kind: JoinType::Inner, left, right, on: kept }, out))
        }
        Logical::Join {
            kind: kind @ (JoinType::Left | JoinType::Semi | JoinType::Anti),
            left,
            right,
            on,
        } if !on.iter().any(is_free) && right.free_columns().is_empty() => {
            let (left, out) = pull_up(*left, any_order)?;
            Some((Logical::Join { kind, left: Box::new(left), right, on }, out))
        }
        // Duplicates make no difference to a semi join.
        Logical::Aggregate { input, aggregates, groups, always }
            if any_order
                && aggregates.is_empty()
                && always.is_empty()
                && groups.iter().all(|(id, e)| *e == Scalar::Column(*id)) =>
        {
            pull_up(*input, any_order)
        }
        Logical::Sort { input, .. } if any_order => pull_up(*input, any_order),
        _ => None,
    }
}

/// Lets the columns that pulled up conditions need pass through a projection.
fn expose(exprs: &mut Vec<(ColId, Scalar)>, input: &Logical, conditions: &[Scalar]) {
    let available = input.columns();
    for id in conditions.iter().flat_map(Scalar::columns) {
        if available.contains(&id) && !exprs.iter().any(|(other, _)| *other == id) {
            exprs.push((id, Scalar::Column(id)));
        }
    }
}

/// Replaces correlated scalar subqueries by columns of a join.
fn join_scalars(input: &mut Box<Logical>, expr: &mut Scalar, columns: &mut Columns) {
    expr.visit_mut(&mut |part| {
        if let Scalar::Subquery(subquery) = part
            && matches!(subquery.kind, SubqueryKind::Scalar)
            && let Some((right, on, value)) = unnest_scalar(subquery, columns)
        {
            let left = std::mem::replace(input, Box::new(right.emptied()));
            **input = Logical::Join { kind: JoinType::Left, left, right: Box::new(right), on };
            *part = value;
        }
    });
}

/// A subquery such as `(SELECT max(x) FROM t WHERE t.k = outer.k)` becomes
/// `SELECT k, max(x) FROM t GROUP BY k`, to be joined on `k`.
fn unnest_scalar(
    subquery: &Subquery,
    columns: &mut Columns,
) -> Option<(Logical, Vec<Scalar>, Scalar)> {
    let free = subquery.plan.free_columns();
    let wanted = subquery.column?;
    let Logical::Project { input, exprs } = &subquery.plan else { return None };
    let value = exprs.iter().find(|(id, _)| *id == wanted).map(|(_, expr)| expr.clone())?;
    if free.is_empty() || value.has_subquery() || value.columns().iter().any(|c| free.contains(c)) {
        return None;
    }
    if let Logical::Aggregate { input, groups, aggregates, .. } = &**input
        && groups.is_empty()
    {
        let (plan, on, counts) = unnest_aggregate(input, aggregates, &free, columns)?;
        let mut value = value;
        or_zero(&mut value, &counts);
        return Some((plan, on, value));
    }
    // Without an aggregate it must be certain that one row at most matches.
    let (inner, conditions) = pull_up((**input).clone(), false)?;
    let mut own = Vec::new();
    for condition in &conditions {
        if let Some((Scalar::Column(id), _)) = split_equality(condition.clone(), &free) {
            own.push(id);
        }
    }
    // The value must be NULL when nothing matches, and only a plain column is
    // certain to be.
    (is_unique(&inner, &own) && matches!(value, Scalar::Column(_)))
        .then_some((inner, conditions, value))
}

/// Aggregates that depend on an outer row become groups, one for each value that
/// the outer row can have. Gives the grouped plan, how to join it, and the
/// aggregates that are 0 where the join finds no group.
fn unnest_aggregate(
    input: &Logical,
    aggregates: &[(ColId, Aggregate)],
    free: &[ColId],
    columns: &mut Columns,
) -> Option<(Logical, Vec<Scalar>, Vec<ColId>)> {
    let own = |a: &Aggregate| {
        let order = a.order.iter().map(|key| &key.expr);
        let mut parts = a.arg.iter().chain(&a.filter).chain(order);
        parts.all(|e| !e.columns().iter().any(|id| free.contains(id)))
    };
    if !aggregates.iter().all(|(_, a)| own(a)) {
        return None;
    }
    let (inner, conditions) = pull_up(input.clone(), false)?;
    let mut groups: Vec<(ColId, Scalar)> = Vec::new();
    let mut on = Vec::new();
    for condition in conditions {
        let (own, outer) = split_equality(condition, free)?;
        let id = match groups.iter().find(|(_, group)| *group == own) {
            Some((id, _)) => *id,
            None => {
                let id = match &own {
                    Scalar::Column(id) => *id,
                    _ => columns.add(own.show(columns), own.ty(columns)),
                };
                groups.push((id, own));
                id
            }
        };
        on.push(Scalar::binary(BinaryOp::Eq, outer, Scalar::Column(id)));
    }
    let is_count = |a: &Aggregate| {
        matches!(a.function, AggregateFunction::Count | AggregateFunction::CountRows)
    };
    let counts = aggregates.iter().filter(|(_, a)| is_count(a)).map(|(id, _)| *id).collect();
    let (input, aggregates) = (Box::new(inner), aggregates.to_vec());
    let plan = Logical::Aggregate { input, groups, aggregates, always: Vec::new() };
    Some((plan, on, counts))
}

/// A row without a group gets NULL from the join. That is right for every
/// aggregate but one: the count of nothing is 0.
fn or_zero(value: &mut Scalar, counts: &[ColId]) {
    value.substitute(&|id| {
        let zero = Scalar::Const(Value::Integer(0));
        let args = vec![Scalar::Column(id), zero];
        counts.contains(&id).then_some(Scalar::Call(Function::Coalesce, args))
    });
}

/// Splits `own = outer` into its sides, whichever way round it was written.
fn split_equality(condition: Scalar, free: &[ColId]) -> Option<(Scalar, Scalar)> {
    let Scalar::Binary { op: BinaryOp::Eq, left, right } = condition else { return None };
    let outer = |expr: &Scalar| expr.uses_only(free);
    let own = |expr: &Scalar| {
        let columns = expr.columns();
        !columns.is_empty() && columns.iter().all(|id| !free.contains(id))
    };
    if own(&left) && outer(&right) {
        Some((*left, *right))
    } else if own(&right) && outer(&left) {
        Some((*right, *left))
    } else {
        None
    }
}

/// Whether no two rows agree on all of these columns.
fn is_unique(plan: &Logical, by: &[ColId]) -> bool {
    match plan {
        Logical::Filter { input, .. } | Logical::Sort { input, .. } => is_unique(input, by),
        Logical::Project { input, exprs } => {
            let passed =
                exprs.iter().filter(|(id, e)| by.contains(id) && *e == Scalar::Column(*id));
            is_unique(input, &passed.map(|(id, _)| *id).collect::<Vec<_>>())
        }
        Logical::Aggregate { groups, .. } => groups.iter().all(|(id, _)| by.contains(id)),
        Logical::Scan { table, columns: scanned, .. } => {
            let has = |key: &[usize]| {
                let found = |k: &usize| scanned.iter().any(|(i, id)| i == k && by.contains(id));
                !key.is_empty() && key.iter().all(found)
            };
            has(&table.primary_key) || table.indexes.iter().any(|i| i.is_key() && has(&i.columns))
        }
        _ => false,
    }
}

/// Columns that cannot be `NULL` in the result.
fn never_null(plan: &Logical) -> Vec<ColId> {
    let rejected = |mut known: Vec<ColId>, conditions: &[Scalar]| {
        for condition in conditions {
            known.extend(
                condition.columns().into_iter().filter(|id| rejects_null(condition, &[*id])),
            );
        }
        known
    };
    match plan {
        Logical::Scan { table, columns, rowid, .. } => {
            let sure = columns.iter().filter(|(i, _)| table.at(*i).not_null);
            sure.map(|(_, id)| *id).chain(*rowid).collect()
        }
        Logical::Series { column, .. } => vec![*column],
        Logical::Unnest { columns, args } => columns[args.len()..].to_vec(),
        Logical::Filter { input, predicates } => rejected(never_null(input), predicates),
        Logical::Sort { input, .. }
        | Logical::Limit { input, .. }
        | Logical::Window { input, .. } => never_null(input),
        Logical::Project { input, exprs } => {
            let known = never_null(input);
            let sure = exprs.iter().filter(|(_, expr)| match expr {
                Scalar::Column(id) => known.contains(id),
                Scalar::Const(value) => !value.is_null(),
                _ => false,
            });
            sure.map(|(id, _)| *id).collect()
        }
        Logical::Join { kind, left, right, on } => match kind {
            JoinType::Inner => {
                let mut known = never_null(left);
                known.extend(never_null(right));
                rejected(known, on)
            }
            JoinType::Full => Vec::new(),
            _ => never_null(left),
        },
        Logical::Aggregate { input, groups, .. } => {
            let known = never_null(input);
            let sure = groups
                .iter()
                .filter(|(_, e)| matches!(e, Scalar::Column(id) if known.contains(id)));
            sure.map(|(id, _)| *id).collect()
        }
        _ => Vec::new(),
    }
}

/// Whether a condition cannot be true if all of these columns are `NULL`.
pub fn rejects_null(condition: &Scalar, columns: &[ColId]) -> bool {
    if condition.has_subquery() || !condition.columns().iter().any(|id| columns.contains(id)) {
        return false;
    }
    let mut condition = condition.clone();
    condition.substitute(&|id| columns.contains(&id).then(Scalar::default));
    simplify_expr(&mut condition);
    matches!(condition, Scalar::Const(Value::Null | Value::Boolean(false)))
}

// Filters.

/// Moves conditions as far down as they can go. `above` holds those that the
/// nodes above hand down.
fn push_down(plan: Logical, mut above: Vec<Scalar>) -> Logical {
    match plan {
        Logical::Filter { input, predicates } => {
            // A random condition must run exactly where it was written.
            let (stay, go): (Vec<_>, Vec<_>) =
                predicates.into_iter().partition(Scalar::is_volatile);
            if stay.is_empty() {
                above.extend(go);
                return push_down(*input, above);
            }
            push_down(*input, go).filter(stay).filter(above)
        }
        Logical::Project { input, exprs } => {
            let simple = |id: &ColId| {
                let expr = exprs.iter().find(|(other, _)| other == id);
                expr.is_none_or(|(_, e)| !e.has_subquery() && !e.is_volatile())
            };
            let (go, stay): (Vec<_>, Vec<_>) =
                above.into_iter().partition(|p| p.columns().iter().all(simple));
            let go = go.into_iter().map(|mut predicate| {
                predicate.substitute(&|id| {
                    exprs.iter().find(|(other, _)| *other == id).map(|(_, e)| e.clone())
                });
                simplify_expr(&mut predicate);
                predicate
            });
            let input = Box::new(push_down(*input, go.collect()));
            Logical::Project { input, exprs }.filter(stay)
        }
        Logical::Join { kind, left, right, on } => push_into_join(kind, *left, *right, on, above),
        Logical::Aggregate { input, groups, aggregates, always } => {
            let ids: Vec<_> = groups.iter().map(|(id, _)| *id).collect();
            // Without groups there is a row even if no row goes in, so a
            // filter above is not the same as one below.
            let (go, stay): (Vec<_>, Vec<_>) = above
                .into_iter()
                .partition(|p| always.is_empty() && !p.columns().is_empty() && p.uses_only(&ids));
            let go = go.into_iter().map(|mut predicate| {
                predicate.substitute(&|id| {
                    groups.iter().find(|(other, _)| *other == id).map(|(_, e)| e.clone())
                });
                predicate
            });
            let input = Box::new(push_down(*input, go.collect()));
            Logical::Aggregate { input, groups, aggregates, always }.filter(stay)
        }
        Logical::Lateral { input, mut rows, outer } => {
            let made = rows.lateral_columns().to_vec();
            let (go, mut stay): (Vec<_>, Vec<_>) = above.into_iter().partition(|p| {
                let used = p.columns();
                !p.is_volatile() && !used.iter().any(|id| made.contains(id))
            });
            // The subquery can filter its own rows, and use an index for it.
            if !outer && let Scalar::Subquery(subquery) = &mut rows {
                let (inside, left): (Vec<_>, Vec<_>) =
                    stay.into_iter().partition(|p| !p.is_volatile() && !p.has_subquery());
                stay = left;
                let none = Logical::Values { columns: Vec::new(), rows: Vec::new() };
                subquery.plan = std::mem::replace(&mut subquery.plan, none).filter(inside);
            }
            let input = Box::new(push_down(*input, go));
            Logical::Lateral { input, rows, outer }.filter(stay)
        }
        Logical::Window { input, calls } => {
            // Whole partitions may go, but no single row of one.
            let in_all = |id: &ColId| {
                calls.iter().all(|(_, call)| call.partition.contains(&Scalar::Column(*id)))
            };
            let (go, stay): (Vec<_>, Vec<_>) = above
                .into_iter()
                .partition(|p| !p.columns().is_empty() && p.columns().iter().all(in_all));
            let input = Box::new(push_down(*input, go));
            Logical::Window { input, calls }.filter(stay)
        }
        Logical::Sort { input, keys } => {
            Logical::Sort { input: Box::new(push_down(*input, above)), keys }
        }
        Logical::Union { inputs, columns } => {
            let push = |(plan, ids): (Logical, Vec<ColId>)| {
                let own = above.iter().map(|p| translate(p, &columns, &ids)).collect();
                (push_down(plan, own), ids)
            };
            let inputs = inputs.into_iter().map(push).collect();
            Logical::Union { inputs, columns }
        }
        Logical::SetOp { op, all, left, right, columns } => {
            let push = |(plan, ids): (Box<Logical>, Vec<ColId>)| {
                let own = above.iter().map(|p| translate(p, &columns, &ids)).collect();
                (Box::new(push_down(*plan, own)), ids)
            };
            Logical::SetOp { op, all, left: push(left), right: push(right), columns }
        }
        other => other.map_inputs(|input| push_down(input, Vec::new())).filter(above),
    }
}

/// Rewrites a condition on the columns of a union for one of its inputs.
fn translate(predicate: &Scalar, from: &[ColId], to: &[ColId]) -> Scalar {
    let mut predicate = predicate.clone();
    predicate.substitute(&|id| {
        from.iter().position(|other| *other == id).map(|i| Scalar::Column(to[i]))
    });
    predicate
}

fn push_into_join(
    mut kind: JoinType,
    mut left: Logical,
    mut right: Logical,
    mut on: Vec<Scalar>,
    mut above: Vec<Scalar>,
) -> Logical {
    let (mut l, mut r) = (left.columns(), right.columns());
    // Rows that an outer join fills up with NULL may be filtered out right
    // after. Then there was no need to make them.
    if matches!(kind, JoinType::Left | JoinType::Full) {
        let drops_unmatched_left = above.iter().any(|p| rejects_null(p, &r));
        let drops_unmatched_right =
            kind == JoinType::Left || above.iter().any(|p| rejects_null(p, &l));
        kind = match (drops_unmatched_left, drops_unmatched_right) {
            (true, true) => JoinType::Inner,
            (false, true) => JoinType::Left,
            (true, false) => {
                std::mem::swap(&mut left, &mut right);
                std::mem::swap(&mut l, &mut r);
                JoinType::Left
            }
            (false, false) => JoinType::Full,
        };
    }
    let only = |list: &mut Vec<Scalar>, columns: &[ColId], other: &[ColId]| {
        let mut taken = Vec::new();
        list.retain(|p| {
            let used = p.columns();
            // A condition on an outer query's columns alone can go anywhere.
            let fits = !p.is_volatile()
                && used.iter().any(|id| columns.contains(id))
                && !used.iter().any(|id| other.contains(id));
            if fits {
                taken.push(p.clone());
            }
            !fits
        });
        taken
    };
    let (mut to_left, mut to_right) = (Vec::new(), Vec::new());
    match kind {
        JoinType::Inner => {
            on.append(&mut above);
            to_left = only(&mut on, &l, &r);
            to_right = only(&mut on, &r, &l);
        }
        JoinType::Left => {
            to_left = only(&mut above, &l, &r);
            to_right = only(&mut on, &r, &l);
        }
        JoinType::Semi => {
            to_left = std::mem::take(&mut above);
            to_left.extend(only(&mut on, &l, &r));
            to_right = only(&mut on, &r, &l);
        }
        JoinType::Anti => {
            to_left = std::mem::take(&mut above);
            to_right = only(&mut on, &r, &l);
        }
        JoinType::Full => {}
    }
    for condition in &on {
        if matches!(kind, JoinType::Inner | JoinType::Semi) {
            to_left.extend(implied(condition, &l, &r));
        }
        if kind != JoinType::Full {
            to_right.extend(implied(condition, &r, &l));
        }
    }
    let left = Box::new(push_down(left, to_left));
    let right = Box::new(push_down(right, to_right));
    Logical::Join { kind, left, right, on }.filter(above)
}

/// The tables and conditions of inner joins that hang together.
fn gather<'a>(plan: &'a Logical, equal: &mut Vec<(ColId, ColId)>, fixed: &mut Vec<&'a Scalar>) {
    match plan {
        Logical::Join { kind: JoinType::Inner, left, right, on } => {
            for condition in on {
                if let Scalar::Binary { op: BinaryOp::Eq, left, right } = condition
                    && let (Scalar::Column(a), Scalar::Column(b)) = (&**left, &**right)
                {
                    equal.push((*a, *b));
                }
            }
            gather(left, equal, fixed);
            gather(right, equal, fixed);
        }
        Logical::Filter { input, predicates } => {
            fixed.extend(predicates);
            gather(input, equal, fixed);
        }
        _ => {}
    }
}

fn infer(mut plan: Logical) -> Logical {
    if matches!(plan, Logical::Join { kind: JoinType::Inner, .. }) {
        let (mut equal, mut fixed) = (Vec::new(), Vec::new());
        gather(&plan, &mut equal, &mut fixed);
        let mut new: Vec<Scalar> = Vec::new();
        for (condition, _) in fixed.iter().zip(0..100) {
            let used = condition.columns();
            let [id] = used[..] else { continue };
            if condition.has_subquery() || condition.is_volatile() {
                continue;
            }
            for other in equal_to(id, &equal) {
                let mut copy = (*condition).clone();
                copy.substitute(&|c| (c == id).then_some(Scalar::Column(other)));
                if !fixed.contains(&&copy) && !new.contains(&copy) {
                    new.push(copy);
                }
            }
        }
        if !new.is_empty() {
            plan = push_down(plan, new);
        }
    }
    infer_below(plan)
}

/// Goes on below a group of joins, without looking at the same group again.
fn infer_below(plan: Logical) -> Logical {
    if matches!(plan, Logical::Join { kind: JoinType::Inner, .. }) {
        plan.map_inputs(infer_below)
    } else {
        plan.map_inputs(infer)
    }
}

/// The other columns that must have the same value.
pub fn equal_to(id: ColId, equal: &[(ColId, ColId)]) -> Vec<ColId> {
    let mut class = vec![id];
    let mut at = 0;
    while at < class.len() {
        for (a, b) in equal {
            for (from, to) in [(a, b), (b, a)] {
                if *from == class[at] && !class.contains(to) {
                    class.push(*to);
                }
            }
        }
        at += 1;
    }
    class.remove(0);
    class
}

// Columns.

fn prune(plan: Logical, needed: &FastSet<ColId>) -> Logical {
    let used = |plan: &Logical| {
        let mut used = needed.clone();
        plan.visit_exprs(&mut |expr| used.extend(expr.columns()));
        used
    };
    match plan {
        Logical::Scan { table, alias, mut columns, rowid } => {
            columns.retain(|(_, id)| needed.contains(id));
            let rowid = rowid.filter(|id| needed.contains(id));
            Logical::Scan { table, alias, columns, rowid }
        }
        Logical::Project { input, mut exprs } => {
            exprs.retain(|(id, _)| needed.contains(id));
            let mut used = FastSet::default();
            exprs.iter().for_each(|(_, expr)| used.extend(expr.columns()));
            let input = prune(*input, &used);
            if exprs.iter().all(|(id, expr)| *expr == Scalar::Column(*id)) {
                return input;
            }
            Logical::Project { input: Box::new(input), exprs }
        }
        Logical::Aggregate { input, groups, mut aggregates, always } => {
            let had = !aggregates.is_empty();
            aggregates.retain(|(id, _)| needed.contains(id));
            if had && aggregates.is_empty() && groups.is_empty() {
                // There is always exactly one row.
                return Logical::Values { columns: Vec::new(), rows: vec![Vec::new()] };
            }
            let mut plan = Logical::Aggregate { input, groups, aggregates, always };
            let mut used = FastSet::default();
            plan.visit_exprs(&mut |expr| used.extend(expr.columns()));
            plan.for_each_input_mut(&mut |input| {
                let owned = std::mem::replace(input, input.emptied());
                *input = prune(owned, &used);
            });
            plan
        }
        Logical::Window { input, mut calls } => {
            calls.retain(|(id, _)| needed.contains(id));
            if calls.is_empty() {
                return prune(*input, needed);
            }
            let mut used = needed.clone();
            let plan = Logical::Window { input, calls };
            plan.visit_exprs(&mut |expr| used.extend(expr.columns()));
            plan.map_inputs(|input| prune(input, &used))
        }
        Logical::Lateral { input, mut rows, outer } => {
            if let Scalar::Subquery(subquery) = &mut rows
                && let SubqueryKind::Rows(columns) = &mut subquery.kind
            {
                columns.retain(|id| needed.contains(id));
            }
            let plan = Logical::Lateral { input, rows, outer };
            let used = used(&plan);
            plan.map_inputs(|input| prune(input, &used))
        }
        Logical::Join { kind: JoinType::Left, left, right, on }
            if adds_nothing(&right, &on, needed) =>
        {
            prune(*left, needed)
        }
        Logical::Union { inputs, columns } => {
            let keep: Vec<bool> = columns.iter().map(|id| needed.contains(id)).collect();
            let kept = |ids: Vec<ColId>| -> Vec<ColId> {
                ids.into_iter().zip(&keep).filter(|(_, k)| **k).map(|(id, _)| id).collect()
            };
            let prune_input = |(plan, ids): (Logical, Vec<ColId>)| {
                let ids = kept(ids);
                (prune(plan, &ids.iter().copied().collect()), ids)
            };
            let inputs = inputs.into_iter().map(prune_input).collect();
            Logical::Union { inputs, columns: kept(columns) }
        }
        Logical::SetOp { op, all, left, right, columns } => {
            let whole = |(plan, ids): (Box<Logical>, Vec<ColId>)| {
                (Box::new(prune(*plan, &ids.iter().copied().collect())), ids)
            };
            Logical::SetOp { op, all, left: whole(left), right: whole(right), columns }
        }
        Logical::Recursive { id, columns, base, step, all } => {
            let whole = |(plan, ids): (Box<Logical>, Vec<ColId>)| {
                (Box::new(prune(*plan, &ids.iter().copied().collect())), ids)
            };
            Logical::Recursive { id, columns, base: whole(base), step: whole(step), all }
        }
        other => {
            let used = used(&other);
            other.map_inputs(|input| prune(input, &used))
        }
    }
}

/// A left join is useless if nobody reads its right side and no row of the
/// left can match twice.
fn adds_nothing(right: &Logical, on: &[Scalar], needed: &FastSet<ColId>) -> bool {
    let columns = right.columns();
    if columns.iter().any(|id| needed.contains(id)) {
        return false;
    }
    let mut keys = Vec::new();
    for condition in on {
        if let Scalar::Binary { op: BinaryOp::Eq, left, right } = condition {
            for (own, other) in [(left, right), (right, left)] {
                if let Scalar::Column(id) = **own
                    && columns.contains(&id)
                    && !other.columns().iter().any(|c| columns.contains(c))
                {
                    keys.push(id);
                }
            }
        }
    }
    is_unique(right, &keys)
}
