//! Rows of values, such as `(year, month) < (2024, 5)`, and comparisons with
//! `ANY` or `ALL` rows of a query.
//!
//! They are another way to write conditions on single values, and turn into
//! those before anything is bound. So nothing else has to know them.

use crate::error::{Result, Span, err};
use crate::sql::ast::*;
use crate::value::Value;

/// The same condition without rows of values, if it has any.
pub fn expand(expr: &Expr) -> Result<Option<Expr>> {
    let expanded = match &expr.kind {
        ExprKind::Binary { op, left, right } if is_row(left) || is_row(right) => {
            compare(*op, left, right)?
        }
        ExprKind::Between { expr: value, low, high, negated } if is_row(value) => {
            let above = compare(BinaryOp::GreaterEq, value, low)?;
            let below = compare(BinaryOp::LessEq, value, high)?;
            not(binary(BinaryOp::And, above, below), *negated)
        }
        ExprKind::InList { expr: value, list, negated } if is_row(value) => {
            let mut any = literal(false, expr);
            for (i, item) in list.iter().enumerate() {
                let same = compare(BinaryOp::Eq, value, item)?;
                any = if i == 0 { same } else { binary(BinaryOp::Or, any, same) };
            }
            not(any, *negated)
        }
        ExprKind::InQuery { expr: value, query, negated } if is_row(value) => {
            let ExprKind::Row(values) = &value.kind else { unreachable!("just looked") };
            not(found_in(BinaryOp::Eq, values, query, value.span), *negated)
        }
        ExprKind::Quantified { op, all, expr: value, query } => {
            let op = if *all { op.opposite() } else { *op };
            let one = std::slice::from_ref(&**value);
            let values = if let ExprKind::Row(values) = &value.kind { values } else { one };
            if !matches!(op, BinaryOp::Eq) && values.len() > 1 {
                return Err(err!(Unsupported, "a row of values can only be = ANY or <> ALL"));
            }
            // It holds for all if there is none for which it does not.
            not(found_in(op, values, query, value.span), *all)
        }
        _ => return Ok(None),
    };
    Ok(Some(Expr { kind: expanded.kind, span: expr.span }))
}

fn is_row(expr: &Expr) -> bool {
    matches!(expr.kind, ExprKind::Row(_))
}

fn binary(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    let span = left.span;
    Expr { kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) }, span }
}

fn not(expr: Expr, negated: bool) -> Expr {
    let span = expr.span;
    if negated {
        Expr { kind: ExprKind::Unary { op: UnaryOp::Not, expr: Box::new(expr) }, span }
    } else {
        expr
    }
}

fn literal(truth: bool, at: &Expr) -> Expr {
    Expr { kind: ExprKind::Literal(Value::Boolean(truth)), span: at.span }
}

fn compare(op: BinaryOp, left: &Expr, right: &Expr) -> Result<Expr> {
    let (ExprKind::Row(ours), ExprKind::Row(theirs)) = (&left.kind, &right.kind) else {
        let other = if is_row(left) { right } else { left };
        return Err(err!(Type, "a row of values compares only with another one").at(other.span));
    };
    if ours.len() != theirs.len() {
        return Err(err!(Type, "{} values against {}", ours.len(), theirs.len()).at(right.span));
    }
    let each = |op| ours.iter().zip(theirs).map(move |(a, b)| binary(op, a.clone(), b.clone()));
    let join =
        |op, how| each(op).reduce(|all, next| binary(how, all, next)).expect("a row has values");
    let strict = match op {
        BinaryOp::Eq | BinaryOp::IsNotDistinct => return Ok(join(op, BinaryOp::And)),
        BinaryOp::NotEq | BinaryOp::IsDistinct => return Ok(join(op, BinaryOp::Or)),
        BinaryOp::Less | BinaryOp::LessEq => BinaryOp::Less,
        BinaryOp::Greater | BinaryOp::GreaterEq => BinaryOp::Greater,
        _ => {
            let symbol = op.symbol();
            return Err(err!(Type, "{symbol} does not work on rows of values").at(left.span));
        }
    };
    let loose = if strict == BinaryOp::Less { BinaryOp::LessEq } else { BinaryOp::GreaterEq };
    // The last value decides if all before it are equal. The first part of
    // `a <= x AND (a < x OR b < y)` says nothing new, but an index can use it.
    let mut pairs = ours.iter().zip(theirs).rev();
    let (a, b) = pairs.next().expect("a row has values");
    let mut result = binary(op, a.clone(), b.clone());
    for (a, b) in pairs {
        let with = |op| binary(op, a.clone(), b.clone());
        let equal = binary(BinaryOp::And, with(BinaryOp::Eq), result);
        let either = binary(BinaryOp::Or, with(strict), equal);
        result = binary(BinaryOp::And, with(loose), either);
    }
    Ok(result)
}

/// `(a, b) IN (query)` is true if the query has a row with these values. If it
/// has none, but one that might be the same if a `NULL` were known, the answer
/// is `NULL`. The same goes for other comparisons.
fn found_in(op: BinaryOp, values: &[Expr], query: &Query, span: Span) -> Expr {
    let null = Expr { kind: ExprKind::Literal(Value::Null), span };
    let perhaps = binary(BinaryOp::And, has_row(op, values, query, span, true), null);
    binary(BinaryOp::Or, has_row(op, values, query, span, false), perhaps)
}

fn has_row(op: BinaryOp, values: &[Expr], query: &Query, span: Span, perhaps: bool) -> Expr {
    // No other name can look like these.
    let table = Ident::new("(row)");
    let columns: Vec<_> = (1..=values.len()).map(|i| Ident::new(format!("({i})"))).collect();
    let same = values.iter().zip(&columns).map(|(value, name)| {
        let kind = ExprKind::Column { table: Some(table.clone()), name: name.clone() };
        binary(op, value.clone(), Expr { kind, span: value.span })
    });
    let same = same.reduce(|all, next| binary(BinaryOp::And, all, next)).expect("a row has values");
    let unknown = ExprKind::IsNull { expr: Box::new(same.clone()), negated: false };
    let select = Select {
        distinct: false,
        distinct_on: Vec::new(),
        items: vec![SelectItem::Expr {
            expr: Expr { kind: ExprKind::Literal(Value::Boolean(true)), span },
            alias: None,
        }],
        filter: Some(if perhaps { Expr { kind: unknown, span } } else { same }),
        from: Some(TableRef::Derived {
            query: Box::new(query.clone()),
            lateral: false,
            alias: table,
            columns,
        }),
        group_by: Vec::new(),
        having: None,
        windows: Vec::new(),
    };
    let query = Query {
        with: Vec::new(),
        recursive: false,
        body: SetExpr::Select(Box::new(select)),
        order_by: Vec::new(),
        limit: None,
        offset: None,
    };
    Expr { kind: ExprKind::Exists(Box::new(query)), span }
}
