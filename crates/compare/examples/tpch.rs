//! Runs TPC-H here and in SQLite: `cargo run --release -p compare --example
//! tpch -- 0.1`. The number is the scale. Prints a table in Markdown. With the
//! number of a query behind it, shows how that one runs.

use std::time::{Duration, Instant};

use compare::{compare, quarry_rows, sqlite, sqlite_rows, tpch};
use quarry::Database;

/// The best of a few runs, so that neither side pays for a busy machine.
fn best<T>(mut run: impl FnMut() -> T) -> (T, Duration) {
    let start = Instant::now();
    let mut best: Option<(T, Duration)> = None;
    for _ in 0..5 {
        let before = Instant::now();
        let result = run();
        let time = before.elapsed();
        if best.as_ref().is_none_or(|(_, least)| time < *least) {
            best = Some((result, time));
        }
        if start.elapsed().as_secs() >= 4 {
            break;
        }
    }
    best.expect("it ran")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let scale: f64 = args.next().map_or(Ok(0.1), |a| a.parse())?;
    let only: Option<usize> = args.next().map(|a| a.parse()).transpose()?;
    let mut connection = Database::in_memory().connect();
    let theirs = sqlite();
    let (mut here, mut there) = (Duration::ZERO, Duration::ZERO);
    for statement in tpch::statements(scale) {
        let before = Instant::now();
        connection.execute(&statement)?;
        here += before.elapsed();
        let before = Instant::now();
        theirs.execute_batch(&statement)?;
        there += before.elapsed();
    }
    eprintln!("Loaded in {here:.1?} here and {there:.1?} in SQLite");

    println!("| Query | Rows | Quarry | SQLite | Quarry is |\n| --- | ---: | ---: | ---: | ---: |");
    let mut product = 1.0;
    let mut count = 0;
    for query in tpch::queries(scale) {
        if only.is_some_and(|n| n != query.number) {
            continue;
        }
        if only.is_some() {
            for row in connection.query(&format!("EXPLAIN ANALYZE {}", query.sql))? {
                eprintln!("{}", row.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("  "));
            }
        }
        let (ours, here) = best(|| quarry_rows(&mut connection, &query.sql));
        let ours = ours.map_err(|e| e.render(&query.sql))?;
        let (expected, there) = best(|| sqlite_rows(&theirs, &query.for_sqlite()));
        let same = compare(&ours, &expected?, &[]);
        let ratio = there.as_secs_f64() / here.as_secs_f64();
        product *= ratio;
        count += 1;
        let ms = |time: Duration| format!("{:.1} ms", time.as_secs_f64() * 1e3);
        let word = match same {
            Err(e) => format!("**wrong**: {e}"),
            Ok(()) if ratio >= 1.0 => format!("{ratio:.1}× faster"),
            Ok(()) => format!("{:.1}× slower", 1.0 / ratio),
        };
        let (number, name, rows) = (query.number, query.name, ours.len());
        println!("| {number}. {name} | {rows} | {} | {} | {word} |", ms(here), ms(there));
    }
    println!(
        "\nGeometric mean: {:.2} times the speed of SQLite",
        f64::powf(product, 1.0 / count as f64)
    );
    Ok(())
}
