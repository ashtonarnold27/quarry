//! When a partial index will do.
//!
//! `CREATE INDEX … WHERE condition` holds only some rows. A query may read it
//! instead of the table only if its own conditions let no other row through,
//! which takes a small proof: each part of the index's condition must follow
//! from one of the query's.

use super::cost::column_and_value;
use super::rules::rejects_null;
use super::{ColId, Scalar};
use crate::catalog::IndexFilter;
use crate::sql::ast::BinaryOp;
use crate::value::Value;

/// Gives the id of a table column in a query, if the query reads it.
type Lookup<'a> = &'a dyn Fn(usize) -> Option<ColId>;

/// The conditions of a partial index, over the columns of a query. None stands
/// for one about a column that the query does not mention.
pub fn parts_of(filter: &IndexFilter, lookup: Lookup) -> Vec<Option<Scalar>> {
    let resolve = |part: &Scalar| {
        let mut part = part.clone();
        let mut known = true;
        part.visit_mut(&mut |part| {
            if let Scalar::Slot(slot) = part {
                match lookup(*slot) {
                    Some(id) => *part = Scalar::Column(id),
                    None => known = false,
                }
            }
        });
        known.then_some(part)
    };
    filter.parts.iter().map(resolve).collect()
}

/// Whether every row that the conditions let through is in a partial index.
pub fn covers(filter: &IndexFilter, lookup: Lookup, conditions: &[Scalar]) -> bool {
    let parts = parts_of(filter, lookup);
    parts.iter().all(|part| part.as_ref().is_some_and(|part| follows(part, conditions)))
}

/// Whether a condition must be true where all of the others are.
fn follows(part: &Scalar, conditions: &[Scalar]) -> bool {
    if conditions.contains(part) {
        return true;
    }
    if let Scalar::Not(inner) = part
        && let Scalar::IsNull(inner) = &**inner
        && let Scalar::Column(id) = **inner
    {
        return conditions.iter().any(|c| rejects_null(c, &[id]));
    }
    if let Scalar::InList { expr, list } = part {
        return conditions.iter().any(|condition| match condition {
            Scalar::Binary { op: BinaryOp::Eq, left, right } => {
                left == expr && matches!(**right, Scalar::Const(_)) && list.contains(right)
            }
            Scalar::InList { expr: other, list: fewer } => {
                other == expr && fewer.iter().all(|i| list.contains(i))
            }
            _ => false,
        });
    }
    let Some((id, op, Scalar::Const(limit))) = column_and_value(part) else { return false };
    conditions.iter().any(|condition| match column_and_value(condition) {
        Some((other, given, Scalar::Const(value)))
            if other == id && value.type_of() == limit.type_of() =>
        {
            stronger(given, value, op, limit)
        }
        _ => false,
    })
}

/// Whether `x given value` makes `x op limit` true for every x.
fn stronger(given: BinaryOp, value: &Value, op: BinaryOp, limit: &Value) -> bool {
    use BinaryOp::*;
    match (op, given) {
        (Greater, Greater) | (GreaterEq, Eq | Greater | GreaterEq) => value >= limit,
        (Greater, Eq | GreaterEq) => value > limit,
        (Less, Less) | (LessEq, Eq | Less | LessEq) => value <= limit,
        (Less, Eq | LessEq) => value < limit,
        (NotEq, Eq) => value != limit,
        (NotEq, Greater) => value >= limit,
        (NotEq, GreaterEq) => value > limit,
        (NotEq, Less) => value <= limit,
        (NotEq, LessEq) => value < limit,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare(op: BinaryOp, value: i64) -> Scalar {
        Scalar::binary(op, Scalar::Column(0), Scalar::Const(value.into()))
    }

    #[test]
    fn a_condition_follows_exactly_when_every_value_agrees() {
        use BinaryOp::*;
        let all = [Eq, NotEq, Less, LessEq, Greater, GreaterEq];
        let truth = |op, value: i64, limit: i64| match op {
            Eq => value == limit,
            NotEq => value != limit,
            Less => value < limit,
            LessEq => value <= limit,
            Greater => value > limit,
            _ => value >= limit,
        };
        for given in all {
            for op in all {
                for value in 0..4 {
                    // Far enough apart that no gap between integers matters.
                    let claimed = follows(&compare(op, 6), &[compare(given, value * 6)]);
                    let real =
                        (-20..40).filter(|x| truth(given, *x, value * 6)).all(|x| truth(op, x, 6));
                    assert_eq!(claimed, real, "x {given:?} {} means x {op:?} 6", value * 6);
                }
            }
        }
    }

    #[test]
    fn a_comparison_rules_out_null() {
        let given = Scalar::Not(Box::new(Scalar::IsNull(Box::new(Scalar::Column(0)))));
        assert!(follows(&given, &[compare(BinaryOp::Less, 5)]));
        assert!(!follows(&given, &[Scalar::IsNull(Box::new(Scalar::Column(0)))]));
        assert!(!follows(&given, &[]));
    }
}
