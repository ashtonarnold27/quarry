//! Expressions after binding: every name is resolved and every type fits.

use super::{ColId, Columns, Logical};
use crate::exec::func::Function;
use crate::sql::ast::BinaryOp;
use crate::value::{Type, Value};

#[derive(Clone, Debug)]
pub enum Scalar {
    Const(Value),
    /// A value that is known only when the statement runs, in a plan that is
    /// kept for several runs. The executor replaces it by a constant.
    Param(usize, Type),
    Column(ColId),
    /// A position in the row. The executor replaces every `Column` by one of
    /// these, or by `Outer`.
    Slot(usize),
    /// A value that an outer query passes to a correlated subquery.
    Outer(usize),
    Binary {
        op: BinaryOp,
        left: Box<Scalar>,
        right: Box<Scalar>,
    },
    Not(Box<Scalar>),
    Negate(Box<Scalar>),
    IsNull(Box<Scalar>),
    Like {
        expr: Box<Scalar>,
        pattern: Box<Scalar>,
        ignore_case: bool,
    },
    InList {
        expr: Box<Scalar>,
        list: Vec<Scalar>,
    },
    Case {
        branches: Vec<(Scalar, Scalar)>,
        otherwise: Box<Scalar>,
    },
    Cast(Box<Scalar>, Type),
    Call(Function, Vec<Scalar>),
    Subquery(Box<Subquery>),
    /// A subquery that the executor has a plan for.
    SubPlan(usize),
}

#[derive(Clone, Debug)]
pub struct Subquery {
    pub kind: SubqueryKind,
    pub plan: Logical,
    /// The one column of the result, except for `EXISTS`.
    pub column: Option<ColId>,
    /// The place of its physical plan, once there is one.
    pub index: Option<usize>,
}

#[derive(Clone, Debug)]
pub enum SubqueryKind {
    /// The only value of the only row, or `NULL` without rows.
    Scalar,
    Exists,
    In(Scalar),
    /// All rows, with these columns, for a [`Logical::Lateral`].
    Rows(Vec<ColId>),
}

/// Subqueries never compare as equal. That is only a missed chance to share
/// work, never a mistake.
impl PartialEq for Scalar {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            // The type matters too: 1 and 1.0 divide differently.
            (Self::Const(a), Self::Const(b)) => a.type_of() == b.type_of() && a == b,
            (Self::Param(a, _), Self::Param(b, _)) => a == b,
            (Self::Column(a), Self::Column(b)) => a == b,
            (Self::Slot(a), Self::Slot(b)) | (Self::Outer(a), Self::Outer(b)) => a == b,
            (
                Self::Binary { op: a, left: al, right: ar },
                Self::Binary { op: b, left: bl, right: br },
            ) => a == b && al == bl && ar == br,
            (Self::Not(a), Self::Not(b))
            | (Self::Negate(a), Self::Negate(b))
            | (Self::IsNull(a), Self::IsNull(b)) => a == b,
            (
                Self::Like { expr: a, pattern: ap, ignore_case: ac },
                Self::Like { expr: b, pattern: bp, ignore_case: bc },
            ) => a == b && ap == bp && ac == bc,
            (Self::InList { expr: a, list: al }, Self::InList { expr: b, list: bl }) => {
                a == b && al == bl
            }
            (
                Self::Case { branches: a, otherwise: ao },
                Self::Case { branches: b, otherwise: bo },
            ) => a == b && ao == bo,
            (Self::Cast(a, at), Self::Cast(b, bt)) => at == bt && a == b,
            (Self::Call(a, aa), Self::Call(b, ba)) => a == b && !a.is_volatile() && aa == ba,
            _ => false,
        }
    }
}

impl Scalar {
    pub fn binary(op: BinaryOp, left: Self, right: Self) -> Self {
        Self::Binary { op, left: Box::new(left), right: Box::new(right) }
    }

    pub fn negated(self) -> Self {
        Self::Not(Box::new(self))
    }

    /// Joins conditions with `AND`.
    pub fn all(conditions: Vec<Self>) -> Self {
        let joined = conditions.into_iter().reduce(|a, b| Self::binary(BinaryOp::And, a, b));
        joined.unwrap_or(Self::Const(Value::Boolean(true)))
    }

