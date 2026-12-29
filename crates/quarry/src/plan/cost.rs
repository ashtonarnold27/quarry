//! Guesses: how many rows pass a condition, and what work costs.
//!
//! The unit of cost is reading one page in order. The other constants say how
//! much work of each kind takes as long as that.

use super::stats::ColumnStats;
use super::{ColId, Columns, Scalar};
use crate::exec::eval::{like, like_prefix};
use crate::exec::func::Function;
use crate::regex;
use crate::sql::ast::BinaryOp;
use crate::value::Value;

/// Reading a page that is somewhere else than the last one.
pub const RANDOM_PAGE: f64 = 1.5;
pub const SEQ_PAGE: f64 = 1.0;
/// Making one row.
pub const ROW: f64 = 0.01;
/// Evaluating one simple expression.
pub const OPERATOR: f64 = 0.0025;
/// Adding a row to a hash table.
pub const HASH_BUILD: f64 = 0.02;
/// Looking a row up in one.
pub const HASH_PROBE: f64 = 0.01;
/// One comparison while sorting.
pub const COMPARE: f64 = 0.005;

const EQUAL_GUESS: f64 = 0.005;
const RANGE_GUESS: f64 = 1.0 / 3.0;
const MATCH_GUESS: f64 = 0.1;
/// Distinct values in a column that nobody has analyzed.
const DISTINCT_GUESS: f64 = 200.0;
/// The most distinct values that a computation is thought to have.
const COMPUTED_GUESS: f64 = 50.0;

pub fn sort_cost(rows: f64) -> f64 {
    rows * rows.max(2.0).log2() * COMPARE
}

pub struct Estimator<'a> {
    pub columns: &'a Columns,
    /// Rows in the table that a column is from, by instance.
    pub table_rows: &'a dyn Fn(u32) -> f64,
}

