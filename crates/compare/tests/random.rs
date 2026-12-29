//! Random SQL must give the same answers here and in SQLite, whatever the
//! planner may use.
//!
//! `QUARRY_SEED=400 QUARRY_CASES=5000 cargo test -p compare` looks further.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use compare::generate::{Generator, TABLES};
use compare::{
    compare, in_sqlite, plain, quarry_rows, show, sqlite, sqlite_rows, sqlite_rows_soon,
    with_params,
};
use quarry::plan::physical::PlannerOptions;
use quarry::util::Rng;
use quarry::{Database, ErrorKind, Value};

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |n| n.parse().expect("it is a number"))
}

/// Tries many seeds on all cores and reports the shortest failure.
fn search(test: impl Fn(u64) -> Result<(), String> + Sync) {
    let first = setting("QUARRY_SEED", 0);
    let cases = setting("QUARRY_CASES", 400);
    let next = AtomicU64::new(first);
    let failures = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get()) {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= first + cases {
                        return;
                    }
                    let result = catch_unwind(AssertUnwindSafe(|| test(seed)));
                    if let Err(e) = result.unwrap_or_else(|_| Err("it panicked".into())) {
                        failures.lock().unwrap().push(format!("seed {seed}: {e}"));
                    }
                }
            });
        }
    });
    let mut failures = failures.into_inner().unwrap();
    failures.sort_by_key(String::len);
    if let Some(first) = failures.first() {
        panic!("{} of {cases} seeds failed. The shortest:\n{first}", failures.len());
    }
}

/// Another value of the same type.
fn another(value: &Value) -> Value {
    match value {
        Value::Integer(i) => Value::Integer(i + 1),
        _ => Value::text("zz"),
    }
}

/// The planner with one ability less each time, and with none.
fn planners() -> Vec<(&'static str, PlannerOptions)> {
    let with = |name, change: fn(&mut PlannerOptions)| {
        let mut options = PlannerOptions::default();
        change(&mut options);
        (name, options)
    };
    vec![
        with("everything", |_| {}),
        with("no simplification", |o| o.rules.simplify = false),
        with("no decorrelation", |o| o.rules.decorrelate = false),
        with("no push down", |o| o.rules.push_down = false),
        with("no pruning", |o| o.rules.prune = false),
        with("no index scans", |o| o.index_scans = false),
        with("no hash joins", |o| o.hash_joins = false),
        with("no merge joins", |o| o.merge_joins = false),
        with("no index joins", |o| o.index_joins = false),
        with("no sieves", |o| o.sieves = false),
        with("always jump", |o| {
            o.always_jump = true;
            o.merge_joins = false;
            o.index_joins = false;
        }),
        with("no reordering", |o| o.reorder_joins = false),
        with("only merge joins", |o| (o.hash_joins, o.index_joins) = (false, false)),
        with("nothing", |o| {
            o.rules.decorrelate = false;
            o.rules.push_down = false;
            o.rules.simplify = false;
            o.rules.prune = false;
            o.index_scans = false;
            o.hash_joins = false;
            o.merge_joins = false;
            o.index_joins = false;
            o.reorder_joins = false;
        }),
    ]
}

