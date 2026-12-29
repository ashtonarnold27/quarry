//! Tells when a statement is like one before, but for the values that it
//! compares with, and whether a plan can serve them all.

use crate::plan::physical::{Access, KeyRange, Op, Plan, QueryPlan};
use crate::plan::scalar::Scalar;
use crate::value::Value;

/// Longer statements are planned each time. They are not the ones that come by
/// the thousand.
const LONGEST: usize = 2000;
/// How many rows a value may bring along, if the plan is to be kept, or which
/// share of the table. With more, reading the whole table would be cheaper.
const FEW_ROWS: f64 = 100.0;
const FEW: f64 = 0.02;

/// A statement in which `$1`, `$2` and so on stand for the numbers and texts
/// that come after a comparison, and what they were.
///
/// This sees characters and not words, so it has to be sure: of whatever it does
/// not know, it says `None`. The other values stay, since they can decide what
/// the statement means, as in `ORDER BY 1` or `LIMIT 10`.
pub fn shape(sql: &str) -> Option<(String, Vec<Value>)> {
    let sql = sql.trim_ascii();
    let sql = sql.strip_suffix(';').unwrap_or(sql);
    let starts =
        |word: &str| sql.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word));
    if sql.len() > LONGEST || !(starts("select") || starts("update") || starts("delete")) {
        return None;
    }
    let bytes = sql.as_bytes();
    let run = |from: usize, keep: fn(&u8) -> bool| {
        bytes[from..].iter().position(|b| !keep(b)).map_or(bytes.len(), |len| from + len)
    };
    let mut out = String::with_capacity(sql.len() + 8);
    let mut values = Vec::new();
    // Only a condition is safe. Before it, a value can give a column its name.
    let mut in_condition = false;
    let mut compared = false;
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        let mut value = None;
        let mut compares = false;
        match bytes[at] {
            b if b.is_ascii_whitespace() => {
                at = run(at, u8::is_ascii_whitespace);
                compares = compared;
            }
            b'<' | b'>' | b'=' => {
                at += 1;
                compares = true;
            }
            b'0'..=b'9' => {
                at = run(at, |b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'));
                if compared && in_condition {
                    value = sql[start..at].parse().ok().map(Value::Integer);
                }
            }
            b'\'' => {
                loop {
                    at += 1 + bytes[at + 1..].iter().position(|b| *b == b'\'')? + 1;
                    if bytes.get(at) != Some(&b'\'') {
                        break;
                    }
                }
                if compared && in_condition {
                    let text = &sql[start + 1..at - 1];
                    value = Some(if text.contains('\'') {
                        Value::text(text.replace("''", "'"))
                    } else {
                        Value::text(text)
                    });
                }
            }
            b'"' => at += 1 + bytes[at + 1..].iter().position(|b| *b == b'"')? + 1,
            b if b.is_ascii_alphabetic() || b == b'_' || b >= 128 => {
                at = run(at, |b| b.is_ascii_alphanumeric() || *b == b'_' || *b >= 128);
                let word = &sql[start..at];
                if word.eq_ignore_ascii_case("where") {
                    in_condition = true;
                } else if word.eq_ignore_ascii_case("returning") {
                    in_condition = false;
                } else if word.eq_ignore_ascii_case("e") && bytes.get(at) == Some(&b'\'') {
                    return None;
                }
            }
            b';' | b'$' => return None,
            b'-' if bytes.get(at + 1) == Some(&b'-') => return None,
            b'/' if bytes.get(at + 1) == Some(&b'*') => return None,
            _ => at += 1,
        }
        match value {
            Some(value) => {
                values.push(value);
                out.push('$');
                out.push_str(&values.len().to_string());
            }
            None => out.push_str(&sql[start..at]),
        }
        compared = compares;
    }
    Some((out, values))
}

/// Whether a plan is good for any values of the parameters, and not only for
/// those that it was made for.
///
/// A value can only do harm where it says which rows to read. So each index must
/// be entered with equal values, of which there are few whatever they are.
pub fn serves_all(plan: &QueryPlan) -> bool {
    std::iter::once(&plan.root).chain(plan.subplans.iter().map(|sub| &sub.plan)).all(every_access)
}

fn every_access(plan: &Plan) -> bool {
    let own = match &plan.op {
        Op::Scan(access) | Op::IndexJoin { right: access, .. } => reads_little(access),
        _ => true,
    };
    own && plan.inputs().into_iter().all(every_access)
}

fn reads_little(access: &Access) -> bool {
    let depends = |scalar: &Scalar| scalar.any(&|part| matches!(part, Scalar::Param(..)));
    let limit = |limit: &Option<(Scalar, bool)>| limit.as_ref().is_some_and(|(s, _)| depends(s));
    let is_few = |range: &KeyRange| {
        if limit(&range.low) || limit(&range.high) {
            return false;
        }
        if !range.equal.iter().any(depends) {
            return true;
        }
        let Some(index) = &access.index else { return true };
        if index.unique && range.equal.len() == index.columns.len() {
            return true;
        }
        let Some(stats) = &access.table.stats else { return false };
        // The most common value of the most selective column.
        let share = |(at, _): (&usize, &Scalar)| {
            let Some(column) = stats.columns.get(*at) else { return 1.0 };
            let most = column.common.iter().map(|(_, share)| *share).fold(0.0, f64::max);
            most.max(1.0 / column.distinct.max(1.0))
        };
        let least = index.columns.iter().zip(&range.equal).map(share).fold(1.0, f64::min);
        least * stats.rows <= FEW_ROWS || least <= FEW
    };
    access.ranges.iter().flatten().all(is_few)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_in_conditions_are_taken_out() {
        let same = |sql: &str| (sql.to_owned(), vec![]);
        let one = Value::Integer(1);
        for (sql, expected) in [
            ("SELECT a = 1 FROM t LIMIT 5", same("SELECT a = 1 FROM t LIMIT 5")),
            (
                " select 2 FROM t WHERE a=1 AND b >= 'it''s' ORDER BY 1; ",
                (
                    "select 2 FROM t WHERE a=$1 AND b >= $2 ORDER BY 1".into(),
                    vec![one.clone(), Value::text("it's")],
                ),
            ),
            (
                "DELETE FROM t WHERE x1 <> 1 AND y = 1.5 RETURNING a = 1",
                ("DELETE FROM t WHERE x1 <> $1 AND y = 1.5 RETURNING a = 1".into(), vec![one]),
            ),
            (
                "SELECT 1 FROM \"where = 1\" WHERE a = -1 AND b = date '2024-01-01'",
                same("SELECT 1 FROM \"where = 1\" WHERE a = -1 AND b = date '2024-01-01'"),
            ),
            (
                "SELECT 1 FROM t WHERE a = 99999999999999999999 AND é = ''",
                (
                    "SELECT 1 FROM t WHERE a = 99999999999999999999 AND é = $1".into(),
                    vec![Value::text("")],
                ),
            ),
        ] {
            assert_eq!(shape(sql), Some(expected), "{sql}");
        }
        for sql in [
            "INSERT INTO t VALUES (1)",
            "SELECT $1",
            "SELECT 1; SELECT 2",
            "SELECT 1 -- WHERE a = 1",
            "SELECT /* */ 1",
            "SELECT 1 WHERE 'a' = 'b",
            "SELECT 1 WHERE a = e'\\''",
        ] {
            assert_eq!(shape(sql), None, "{sql}");
        }
    }
}
