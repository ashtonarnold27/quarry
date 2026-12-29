//! Shows how a query runs on the random tables of one seed, for finding out
//! why the test in `tests/random.rs` failed.
//!
//! `cargo run -p compare --example differ -- 34 "SELECT …" [simplify …]`
//! where the last words are planner abilities to switch off.

use compare::generate::Generator;
use compare::{quarry_rows, sqlite, sqlite_rows};
use quarry::Database;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let database = Database::in_memory();
    let mut connection = database.connect();
    let theirs = sqlite();
    for statement in Generator::new(args[0].parse()?).setup() {
        connection.execute(&statement)?;
        theirs.execute_batch(&compare::in_sqlite(&statement))?;
    }
    let sql = &args[1];
    for option in &args[2..] {
        let planner = &mut connection.planner;
        *match option.as_str() {
            "simplify" => &mut planner.rules.simplify,
            "decorrelate" => &mut planner.rules.decorrelate,
            "push_down" => &mut planner.rules.push_down,
            "prune" => &mut planner.rules.prune,
            "index_scans" => &mut planner.index_scans,
            "hash_joins" => &mut planner.hash_joins,
            "merge_joins" => &mut planner.merge_joins,
            "index_joins" => &mut planner.index_joins,
            "reorder_joins" => &mut planner.reorder_joins,
            other => return Err(format!("the planner has no {other}").into()),
        } = false;
    }
    for line in connection.query(&format!("EXPLAIN ANALYZE {sql}"))? {
        println!("{}", line[0]);
    }
    let ours = quarry_rows(&mut connection, sql)?;
    println!("{} rows, and {} in SQLite", ours.len(), sqlite_rows(&theirs, sql)?.len());
    Ok(())
}