#[test]
fn queries_agree_with_sqlite_under_every_planner() {
    let planners = planners();
    search(|seed| {
        let mut generator = Generator::new(seed);
        let database = Database::in_memory();
        let mut connection = database.connect();
        connection.max_steps = 300_000;
        let mut theirs = sqlite();
        for statement in generator.setup() {
            let same = in_sqlite(&statement);
            theirs.execute_batch(&same).map_err(|e| format!("{statement}: {e}"))?;
            connection.execute(&statement).map_err(|e| format!("{statement}: {e}"))?;
        }
        for _ in 0..25 {
            let query = generator.query();
            let sql = &query.sql;
            let expected = sqlite_rows_soon(&mut theirs, query.theirs.as_ref().unwrap_or(sql));
            // Some join three tables on nothing.
            let Some(expected) = expected.map_err(|e| format!("SQLite: {sql}\n{e}"))? else {
                continue;
            };
            let mut failed: Vec<(&str, String)> = Vec::new();
            for (name, options) in &planners {
                connection.planner = *options;
                let rows = catch_unwind(AssertUnwindSafe(|| quarry_rows(&mut connection, sql)));
                let problem = match rows {
                    Err(e) => format!("panic {:?}", e.downcast_ref::<String>()),
                    Ok(Err(e)) if e.kind() == ErrorKind::Interrupted => continue,
                    Ok(Err(e)) => e.render(sql),
                    Ok(Ok(rows)) => match compare(&rows, &expected, &query.sorted_by) {
                        Ok(()) => continue,
                        Err(e) => {
                            format!("{e}\nQuarry:\n{}\nSQLite:\n{}", show(&rows), show(&expected))
                        }
                    },
                };
                failed.push((name, problem));
            }
            // The same once more, with a plan that was made for other values.
            let (text, values) = with_params(sql);
            connection.planner = PlannerOptions::default();
            let others: Vec<_> = values.iter().map(another).collect();
            let rows = connection.prepare(&text).and_then(|mut prepared| {
                let _ = connection.run_prepared(&mut prepared, &others);
                connection.run_prepared(&mut prepared, &values)
            });
            match rows.map(|outcome| compare(&plain(outcome.rows()), &expected, &query.sorted_by)) {
                Ok(Ok(())) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                problem => failed.push(("a prepared plan", format!("{problem:?} {values:?}"))),
            }
            if let Some((_, problem)) = failed.first() {
                let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
                return Err(format!("{sql}\nwith {}: {problem}", names.join(", ")));
            }
        }
        Ok(())
    });
}

#[test]
fn changes_agree_with_sqlite() {
    search(|seed| {
        let mut generator = Generator::new(seed + 1_000_000);
        let mut rng = Rng::new(seed);
        let database = Database::in_memory();
        let mut connection = database.connect();
        let theirs = sqlite();
        let mut statements = generator.setup();
        statements.extend(generator.triggers());
        for statement in statements {
            let same = in_sqlite(&statement);
            theirs.execute_batch(&same).map_err(|e| format!("{statement}: {e}"))?;
            connection.execute(&statement).map_err(|e| format!("{statement}: {e}"))?;
        }
        for _ in 0..40 {
            let statement = generator.change();
            let expected = theirs.execute_batch(&statement);
            let got = if rng.below(2) == 0 {
                connection.execute(&statement).map(drop)
            } else {
                // With a plan that was made for other values.
                let (text, values) = with_params(&statement);
                let others: Vec<_> = values.iter().map(another).collect();
                connection.prepare(&text).and_then(|mut prepared| {
                    connection.execute("BEGIN")?;
                    let _ = connection.run_prepared(&mut prepared, &others);
                    connection.execute("ROLLBACK")?;
                    connection.run_prepared(&mut prepared, &values).map(drop)
                })
            };
            if expected.is_ok() != got.is_ok() {
                return Err(format!("{statement}\nQuarry: {got:?}\nSQLite: {expected:?}"));
            }
            let tables = TABLES.map(|table| format!("SELECT * FROM {table} ORDER BY id"));
            let written = [
                "SELECT * FROM totals ORDER BY id".into(),
                "SELECT what, a, b, count(*) FROM seen GROUP BY what, a, b ORDER BY what".into(),
            ];
            for all in tables.into_iter().chain(written) {
                let rows = connection.query(&all).map(plain).map_err(|e| e.to_string())?;
                let expected = sqlite_rows(&theirs, &all).map_err(|e| e.to_string())?;
                compare(&rows, &expected, &[0]).map_err(|e| {
                    format!(
                        "{e} after\n{statement}\nQuarry:\n{}\nSQLite:\n{}",
                        show(&rows),
                        show(&expected)
                    )
                })?;
            }
            database.check().map_err(|e| format!("{e} after\n{statement}"))?;
        }
        Ok(())
    });
}
