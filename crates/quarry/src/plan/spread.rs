//! Functions with many results in the place of one, as in
//! `SELECT id, unnest(tags) FROM posts`.
//!
//! They become one more table in `FROM`, which sees the row before it. So
//! nothing else has to know that an expression can have more than one value.

use crate::error::{Result, err};
use crate::sql::ast::*;
use crate::value::Value;

/// The name of the table that holds the results.
pub const SPREAD: &str = " spread";

/// The same query with such functions in `FROM`, if it has any.
pub fn expand(select: &Select) -> Result<Option<Select>> {
    let mut found = Vec::new();
    let mut select = select.clone();
    for item in &mut select.items {
        if let SelectItem::Expr { expr, alias } = item {
            if let (None, ExprKind::Call(call)) = (&alias, &expr.kind)
                && is_spread(call)
            {
                *alias = Some(call.name.clone());
            }
            collect(expr, &mut found);
        }
    }
    let Some(first) = found.first() else { return Ok(None) };
    let span = first.name.span;
    let alias = Some(Ident { name: SPREAD.into(), span });
    let table = if let [series] = &found[..]
        && series.name.name == "generate_series"
    {
        TableRef::Function {
            name: series.name.clone(),
            args: series.args.clone(),
            counted: false,
            alias,
            columns: vec![column(0)],
        }
    } else {
        if let Some(series) = found.iter().find(|call| call.name.name == "generate_series") {
            let error = err!(Unsupported, "generate_series() does not run next to another one");
            return Err(error.at(series.name.span).hint("use both in FROM"));
        }
        let columns = (0..found.len()).map(column).chain([row_number()]).collect();
        let args = found.iter().filter_map(|call| call.args.first().cloned()).collect();
        TableRef::Function { name: Ident::new("unnest"), args, counted: true, alias, columns }
    };
    select.from = Some(match select.from.take() {
        Some(from) => TableRef::Join {
            kind: JoinKind::Inner,
            left: Box::new(from),
            right: Box::new(table),
            on: JoinOn::Nothing,
        },
        None => table,
    });
    Ok(Some(select))
}

fn is_spread(call: &Call) -> bool {
    let names = ["unnest", "generate_subscripts", "generate_series"];
    names.contains(&&*call.name.name) && call.over.is_none() && !call.args.is_empty()
}

fn column(at: usize) -> Ident {
    Ident::new(format!(" {at}"))
}

fn row_number() -> Ident {
    Ident::new(" row")
}

fn collect(expr: &mut Expr, found: &mut Vec<Call>) {
    let span = expr.span;
    let kind = match &mut expr.kind {
        ExprKind::Call(call) if is_spread(call) => {
            let at = found.len();
            found.push((**call).clone());
            let result = |name: Ident| ExprKind::Column {
                table: Some(Ident { name: SPREAD.into(), span }),
                name: Ident { name: name.name, span },
            };
            if call.name.name == "generate_subscripts" {
                // The number of the row, as long as this array has items.
                let boxed = |kind| Box::new(Expr { kind, span });
                let row = || Expr { kind: result(row_number()), span };
                let length = Call::new(Ident::new("cardinality"), vec![call.args[0].clone()]);
                let within = ExprKind::Binary {
                    op: BinaryOp::LessEq,
                    left: Box::new(row()),
                    right: boxed(ExprKind::Call(Box::new(length))),
                };
                // PostgreSQL counts the columns of an index from 0.
                let from_zero = matches!(&call.args[0].kind, ExprKind::Column { name, .. }
                    if name.name == "indkey" || name.name == "indclass");
                let place = ExprKind::Binary {
                    op: BinaryOp::Subtract,
                    left: Box::new(row()),
                    right: boxed(ExprKind::Literal(Value::Integer(from_zero.into()))),
                };
                let branches = vec![(Expr { kind: within, span }, Expr { kind: place, span })];
                ExprKind::Case { operand: None, branches, otherwise: None }
            } else {
                result(column(at))
            }
        }
        ExprKind::Call(call) if call.over.is_none() => {
            return call.args.iter_mut().for_each(|arg| collect(arg, found));
        }
        ExprKind::Cast { expr, .. } | ExprKind::Unary { expr, .. } => return collect(expr, found),
        ExprKind::Binary { left, right, .. } => {
            collect(left, found);
            return collect(right, found);
        }
        _ => return,
    };
    expr.kind = kind;
}
