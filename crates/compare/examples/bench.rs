//! Times the same work here and in SQLite: `cargo run --release -p compare
//! --example bench`. Prints a table in Markdown.
//!
//! Both get the SQL as text each time. The database is the one of the
//! playground, with the same indexes and with statistics in both.

use std::path::Path;
use std::time::{Duration, Instant};

use compare::{compare, prepared_rows, quarry_rows, sqlite, sqlite_rows};
use quarry::Database;

const QUERIES: [(&str, &str); 15] = [
    ("Look up one row by key", "SELECT * FROM tickets WHERE id = 31415"),
    ("Look up 13 rows by index", "SELECT id, price FROM tickets WHERE passenger = 900"),
    ("Filter 40,000 rows", "SELECT count(*) FROM tickets WHERE price > 100 AND class = 'sleeper'"),
    (
        "Group 40,000 rows",
        "SELECT class, count(*), sum(price), avg(price) FROM tickets GROUP BY class",
    ),
    ("Best 10 of 40,000", "SELECT id, price FROM tickets ORDER BY price DESC, id LIMIT 10"),
    ("Sort 40,000 rows", "SELECT id FROM tickets ORDER BY price, booked, id"),
    (
        "Join four tables, a few rows",
        "SELECT p.name, tr.day, t.price FROM passengers p JOIN tickets t ON t.passenger = p.id JOIN trips tr ON tr.id = t.trip JOIN trains n ON n.id = tr.train WHERE p.id = 77",
    ),
    (
        "Join five tables and group",
        "SELECT o.city, count(*), sum(t.price) FROM tickets t JOIN trips tr ON tr.id = t.trip JOIN legs l ON l.id = tr.leg JOIN stations o ON o.id = l.origin JOIN trains n ON n.id = tr.train WHERE n.operator = 'Sud Notte' GROUP BY o.city",
    ),
    (
        "Join without an index",
        "SELECT count(*) FROM passengers p JOIN stations s ON s.country = p.country WHERE s.platforms > 20",
    ),
    (
        "Correlated subquery",
        "SELECT count(*) FROM trips t WHERE delay > (SELECT 2 * avg(delay) FROM trips u WHERE u.train = t.train)",
    ),
    (
        "NOT EXISTS",
        "SELECT count(*) FROM passengers p WHERE NOT EXISTS (SELECT 1 FROM tickets t WHERE t.passenger = p.id AND t.class = 'suite')",
    ),
    ("Count distinct", "SELECT count(DISTINCT passenger) FROM tickets"),
    ("Distinct values, often repeated", "SELECT DISTINCT leg FROM trips"),
    (
        "Window over 8,000 rows",
        "SELECT day, sum(delay) OVER (PARTITION BY train ORDER BY day) FROM trips",
    ),
    (
        "Recursive: all cities from Lisbon",
        "WITH RECURSIVE reach(id) AS (SELECT id FROM stations WHERE city = 'Lisbon' UNION SELECT l.destination FROM reach r JOIN legs l ON l.origin = r.id) SELECT count(*) FROM reach",
    ),
];

/// The median time of one run.
fn measure(mut run: impl FnMut()) -> Duration {
    let start = Instant::now();
    let mut times = Vec::new();
    while times.len() < 5000 && (start.elapsed().as_millis() < 400 || times.is_empty()) {
        let before = Instant::now();
        run();
        times.push(before.elapsed());
    }
    times.sort_unstable();
    times[times.len() / 2]
}

fn row(name: &str, ours: Duration, theirs: Duration) {
    let show = |time: Duration| match time.as_secs_f64() * 1e6 {
        us if us < 9.95 => format!("{us:.1} µs"),
        us if us < 1000.0 => format!("{us:.0} µs"),
        us => format!("{:.1} ms", us / 1000.0),
    };
    let ratio = ours.as_secs_f64() / theirs.as_secs_f64();
    let word = if ratio < 1.0 {
        format!("{:.1}× faster", 1.0 / ratio)
    } else {
        format!("{ratio:.1}× slower")
    };
    println!("| {name} | {} | {} | {word} |", show(ours), show(theirs));
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("| Work | Quarry | SQLite | Quarry is |\n| --- | ---: | ---: | ---: |");
    let statements = samples::night_trains(1.0);
    let load_here = || {
        let database = Database::in_memory();
        let mut connection = database.connect();
        for sql in ["BEGIN"].into_iter().chain(statements.iter().map(String::as_str)) {
            connection.execute(sql).expect("the sample loads");
        }
        connection.execute("COMMIT").expect("the sample loads");
        connection
    };
    let load_there = || {
        let theirs = sqlite();
        for sql in ["BEGIN"].into_iter().chain(statements.iter().map(String::as_str)) {
            theirs.execute_batch(sql).expect("the sample loads");
        }
        theirs.execute_batch("COMMIT").expect("the sample loads");
        theirs
    };
    row(
        "Load 51,000 rows and build 8 indexes",
        measure(|| drop(load_here())),
        measure(|| drop(load_there())),
    );
    let (mut connection, theirs) = (load_here(), load_there());
    for (name, sql) in QUERIES {
        let (ours, expected) = (quarry_rows(&mut connection, sql)?, sqlite_rows(&theirs, sql)?);
        compare(&ours, &expected, &[]).map_err(|e| format!("{name}: {e}"))?;
        row(
            name,
            measure(|| drop(connection.query(sql).expect("it ran before"))),
            measure(|| drop(sqlite_rows(&theirs, sql).expect("it ran before"))),
        );
    }
    // The same as above, but read and planned only once.
    for (name, sql) in [QUERIES[0], QUERIES[1], QUERIES[6]] {
        let (mut ours, mut known) = (connection.prepare(sql)?, theirs.prepare(sql)?);
        row(
            &format!("{name}, prepared"),
            measure(|| drop(connection.run_prepared(&mut ours, &[]).expect("it ran before"))),
            measure(|| drop(prepared_rows(&mut known).expect("it ran before"))),
        );
    }
    let change = "UPDATE tickets SET price = price + 1 WHERE passenger < 100";
    row(
        "Change 7,000 rows",
        measure(|| drop(connection.execute(change).expect("it is valid"))),
        measure(|| theirs.execute_batch(change).expect("it is valid")),
    );
    commits(&std::env::temp_dir().join(format!("quarry-bench-{}", std::process::id())))
}

/// Small transactions that each wait for the disk, in both.
fn commits(folder: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(folder)?;
    let mut connection = Database::open(folder.join("q"))?.connect();
    let theirs = rusqlite::Connection::open(folder.join("s"))?;
    theirs.pragma_update(None, "journal_mode", "WAL")?;
    theirs.pragma_update(None, "synchronous", "FULL")?;
    let create = "CREATE TABLE t (id INTEGER PRIMARY KEY, x TEXT)";
    connection.execute(create)?;
    theirs.execute_batch(create)?;
    let insert = "INSERT INTO t (x) VALUES ('hello')";
    row(
        "Commit one row to disk",
        measure(|| drop(connection.execute(insert).expect("it is valid"))),
        measure(|| theirs.execute_batch(insert).expect("it is valid")),
    );
    std::fs::remove_dir_all(folder)?;
    Ok(())
}