impl Estimator<'_> {
    fn stats(&self, id: ColId) -> Option<&ColumnStats> {
        let origin = self.columns.get(id).origin.as_ref()?;
        origin.table.stats.as_ref()?.of(&origin.table, origin.ordinal)
    }

    /// The number of different values in a column of the whole table.
    pub fn distinct(&self, id: ColId) -> f64 {
        let Some(origin) = &self.columns.get(id).origin else { return DISTINCT_GUESS };
        let rows = (self.table_rows)(origin.instance).max(1.0);
        let unique = |columns: &[usize]| *columns == [origin.ordinal];
        let table = &origin.table;
        if unique(&table.primary_key)
            || table.indexes.iter().any(|i| i.is_key() && unique(&i.columns))
        {
            return rows;
        }
        match (self.stats(id), &table.stats) {
            (Some(stats), Some(table)) => {
                // The table may have changed size since. A column with almost
                // as many values as rows probably grew with it.
                let share = stats.distinct / table.rows.max(1.0);
                let distinct = if share > 0.1 { share * rows } else { stats.distinct };
                distinct.clamp(1.0, rows)
            }
            _ => DISTINCT_GUESS.min(rows),
        }
    }

    /// The number of different values of an expression. Something computed from
    /// a column has no more values than the column, and often far fewer.
    fn distinct_of(&self, expr: &Scalar) -> f64 {
        match expr {
            Scalar::Const(_) | Scalar::Param(..) => 1.0,
            Scalar::Column(id) => self.distinct(*id),
            Scalar::Cast(inner, _) | Scalar::Negate(inner) => self.distinct_of(inner),
            Scalar::IsNull(_) => 2.0,
            Scalar::Not(_) | Scalar::Like { .. } | Scalar::InList { .. } => 3.0,
            Scalar::Binary { op, .. } if op.is_comparison() => 3.0,
            Scalar::Case { branches, otherwise } => {
                let results = branches.iter().map(|(_, result)| self.distinct_of(result));
                results.sum::<f64>() + self.distinct_of(otherwise)
            }
            Scalar::Call(Function::Month, _) => 12.0,
            Scalar::Call(Function::Quarter, _) => 4.0,
            Scalar::Call(Function::Weekday, _) => 7.0,
            Scalar::Call(Function::Day, _) => 31.0,
            _ => {
                let columns = expr.columns().into_iter().map(|id| self.distinct(id));
                columns.product::<f64>().min(COMPUTED_GUESS)
            }
        }
    }

    /// The number of groups, if there are enough rows for that many.
    pub fn groups(&self, groups: &[(ColId, Scalar)]) -> f64 {
        let Some((_, Scalar::Column(set))) = groups.last() else {
            return groups.iter().map(|(_, expr)| self.distinct_of(expr)).product();
        };
        // With GROUPING SETS an expression counts only in some of the sets, and
        // the others have a NULL in its place.
        let sets = |expr: &Scalar| match expr {
            Scalar::Case { branches, .. } => match &branches[..] {
                [(Scalar::InList { expr, list }, _)] if **expr == Scalar::Column(*set) => {
                    Some(list.clone())
                }
                [(Scalar::Binary { op: BinaryOp::Eq, left, right }, _)]
                    if **left == Scalar::Column(*set) =>
                {
                    Some(vec![(**right).clone()])
                }
                _ => None,
            },
            _ => None,
        };
        let sets: Vec<_> = groups.iter().map(|(_, expr)| sets(expr)).collect();
        let mut all: Vec<&Scalar> = Vec::new();
        for number in sets.iter().flatten().flatten() {
            if !all.contains(&number) {
                all.push(number);
            }
        }
        if all.is_empty() {
            return groups.iter().map(|(_, expr)| self.distinct_of(expr)).product();
        }
        let count = |number: Option<&Scalar>| -> f64 {
            let members = groups[..groups.len() - 1].iter().zip(&sets);
            let values = members.map(|((_, expr), sets)| match (sets, number) {
                (None, _) => self.distinct_of(expr),
                (Some(sets), Some(number)) if sets.contains(number) => self.distinct_of(expr),
                _ => 1.0,
            });
            values.product()
        };
        // At most one set can have none of these expressions.
        all.into_iter().map(|number| count(Some(number))).sum::<f64>() + count(None)
    }

    /// The share of rows for which all conditions are true.
    pub fn all(&self, conditions: &[Scalar]) -> f64 {
        // Two limits on one column cut out one range. Treating them as
        // unrelated would multiply their shares and be far too low.
        let mut ranges: Vec<(ColId, f64, f64)> = Vec::new();
        let mut share = 1.0;
        for condition in conditions {
            let Some((id, op, value)) = column_and_value(condition) else {
                share *= self.one(condition);
                continue;
            };
            let below = matches!(op, BinaryOp::Less | BinaryOp::LessEq);
            let above = matches!(op, BinaryOp::Greater | BinaryOp::GreaterEq);
            if !(below || above) || self.stats(id).is_none() || !matches!(value, Scalar::Const(_)) {
                share *= self.one(condition);
                continue;
            }
            let part = self.one(condition);
            let at = ranges.iter().position(|(other, ..)| *other == id).unwrap_or_else(|| {
                ranges.push((id, 1.0, 1.0));
                ranges.len() - 1
            });
            let side = if below { &mut ranges[at].1 } else { &mut ranges[at].2 };
            *side = part.min(*side);
        }
        for (id, below, above) in ranges {
            let known = 1.0 - self.stats(id).map_or(0.0, |s| s.nulls);
            let floor = 0.3 / self.distinct(id);
            share *= if below == 1.0 || above == 1.0 {
                below.min(above)
            } else {
                (below + above - known).max(floor)
            };
        }
        share.clamp(0.0, 1.0)
    }

    /// The share of rows for which one condition is true.
    pub fn one(&self, condition: &Scalar) -> f64 {
        let share = match condition {
            Scalar::Const(value) => f64::from(u8::from(value.is_true())),
            Scalar::Column(id) => match self.stats(*id) {
                Some(_) => self.compare(*id, BinaryOp::Eq, &Scalar::Const(true.into())),
                None => 0.5,
            },
            Scalar::Not(inner) => match &**inner {
                Scalar::IsNull(expr) => 1.0 - self.nulls(expr),
                inner => 1.0 - self.one(inner),
            },
            Scalar::IsNull(expr) => self.nulls(expr),
            Scalar::Binary { op: BinaryOp::And, left, right } => {
                let mut parts = Vec::new();
                (**left).clone().conjuncts(&mut parts);
                (**right).clone().conjuncts(&mut parts);
                self.all(&parts)
            }
            Scalar::Binary { op: BinaryOp::Or, left, right } => {
                let (a, b) = (self.one(left), self.one(right));
                a + b - a * b
            }
            Scalar::Binary { op, left, right } => match column_and_value(condition) {
                Some((id, op, value)) => self.compare(id, op, value),
                None => match (op, &**left, &**right) {
                    (BinaryOp::Eq, Scalar::Column(a), Scalar::Column(b)) => {
                        1.0 / self.distinct(*a).max(self.distinct(*b))
                    }
                    (BinaryOp::Eq | BinaryOp::IsNotDistinct, ..) => EQUAL_GUESS,
                    (BinaryOp::NotEq | BinaryOp::IsDistinct, ..) => 1.0 - EQUAL_GUESS,
                    _ => RANGE_GUESS,
                },
            },
            Scalar::Like { expr, pattern, ignore_case } => match (&**expr, &**pattern) {
                (Scalar::Column(id), Scalar::Const(Value::Text(pattern))) => {
                    self.like(*id, pattern, *ignore_case)
                }
                _ => MATCH_GUESS,
            },
            Scalar::Call(Function::RegexpLike, args) => match &args[..] {
                [Scalar::Column(id), Scalar::Const(Value::Text(pattern)), options @ ..] => {
                    let options = match options {
                        [Scalar::Const(Value::Text(options))] => &**options,
                        _ => "",
                    };
                    let rare = !regex::prefix(pattern).is_empty();
                    self.texts(*id, rare, |text| {
                        regex::with(pattern, options, |regex| Ok(regex.is_match(text)))
                            .unwrap_or(false)
                    })
                }
                _ => MATCH_GUESS,
            },
            Scalar::InList { expr, list } => match &**expr {
                Scalar::Column(id) => {
                    list.iter().map(|item| self.compare(*id, BinaryOp::Eq, item)).sum()
                }
                _ => EQUAL_GUESS * list.len() as f64,
            },
            _ => RANGE_GUESS,
        };
        share.clamp(0.0, 1.0)
    }

    fn nulls(&self, expr: &Scalar) -> f64 {
        match expr {
            Scalar::Column(id) => {
                let origin = self.columns.get(*id).origin.as_ref();
                if origin.is_some_and(|o| o.table.at(o.ordinal).not_null) {
                    return 0.0;
                }
                self.stats(*id).map_or(EQUAL_GUESS, |s| s.nulls)
            }
            _ => EQUAL_GUESS,
        }
    }

    fn compare(&self, id: ColId, op: BinaryOp, value: &Scalar) -> f64 {
        let equal = 1.0 / self.distinct(id);
        let (Some(stats), Scalar::Const(value)) = (self.stats(id), value) else {
            return match op {
                BinaryOp::Eq | BinaryOp::IsNotDistinct => equal,
                BinaryOp::NotEq | BinaryOp::IsDistinct => 1.0 - equal,
                _ => RANGE_GUESS,
            };
        };
        if value.is_null() {
            return match op {
                BinaryOp::IsNotDistinct => stats.nulls,
                BinaryOp::IsDistinct => 1.0 - stats.nulls,
                _ => 0.0,
            };
        }
        let common = |test: &dyn Fn(&Value) -> bool| -> f64 {
            stats.common.iter().filter(|(v, _)| test(v)).map(|(_, share)| share).sum()
        };
        let one_of_rest = || {
            let others = (self.distinct(id) - stats.common.len() as f64).max(1.0);
            stats.rest() / others
        };
        let is_common = stats.common.iter().any(|(v, _)| v == value);
        let equal = if is_common { common(&|v| v == value) } else { one_of_rest() };
        let rest_below = stats.rest() * stats.below(value);
        match op {
            BinaryOp::Eq | BinaryOp::IsNotDistinct => equal,
            BinaryOp::NotEq => 1.0 - stats.nulls - equal,
            BinaryOp::IsDistinct => 1.0 - equal,
            BinaryOp::Less => common(&|v| v < value) + rest_below,
            BinaryOp::LessEq => common(&|v| v <= value) + rest_below,
            BinaryOp::Greater => common(&|v| v > value) + stats.rest() - rest_below,
            _ => common(&|v| v >= value) + stats.rest() - rest_below,
        }
    }

    fn like(&self, id: ColId, pattern: &str, ignore_case: bool) -> f64 {
        if ignore_case {
            let pattern = pattern.to_lowercase();
            return self.texts(id, false, |text| like(&text.to_lowercase(), &pattern));
        }
        self.texts(id, !like_prefix(pattern).0.is_empty(), |text| like(text, pattern))
    }

    /// The share of rows with a text that passes a test. Without a sample to try
    /// it on, `rare` is a hint that few do.
    fn texts(&self, id: ColId, rare: bool, matches: impl Fn(&str) -> bool) -> f64 {
        let Some(stats) = self.stats(id) else { return MATCH_GUESS };
        let matches = |value: &Value| match value {
            Value::Text(text) => matches(text),
            _ => false,
        };
        let common: f64 = stats.common.iter().filter(|(v, _)| matches(v)).map(|(_, s)| s).sum();
        // The limits of the histogram are a sample of the other values.
        let sample = stats.bounds.len();
        let rest = if sample >= 10 {
            let hits = stats.bounds.iter().filter(|v| matches(v)).count() as f64;
            (hits + 0.5) / (sample as f64 + 1.0)
        } else if !rare {
            MATCH_GUESS
        } else {
            MATCH_GUESS / 4.0
        };
        common + stats.rest() * rest
    }
}

/// Reads a condition as `column op value`, where the value does not depend on
/// any row of this query.
pub fn column_and_value(condition: &Scalar) -> Option<(ColId, BinaryOp, &Scalar)> {
    let Scalar::Binary { op, left, right } = condition else { return None };
    if !op.is_comparison() && !matches!(op, BinaryOp::IsDistinct | BinaryOp::IsNotDistinct) {
        return None;
    }
    match (&**left, &**right) {
        (Scalar::Column(id), value @ (Scalar::Const(_) | Scalar::Param(..))) => {
            Some((*id, *op, value))
        }
        (value @ (Scalar::Const(_) | Scalar::Param(..)), Scalar::Column(id)) => {
            Some((*id, op.flipped(), value))
        }
        _ => None,
    }
}
