//! An index that is suggested has to keep its promise once it exists.

use compare::{quarry_rows, tpch};
use quarry::error::Result;
use quarry::{Connection, Database, Value};

fn cost(connection: &mut Connection, sql: &str) -> Result<(f64, String)> {
    let lines = connection.query(&format!("EXPLAIN {sql}"))?;
    let lines: Vec<_> = lines.iter().map(|row| row[0].to_string()).collect();
    let (_, rest) = lines[0].split_once("(cost ").expect("the first line has it");
    let cost = rest.split(',').next().and_then(|cost| cost.parse().ok());
    Ok((cost.expect("it is a number"), lines.join("\n")))
}

/// Builds what is suggested for a query and holds the planner to its word.
/// Gives the number of suggestions.
fn check(connection: &mut Connection, sql: &str) -> Result<usize> {
    let answer = quarry_rows(connection, sql)?;
    let suggestions = connection.query(&format!("SUGGEST INDEXES FOR {sql}"))?;
    connection.execute("BEGIN")?;
    for row in &suggestions {
        let [Value::Text(statement), _, Value::Real(promised), _] = &row[..] else {
            panic!("{row:?} is no suggestion");
        };
        connection.execute(statement)?;
        let (cost, plan) = cost(connection, sql)?;
        let name = statement.split(' ').nth(2).expect("it has a name");
        assert!(plan.contains(name), "{sql}\ndoes not use {statement}\n{plan}");
        let off = cost / promised;
        assert!((0.7..1.4).contains(&off), "{sql}\n{statement}\n{promised}, but {cost}\n{plan}");
    }
    assert_eq!(quarry_rows(connection, sql)?.len(), answer.len(), "{sql}");
    connection.execute("ROLLBACK")?;
    Ok(suggestions.len())
}

#[test]
fn suggested_indexes_keep_their_promise() {
    let mut connection = Database::in_memory().connect();
    for statement in samples::night_trains(0.5) {
        connection.execute(&statement).unwrap();
    }
    connection.execute("ANALYZE").unwrap();
    let queries = [
        "SELECT * FROM tickets WHERE booked = '2025-03-01'",
        "SELECT name FROM passengers WHERE country = 'Norway' ORDER BY born LIMIT 5",
        "SELECT count(*) FROM tickets WHERE class = 'suite' AND price > 300",
        "SELECT p.name, t.price FROM passengers p JOIN tickets t ON t.passenger = p.id
         WHERE p.name LIKE 'Ann%'",
        "SELECT * FROM trips WHERE delay IN (100, 101) ORDER BY day DESC",
        "SELECT max(price) FROM tickets",
        "SELECT class, max(price) FROM tickets GROUP BY class",
        "SELECT t.id FROM trips t WHERE t.delay > 60 AND EXISTS (
           SELECT 1 FROM tickets k WHERE k.trip = t.id AND k.price > 400)",
    ];
    for sql in queries {
        assert!(check(&mut connection, sql).unwrap() > 0, "nothing for {sql}");
    }
    // Nothing beats the key of a table.
    assert_eq!(check(&mut connection, "SELECT * FROM trips WHERE id = 7").unwrap(), 0);

    let mut connection = Database::in_memory().connect();
    for statement in tpch::statements(0.01) {
        connection.execute(&statement).unwrap();
    }
    let mut suggested = 0;
    for query in tpch::queries(0.01) {
        suggested += check(&mut connection, &query.sql).unwrap();
    }
    assert!(suggested > 10, "only {suggested}");
}