    /// Splits a condition at its `AND`s.
    pub fn conjuncts(self, out: &mut Vec<Self>) {
        match self {
            Self::Binary { op: BinaryOp::And, left, right } => {
                left.conjuncts(out);
                right.conjuncts(out);
            }
            other => out.push(other),
        }
    }

    /// The type, or none if the value can only be `NULL`.
    pub fn ty(&self, columns: &Columns) -> Option<Type> {
        match self {
            Self::Const(value) => value.type_of(),
            Self::Param(_, ty) => Some(*ty),
            Self::Column(id) => columns.get(*id).ty,
            Self::Slot(_) | Self::Outer(_) | Self::SubPlan(_) => None,
            Self::Binary { op, left, right } => match op {
                BinaryOp::Concat => Some(Type::Text),
                BinaryOp::Add
                | BinaryOp::Subtract
                | BinaryOp::Multiply
                | BinaryOp::Divide
                | BinaryOp::Modulo => match (left.ty(columns), right.ty(columns)) {
                    (Some(Type::Date), Some(Type::Date)) => Some(Type::Integer),
                    (Some(Type::Timestamp), Some(Type::Timestamp)) => Some(Type::Interval),
                    (Some(Type::Timestamp), _) | (_, Some(Type::Timestamp)) => {
                        Some(Type::Timestamp)
                    }
                    (Some(Type::Interval), _) | (_, Some(Type::Interval)) => Some(Type::Interval),
                    (Some(Type::Date), _) | (_, Some(Type::Date)) => Some(Type::Date),
                    (left, right) => left.or(right),
                },
                _ => Some(Type::Boolean),
            },
            Self::Not(_) | Self::IsNull(_) | Self::Like { .. } | Self::InList { .. } => {
                Some(Type::Boolean)
            }
            Self::Negate(expr) => expr.ty(columns),
            Self::Case { branches, otherwise } => {
                let mut results = branches.iter().map(|(_, then)| then.ty(columns));
                results.find_map(|ty| ty).or_else(|| otherwise.ty(columns))
            }
            Self::Cast(_, ty) => Some(*ty),
            Self::Call(function, args) => {
                function.returns(&args.iter().map(|a| a.ty(columns)).collect::<Vec<_>>())
            }
            Self::Subquery(subquery) => match subquery.kind {
                SubqueryKind::Scalar => subquery.column.and_then(|id| columns.get(id).ty),
                _ => Some(Type::Boolean),
            },
        }
    }

    fn for_each_part<'a>(&'a self, f: &mut dyn FnMut(&'a Self)) {
        match self {
            Self::Const(_)
            | Self::Param(..)
            | Self::Column(_)
            | Self::Slot(_)
            | Self::Outer(_)
            | Self::SubPlan(_) => {}
            Self::Binary { left, right, .. } => {
                f(left);
                f(right);
            }
            Self::Not(e) | Self::Negate(e) | Self::IsNull(e) | Self::Cast(e, _) => f(e),
            Self::Like { expr, pattern, .. } => {
                f(expr);
                f(pattern);
            }
            Self::InList { expr, list } => {
                f(expr);
                list.iter().for_each(f);
            }
            Self::Case { branches, otherwise } => {
                for (when, then) in branches {
                    f(when);
                    f(then);
                }
                f(otherwise);
            }
            Self::Call(_, args) => args.iter().for_each(f),
            Self::Subquery(subquery) => {
                if let SubqueryKind::In(expr) = &subquery.kind {
                    f(expr);
                }
            }
        }
    }

