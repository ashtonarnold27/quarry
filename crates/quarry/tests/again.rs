//! A connection keeps the plan of a statement for the next one that differs only
//! in its values. Nobody may notice, but for the time.

use quarry::db::Watch;
use quarry::sql::parse;
use quarry::util::Rng;
use quarry::{Connection, Database, Result, Row};

/// Reads and plans from the start.
fn afresh(connection: &mut Connection, sql: &str) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    for (statement, _) in parse(sql)? {
        rows = connection.run(&statement, &[], Watch::default())?.0.rows();
    }
    Ok(rows)
}

const SHAPES: [&str; 16] = [
    "SELECT * FROM a WHERE id = #",
    "SELECT * FROM a WHERE id = # AND x = #",
    "SELECT x = 1, y FROM a WHERE x = # ORDER BY 2, id LIMIT 3",
    "SELECT count(*), sum(x) FROM a WHERE x < # AND x >= #",
    "SELECT y, count(*) FROM a WHERE x <> # GROUP BY y HAVING count(*) > # ORDER BY y",
    "SELECT * FROM a WHERE y = '@' ORDER BY id",
    "SELECT * FROM a WHERE y > '@' AND x = # + 1 ORDER BY id",
    "SELECT a.id, b.id FROM a JOIN b ON b.a = a.id WHERE a.x = # AND b.z = # ORDER BY 1, 2",
    "SELECT id FROM a WHERE x = # AND EXISTS (SELECT 1 FROM b WHERE b.a = a.id AND b.z = #) ORDER BY id",
    "SELECT id, (SELECT count(*) = 1 FROM b WHERE b.a = a.id AND z = #) FROM a WHERE x = # ORDER BY id",
    "SELECT id FROM a WHERE day > '2024-01-#' ORDER BY id",
    "SELECT id FROM a WHERE x = '#' ORDER BY id",
    "SELECT id FROM a WHERE 10 / (x - #) = 1 ORDER BY id",
    "UPDATE a SET x = x + 1 WHERE x = # RETURNING id, x = 1",
    "DELETE FROM b WHERE z = # AND a = #",
    "UPDATE a SET y = '@' WHERE id = #",
];

#[test]
fn a_plan_that_is_used_again_gives_the_same() {
    let mut rng = Rng::new(7);
    let (mut again, mut new) = (Database::in_memory().connect(), Database::in_memory().connect());
    let mut both = |sql: &str| {
        let (ours, expected) = (again.execute(sql).map(|mut o| o.pop()), afresh(&mut new, sql));
        match (ours, expected) {
            (Ok(ours), Ok(expected)) => {
                assert_eq!(ours.map_or_else(Vec::new, |o| o.rows()), expected, "{sql}");
            }
            (Err(ours), Err(expected)) => {
                assert_eq!(ours.render(sql), expected.render(sql), "{sql}");
            }
            (ours, expected) => panic!("{sql}\n{ours:?}\n{expected:?}"),
        }
    };
    both("CREATE TABLE a (id INTEGER PRIMARY KEY, x INTEGER, y TEXT, day DATE)");
    both("CREATE TABLE b (id INTEGER PRIMARY KEY, a INTEGER REFERENCES a, z INTEGER)");
    both(
        "INSERT INTO a SELECT n, n % 7, 'text ' || n % 5, date '2024-01-01' + n % 30 FROM generate_series(1, 300) g(n)",
    );
    both("INSERT INTO b SELECT n, 1 + n % 300, n % 3 FROM generate_series(1, 900) g(n)");
    let mut changes = [
        "CREATE INDEX by_x ON a (x)",
        "ANALYZE",
        "CREATE INDEX by_a ON b (a, z)",
        "CREATE UNIQUE INDEX by_y ON a (y, id)",
        "ANALYZE",
        "ALTER TABLE a ADD COLUMN more INTEGER DEFAULT 3",
        "DROP INDEX by_x",
        "BEGIN",
        "INSERT INTO a (x, y) VALUES (3, 'text 1')",
        "ROLLBACK",
        "ALTER TABLE a DROP COLUMN more",
        "VACUUM",
        "DROP TABLE b",
    ]
    .into_iter();
    for i in 0..7000 {
        if i % 500 == 499 {
            changes.next().into_iter().for_each(&mut both);
        }
        let mut sql = String::new();
        for c in SHAPES[rng.below(SHAPES.len() as u64) as usize].chars() {
            match c {
                '#' => sql += &rng.below(12).to_string(),
                '@' => sql += &format!("text {}", rng.below(6)),
                c => sql.push(c),
            }
        }
        both(&sql);
    }
}
