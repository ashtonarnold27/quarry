//! Broken queries must end with an error and never with a panic.
//!
//! Takes queries that make sense, and drops, repeats, swaps and replaces some
//! of their words.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use compare::generate::Generator;
use quarry::Database;
use quarry::util::Rng;

const WORDS: [&str; 76] = [
    "(",
    ")",
    ",",
    "*",
    "-",
    "=",
    "NULL",
    "NOT",
    "IN",
    "(1, 2)",
    "SELECT",
    "FROM",
    "WHERE",
    "t",
    "id",
    "k",
    "'a'",
    "1.5",
    "$1",
    "GROUP BY",
    "ORDER BY",
    "LIMIT",
    "count(*)",
    "sum(k)",
    "OVER ()",
    "UNION",
    "EXISTS",
    "LATERAL",
    "AS",
    "x",
    "9223372036854775807",
    "-9223372036854775808",
    "1e308",
    "DATE '2024-02-29'",
    "''",
    "lower(s)",
    "HAVING",
    "ROLLUP (k)",
    "WITH x AS (SELECT 1)",
    "0",
    "DISTINCT",
    "VALUES (1), (NULL)",
    "CASE WHEN",
    "END",
    "JOIN u ON",
    "abs(id)",
    "||",
    "/",
    "OVER (ORDER BY k RANGE BETWEEN 1 PRECEDING AND CURRENT ROW EXCLUDE TIES)",
    "OVER (PARTITION BY s ORDER BY id GROUPS 2 PRECEDING)",
    "percentile_cont(0.5) WITHIN GROUP (ORDER BY k)",
    "mode() WITHIN GROUP (ORDER BY s)",
    "WITHIN GROUP (ORDER BY id)",
    "nth_value(k, 2)",
    "RANGE",
    "GROUPS",
    "INTERVAL '1 month'",
    "TIMESTAMP '9999-12-31 23:59:59'",
    "random()",
    "now()",
    "~",
    "'(a|b*)+'",
    "99999999999999999999999999.99",
    "FILTER (WHERE k > 1)",
    "ARRAY[1, NULL]",
    "ARRAY[",
    "]",
    "'{a,\"b c\",NULL}'::text[]",
    "[2:3]",
    "@>",
    "= ANY",
    "unnest(ARRAY[k, id])",
    "generate_subscripts(ARRAY[s], 1)",
    "array_agg(k ORDER BY id)",
    "ARRAY(SELECT 1)",
    "array_append(NULL, k)",
];

/// Cuts a text at every place where a word begins or ends.
fn words(sql: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut last = None;
    for c in sql.chars() {
        let kind = if c.is_alphanumeric() || "_.'$".contains(c) { 0 } else { 1 + u32::from(c) };
        match words.last_mut().filter(|_| last == Some(kind)) {
            Some(word) => word.push(c),
            None => words.push(c.into()),
        }
        last = Some(kind);
    }
    words
}

fn damage(sql: &str, rng: &mut Rng) -> String {
    let mut words = words(sql);
    for _ in 0..=rng.below(3) {
        let (a, b) =
            (rng.below(words.len() as u64) as usize, rng.below(words.len() as u64) as usize);
        match rng.below(6) {
            0 => drop(words.remove(a)),
            1 => words.swap(a, b),
            2 => words.insert(a, words[b].clone()),
            3 => words.truncate(a.max(1)),
            _ => words[a] = format!(" {} ", WORDS[rng.below(WORDS.len() as u64) as usize]),
        }
        if words.is_empty() {
            break;
        }
    }
    words.concat()
}

#[test]
fn broken_queries_never_panic() {
    let number = |name| std::env::var(name).ok().and_then(|n| n.parse().ok());
    let first: u64 = number("QUARRY_SEED").unwrap_or(0);
    let cases: u64 = number("QUARRY_CASES").unwrap_or(400);
    let (mut ran, mut failed) = (0, 0);
    for seed in first..first + cases {
        let mut generator = Generator::new(seed);
        let mut rng = Rng::new(seed);
        let database = Database::in_memory();
        let mut connection = database.connect();
        connection.patience = Duration::ZERO;
        connection.max_memory = 16 << 20;
        connection.max_steps = 200_000;
        for statement in generator.setup() {
            connection.execute(&statement).unwrap();
        }
        for _ in 0..12 {
            let sql = damage(&generator.query().sql, &mut rng);
            for sql in [format!("EXPLAIN {sql}"), sql] {
                let run = catch_unwind(AssertUnwindSafe(|| connection.execute(&sql).is_ok()));
                match run {
                    Ok(true) => ran += 1,
                    Ok(false) => failed += 1,
                    Err(_) => panic!("seed {seed}: {sql}"),
                }
            }
        }
    }
    // Both kinds must come up, or this looks at one half only.
    assert!(ran * 20 > failed && failed * 20 > ran, "{ran} ran and {failed} failed");
}