    /// Changes this expression and all of its parts, parts first. Does not
    /// enter the plans of subqueries.
    pub fn visit_mut(&mut self, f: &mut dyn FnMut(&mut Self)) {
        match self {
            Self::Const(_)
            | Self::Param(..)
            | Self::Column(_)
            | Self::Slot(_)
            | Self::Outer(_)
            | Self::SubPlan(_) => {}
            Self::Binary { left, right, .. } => {
                left.visit_mut(f);
                right.visit_mut(f);
            }
            Self::Not(e) | Self::Negate(e) | Self::IsNull(e) | Self::Cast(e, _) => e.visit_mut(f),
            Self::Like { expr, pattern, .. } => {
                expr.visit_mut(f);
                pattern.visit_mut(f);
            }
            Self::InList { expr, list } => {
                expr.visit_mut(f);
                list.iter_mut().for_each(|e| e.visit_mut(f));
            }
            Self::Case { branches, otherwise } => {
                for (when, then) in branches {
                    when.visit_mut(f);
                    then.visit_mut(f);
                }
                otherwise.visit_mut(f);
            }
            Self::Call(_, args) => args.iter_mut().for_each(|e| e.visit_mut(f)),
            Self::Subquery(subquery) => {
                if let SubqueryKind::In(expr) = &mut subquery.kind {
                    expr.visit_mut(f);
                }
            }
        }
        f(self);
    }

    pub fn any(&self, test: &dyn Fn(&Self) -> bool) -> bool {
        let mut found = test(self);
        self.for_each_part(&mut |part| found = found || part.any(test));
        found
    }

    /// The subqueries directly inside this expression.
    pub fn subqueries(&self) -> Vec<&Subquery> {
        let mut found = Vec::new();
        self.collect_subqueries(&mut found);
        found
    }

