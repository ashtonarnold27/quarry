//! A prepared `INSERT` takes a shorter way than one that is read each time.
//! Both must add the same rows and refuse the same ones.

use quarry::util::Rng;
use quarry::{Connection, Database, Outcome, Row, Value};

const SETUP: &str = "
    CREATE TABLE log (id INTEGER PRIMARY KEY, what TEXT);
    CREATE TABLE things (
        id INTEGER PRIMARY KEY,
        n INTEGER DEFAULT 7 CHECK (n < 90),
        r REAL,
        price NUMERIC(6, 2),
        name TEXT NOT NULL DEFAULT 'none',
        day DATE,
        at TIMESTAMP,
        yes BOOLEAN,
        parent INTEGER REFERENCES things,
        twice INTEGER GENERATED ALWAYS AS (n * 2) STORED,
        UNIQUE (n, name)
    );
    CREATE TRIGGER noted AFTER INSERT ON things WHEN (NEW.n > 50)
    BEGIN INSERT INTO log (what) VALUES (NEW.name); END;";

const INSERTS: [&str; 6] = [
    "INSERT INTO things (id, n, r, price, name, day, at, yes, parent) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    "INSERT INTO things (n, name) VALUES ($2, $5)",
    "INSERT INTO things (n, name, parent) VALUES ($2, $5, $9), ($1, 'fixed', NULL)",
    "INSERT INTO things (name, price, day) VALUES ($5, 12.345, '2024-02-29')",
    "INSERT INTO things (r, name) VALUES ($3 + 1, upper($5))",
    "INSERT INTO things (n, name) VALUES ($2, $5) ON CONFLICT DO NOTHING",
];

fn below(rng: &mut Rng, n: usize) -> usize {
    rng.below(n as u64) as usize
}

fn row(rng: &mut Rng) -> Row {
    let mut pick = |usual: &[&str]| {
        // Sometimes a value of any other type.
        let any = ["NULL", "3", "2.5", "1e2", "'x'", "'7'", "TRUE", "DATE '2024-01-01'"];
        let from = if below(rng, 12) == 0 { &any[..] } else { usual };
        from[below(rng, from.len())].to_string()
    };
    let texts = [
        pick(&["1", "2", "3", "4", "5", "60", "61", "NULL"]),
        pick(&["1", "2", "55", "56", "89", "90", "NULL"]),
        pick(&["0.5e0", "4", "2.25", "NULL"]),
        pick(&["1.005", "9999.994", "12", "NULL"]),
        pick(&["'a'", "'b'", "''", "'é'"]),
        pick(&["DATE '2024-02-29'", "'2024-02-30'", "'1999-12-31'"]),
        pick(&["TIMESTAMP '2024-02-29 10:00:00'", "DATE '2024-02-29'", "'2024-02-29 08:00:00'"]),
        pick(&["TRUE", "FALSE", "'yes'"]),
        pick(&["NULL", "NULL", "1", "2", "77"]),
    ];
    let sql = format!("SELECT {}", texts.join(", "));
    Database::in_memory().connect().query(&sql).unwrap().remove(0)
}

fn all(connection: &mut Connection) -> Vec<Vec<Row>> {
    ["SELECT * FROM things ORDER BY id", "SELECT * FROM log ORDER BY id"]
        .map(|sql| connection.query(sql).unwrap())
        .into()
}

fn connect() -> Connection {
    let mut connection = Database::in_memory().connect();
    connection.execute(SETUP).unwrap();
    connection
}

fn count(outcome: Outcome) -> u64 {
    if let Outcome::Changed(count) = outcome { count } else { panic!("an INSERT changes") }
}

#[test]
fn a_prepared_insert_does_the_same_as_its_text() {
    let mut rng = Rng::new(1);
    let (mut added, mut refused) = (0, 0);
    for round in 0..60 {
        let (mut long, mut short, mut together) = (connect(), connect(), connect());
        let mut prepared = INSERTS.map(|sql| short.prepare(sql).unwrap());
        let mut many = INSERTS.map(|sql| together.prepare(sql).unwrap());
        for step in 0..40 {
            if round % 4 == 0 && step == 20 {
                for connection in [&mut long, &mut short, &mut together] {
                    connection.execute("ALTER TABLE things ADD COLUMN more INTEGER DEFAULT 3; CREATE INDEX by_day ON things (day)").unwrap();
                }
            }
            let which = below(&mut rng, INSERTS.len());
            let rows: Vec<Row> = (0..=below(&mut rng, 3)).map(|_| row(&mut rng)).collect();

            // Row by row, where the first mistake ends it.
            let run = |run: &mut dyn FnMut(&[Value]) -> quarry::Result<Vec<Outcome>>| {
                let mut sum = 0;
                for (i, row) in rows.iter().enumerate() {
                    match run(row) {
                        Ok(mut outcomes) => sum += count(outcomes.remove(0)),
                        Err(error) => return Err((i, error.to_string())),
                    }
                }
                Ok(sum)
            };
            for connection in [&mut long, &mut short] {
                connection.execute("BEGIN; SAVEPOINT s").unwrap();
            }
            let expected = run(&mut |row| long.execute_with(INSERTS[which], row));
            let found = run(&mut |row| Ok(vec![short.run_prepared(&mut prepared[which], row)?]));
            assert_eq!(found, expected, "{} {rows:?}", INSERTS[which]);
            let end = if expected.is_ok() { "COMMIT" } else { "ROLLBACK" };
            long.execute(end).unwrap();
            short.execute(end).unwrap();

            let mut done = 0;
            let found = together.insert_all(&mut many[which], &rows, &mut done);
            // Together, a row may refer to a later one.
            match (found, &expected) {
                (Ok(count), Ok(expected)) => {
                    assert_eq!(count, *expected);
                    added += count;
                }
                (Err(error), Err((at, expected))) => {
                    refused += 1;
                    if !expected.contains("refers to") && done < rows.len() {
                        assert_eq!((done, error.to_string()), (*at, expected.clone()));
                    }
                }
                (Ok(_), Err((_, error))) if error.contains("refers to") => {
                    // Start again from the same place.
                    together = connect();
                    many = INSERTS.map(|sql| together.prepare(sql).unwrap());
                    break;
                }
                (found, expected) => panic!("{found:?} is not {expected:?} for {rows:?}"),
            }
            let expected = all(&mut long);
            assert_eq!(all(&mut short), expected);
            assert_eq!(all(&mut together), expected);
        }
        for connection in [long, short, together] {
            connection.database().check().unwrap();
        }
    }
    assert!(added > 500 && refused > 300, "{added} rows were added, {refused} statements refused");
}
