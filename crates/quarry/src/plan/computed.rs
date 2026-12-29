//! Indexes on expressions.
//!
//! With `CREATE INDEX … ON people (lower(name))` the table gets one more
//! column, which is computed and not stored. This rule finds the places where
//! a query computes the same and lets it read that column instead. From there
//! on `lower(name) = 'ann'` is a condition on a column, which every other part
//! of the planner knows how to use.

use super::{ColId, JoinType, Logical, Scalar};
use crate::catalog::COMPUTED;

/// A computed column that can be read, and what it holds.
pub struct Known {
    expr: Scalar,
    id: ColId,
    is_strict: bool,
}

/// Gives the computed columns that the plan has in its result.
pub fn use_computed(plan: &mut Logical) -> Vec<Known> {
    let mut known = Vec::new();
    if let Logical::Scan { table, columns, .. } = plan {
        let id_of = |ordinal| columns.iter().find(|(own, _)| *own == ordinal).map(|(_, id)| *id);
        for (ordinal, id) in columns.iter() {
            let Some(at) = ordinal.checked_sub(COMPUTED) else { continue };
            let mut expr = table.computed[at].expr.clone();
            let mut whole = true;
            expr.visit_mut(&mut |part| {
                if let Scalar::Slot(slot) = part {
                    match id_of(*slot) {
                        Some(id) => *part = Scalar::Column(id),
                        None => whole = false,
                    }
                }
            });
            if whole {
                known.push(Known { expr, id: *id, is_strict: table.computed[at].is_strict });
            }
        }
        return known;
    }
    if let Logical::Join { left, right, .. } = plan {
        known = use_computed(left);
        let of_right = known.len();
        known.extend(use_computed(right));
        replace(plan, &known);
        let Logical::Join { kind, .. } = plan else { unreachable!("it was a join") };
        // Where one side can be missing, its columns are all NULL. A computed
        // column then is too, so the expression must agree.
        let (left_missing, right_missing) = match kind {
            JoinType::Left => (false, true),
            JoinType::Full => (true, true),
            _ => (false, false),
        };
        if !kind.keeps_right() {
            known.truncate(of_right);
        }
        let mut at = 0;
        known.retain(|column| {
            let missing = if at < of_right { left_missing } else { right_missing };
            at += 1;
            column.is_strict || !missing
        });
        return known;
    }
    let passes = matches!(
        plan,
        Logical::Filter { .. }
            | Logical::Sort { .. }
            | Logical::Limit { .. }
            | Logical::Window { .. }
            | Logical::Lateral { .. }
    );
    plan.for_each_input_mut(&mut |input| known.extend(use_computed(input)));
    replace(plan, &known);
    if passes { known } else { Vec::new() }
}

/// Changes the expressions of one node.
fn replace(plan: &mut Logical, known: &[Known]) {
    plan.visit_exprs_mut(&mut |expr| {
        expr.visit_mut(&mut |part| {
            if let Some(column) = known.iter().find(|k| k.expr == *part) {
                *part = Scalar::Column(column.id);
            }
        });
    });
}