    fn collect_subqueries<'a>(&'a self, found: &mut Vec<&'a Subquery>) {
        if let Self::Subquery(subquery) = self {
            found.push(subquery);
        }
        self.for_each_part(&mut |part| part.collect_subqueries(found));
    }

    /// What the subquery of a [`Logical::Lateral`] adds to each row.
    pub fn lateral_columns(&self) -> &[ColId] {
        match self {
            Self::Subquery(subquery) => match &subquery.kind {
                SubqueryKind::Rows(columns) => columns,
                _ => &[],
            },
            _ => &[],
        }
    }

    pub fn has_subquery(&self) -> bool {
        self.any(&|e| matches!(e, Self::Subquery(_)))
    }

    pub fn is_volatile(&self) -> bool {
        self.any(&|e| matches!(e, Self::Call(function, _) if function.is_volatile()))
    }

    /// Whether it gives the same value every time.
    pub fn is_pure(&self) -> bool {
        !self.any(&|e| match e {
            Self::Call(function, _) => !function.is_pure(),
            Self::Subquery(_) => true,
            _ => false,
        })
    }

    /// Whether evaluating it could stop the query with an error. Such an
    /// expression must not run for rows that the query as written would have
    /// filtered out first.
    pub fn can_fail(&self) -> bool {
        self.any(&|e| match e {
            Self::Binary { op, .. } => matches!(
                op,
                BinaryOp::Add
                    | BinaryOp::Subtract
                    | BinaryOp::Multiply
                    | BinaryOp::Divide
                    | BinaryOp::Modulo
            ),
            Self::Negate(_) | Self::Subquery(_) => true,
            Self::Cast(_, ty) => !matches!(ty, Type::Text | Type::Real | Type::Decimal),
            Self::Call(function, _) => function.can_fail(),
            _ => false,
        })
    }

    /// Adds every column used, also by subqueries if they come from outside.
    pub fn collect_columns(&self, out: &mut Vec<ColId>) {
        match self {
            Self::Column(id) => out.push(*id),
            Self::Subquery(subquery) => out.extend(subquery.plan.free_columns()),
            _ => {}
        }
        self.for_each_part(&mut |part| part.collect_columns(out));
    }

    pub fn columns(&self) -> Vec<ColId> {
        let mut columns = Vec::new();
        self.collect_columns(&mut columns);
        columns.sort_unstable();
        columns.dedup();
        columns
    }

    /// Whether all columns that it uses are among `available`.
    pub fn uses_only(&self, available: &[ColId]) -> bool {
        self.columns().iter().all(|id| available.contains(id))
    }

    /// Replaces columns by expressions, inside subqueries too.
    pub fn substitute(&mut self, find: &dyn Fn(ColId) -> Option<Self>) {
        self.visit_mut(&mut |part| match part {
            Self::Column(id) => {
                if let Some(expr) = find(*id) {
                    *part = expr;
                }
            }
            Self::Subquery(subquery) => {
                subquery.plan.visit_all_exprs_mut(&mut |expr| {
                    expr.visit_mut(&mut |part| {
                        if let Self::Column(id) = part
                            && let Some(expr) = find(*id)
                        {
                            *part = expr;
                        }
                    });
                });
            }
            _ => {}
        });
    }

    /// The expression as SQL.
    pub fn show(&self, columns: &Columns) -> String {
        self.within(columns, 0)
    }

    fn within(&self, columns: &Columns, least: u8) -> String {
        const TIGHT: u8 = 9;
        const OPERAND: u8 = 5;
        let (own, text) = match self {
            Self::Const(value @ (Value::Real(_) | Value::Decimal(_))) => (TIGHT, value.to_string()),
            Self::Const(value) => (TIGHT, value.to_sql()),
            Self::Param(index, _) => (TIGHT, format!("${}", index + 1)),
            Self::Column(id) => (TIGHT, columns.label(*id)),
            Self::Slot(slot) => (TIGHT, format!("#{slot}")),
            Self::Outer(slot) => (TIGHT, format!("outer #{slot}")),
            Self::SubPlan(index) => (TIGHT, format!("subquery {}", index + 1)),
            Self::Binary { op, left, right } => {
                let own = op.precedence();
                let left = left.within(columns, own);
                (own, format!("{left} {} {}", op.symbol(), right.within(columns, own + 1)))
            }
            Self::Not(expr) => match &**expr {
                Self::IsNull(e) => (4, format!("{} IS NOT NULL", e.within(columns, OPERAND))),
                Self::Like { expr, pattern, ignore_case } => {
                    (4, show_like(columns, expr, pattern, *ignore_case, "NOT "))
                }
                Self::InList { expr, list } => (4, show_in(columns, expr, list, "NOT ")),
                other => (3, format!("NOT {}", other.within(columns, 3))),
            },
            Self::Negate(expr) => (8, format!("-{}", expr.within(columns, TIGHT))),
            Self::IsNull(expr) => (4, format!("{} IS NULL", expr.within(columns, OPERAND))),
            Self::Like { expr, pattern, ignore_case } => {
                (4, show_like(columns, expr, pattern, *ignore_case, ""))
            }
            Self::InList { expr, list } => (4, show_in(columns, expr, list, "")),
            Self::Case { branches, otherwise } => {
                let show = |(when, then): &(Self, Self)| {
                    format!("WHEN {} THEN {} ", when.show(columns), then.show(columns))
                };
                let branches: String = branches.iter().map(show).collect();
                (TIGHT, format!("CASE {branches}ELSE {} END", otherwise.show(columns)))
            }
            Self::Cast(expr, ty) => {
                (TIGHT, format!("{}::{}", expr.within(columns, TIGHT), ty.name().to_lowercase()))
            }
            Self::Call(function, args) => {
                let args: Vec<_> = args.iter().map(|a| a.show(columns)).collect();
                (TIGHT, format!("{}({})", function.name(), args.join(", ")))
            }
            Self::Subquery(subquery) => match &subquery.kind {
                SubqueryKind::Scalar => (TIGHT, "(subquery)".into()),
                SubqueryKind::Exists => (TIGHT, "EXISTS (subquery)".into()),
                SubqueryKind::Rows(_) => (TIGHT, "(rows)".into()),
                SubqueryKind::In(expr) => {
                    (4, format!("{} IN (subquery)", expr.within(columns, OPERAND)))
                }
            },
        };
        if own < least { format!("({text})") } else { text }
    }
}

fn show_like(columns: &Columns, expr: &Scalar, pattern: &Scalar, ci: bool, not: &str) -> String {
    let word = if ci { "ILIKE" } else { "LIKE" };
    format!("{} {not}{word} {}", expr.within(columns, 5), pattern.within(columns, 5))
}

fn show_in(columns: &Columns, expr: &Scalar, list: &[Scalar], not: &str) -> String {
    const SHOWN: usize = 8;
    let mut items: Vec<_> = list.iter().take(SHOWN).map(|e| e.show(columns)).collect();
    if list.len() > SHOWN {
        items.push(format!("… {} more", list.len() - SHOWN));
    }
    format!("{} {not}IN ({})", expr.within(columns, 5), items.join(", "))
}
