//! The 22 queries of TPC-H must give the same answers here and in SQLite.

use compare::{compare, quarry_rows, show, sqlite, sqlite_rows, tpch};
use quarry::Database;

#[test]
fn all_queries_agree_with_sqlite() {
    const SCALE: f64 = 0.01;
    let mut connection = Database::in_memory().connect();
    let theirs = sqlite();
    for statement in tpch::statements(SCALE) {
        connection.execute(&statement).unwrap();
        theirs.execute_batch(&statement).unwrap();
    }
    for query in tpch::queries(SCALE) {
        let expected = sqlite_rows(&theirs, &query.for_sqlite()).unwrap();
        let rows = quarry_rows(&mut connection, &query.sql)
            .unwrap_or_else(|e| panic!("{}: {}", query.name, e.render(&query.sql)));
        compare(&rows, &expected, &[]).unwrap_or_else(|e| {
            panic!("{}: {e}\n{}\nSQLite:\n{}", query.name, show(&rows), show(&expected))
        });
    }
}
