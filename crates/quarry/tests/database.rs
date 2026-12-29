//! Transactions, as seen from SQL: several connections, crashes and reopening.

use quarry::storage::file::SimDisk;
use quarry::storage::pager::PagerOptions;
use quarry::util::Rng;
use quarry::{Connection, Database, ErrorKind, Result, Value};

fn number(connection: &mut Connection, sql: &str) -> i64 {
    match connection.query(sql).unwrap()[0][0] {
        Value::Integer(i) => i,
        ref other => panic!("{sql} gave {other}"),
    }
}

fn kind<T>(result: Result<T>) -> ErrorKind {
    result.err().expect("it fails").kind()
}

fn bank() -> Database {
    let database = Database::in_memory();
    let sql =
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER CHECK (balance >= 0));
               INSERT INTO accounts SELECT n, 100 FROM generate_series(1, 10) AS n";
    database.connect().execute(sql).unwrap();
    database
}

#[test]
fn a_reader_keeps_its_snapshot() {
    let database = bank();
    let (mut reader, mut writer) = (database.connect(), database.connect());
    reader.execute("BEGIN").unwrap();
    assert_eq!(number(&mut reader, "SELECT sum(balance) FROM accounts"), 1000);
    writer.execute("UPDATE accounts SET balance = 0; CREATE TABLE new (x INTEGER)").unwrap();
    assert_eq!(number(&mut reader, "SELECT sum(balance) FROM accounts"), 1000);
    assert_eq!(kind(reader.query("SELECT * FROM new")), ErrorKind::Name);
    // Writing on top of what it no longer sees would lose the other change.
    assert_eq!(kind(reader.execute("DELETE FROM accounts")), ErrorKind::Conflict);
    reader.execute("ROLLBACK").unwrap();
    assert_eq!(number(&mut reader, "SELECT sum(balance) FROM accounts"), 0);
    assert_eq!(number(&mut reader, "SELECT count(*) FROM new"), 0);
}

#[test]
fn there_is_one_writer_at_a_time() {
    let database = bank();
    let (mut first, mut second) = (database.connect(), database.connect());
    first.execute("BEGIN; UPDATE accounts SET balance = 1 WHERE id = 1").unwrap();
    assert_eq!(kind(second.execute("DELETE FROM accounts")), ErrorKind::Busy);
    assert_eq!(kind(second.execute("BEGIN IMMEDIATE")), ErrorKind::Busy);
    // Nobody sees a change before it is committed.
    assert_eq!(number(&mut second, "SELECT balance FROM accounts WHERE id = 1"), 100);
    first.execute("COMMIT").unwrap();
    assert_eq!(number(&mut second, "SELECT balance FROM accounts WHERE id = 1"), 1);
    second.execute("DELETE FROM accounts").unwrap();
}

#[test]
fn a_failed_statement_leaves_nothing_behind() {
    let database = bank();
    let mut connection = database.connect();
    connection.execute("BEGIN; UPDATE accounts SET balance = 50 WHERE id = 1").unwrap();
    // Fails at the last row, after nine others were changed.
    let failing = "UPDATE accounts SET balance = CASE WHEN id = 10 THEN -1 ELSE 0 END";
    assert_eq!(kind(connection.execute(failing)), ErrorKind::Constraint);
    assert_eq!(number(&mut connection, "SELECT sum(balance) FROM accounts"), 950);
    connection.execute("COMMIT").unwrap();
    assert_eq!(number(&mut connection, "SELECT sum(balance) FROM accounts"), 950);
}

#[test]
fn schema_changes_roll_back() {
    let database = bank();
    let mut connection = database.connect();
    connection
        .execute("BEGIN; ALTER TABLE accounts RENAME TO a; CREATE INDEX i ON a (balance); ROLLBACK")
        .unwrap();
    assert_eq!(number(&mut connection, "SELECT count(*) FROM accounts"), 10);
    assert_eq!(number(&mut connection, "SELECT count(*) FROM quarry_indexes"), 0);
    connection.execute("BEGIN; SAVEPOINT s; DROP TABLE accounts; ROLLBACK TO s; COMMIT").unwrap();
    assert_eq!(number(&mut connection, "SELECT count(*) FROM accounts"), 10);
    database.check().unwrap();
}

/// Moves money between random accounts. The sum never changes.
fn transfer(connection: &mut Connection, rng: &mut Rng) -> Result<()> {
    let (from, to, amount) = (1 + rng.below(10), 1 + rng.below(10), rng.below(20));
    connection.execute(&format!(
        "BEGIN IMMEDIATE;
         UPDATE accounts SET balance = balance - {amount} WHERE id = {from};
         UPDATE accounts SET balance = balance + {amount} WHERE id = {to};
         COMMIT"
    ))?;
    Ok(())
}

#[test]
fn threads_never_see_money_appear_or_vanish() {
    let database = bank();
    std::thread::scope(|scope| {
        for seed in 0..4 {
            let database = &database;
            scope.spawn(move || {
                let (mut connection, mut rng) = (database.connect(), Rng::new(seed));
                let mut done = 0;
                while done < 200 {
                    match transfer(&mut connection, &mut rng) {
                        Ok(()) => done += 1,
                        Err(e) => {
                            assert!(matches!(e.kind(), ErrorKind::Busy | ErrorKind::Constraint));
                            let _ = connection.execute("ROLLBACK");
                            std::thread::yield_now();
                        }
                    }
                }
            });
        }
        for _ in 0..2 {
            scope.spawn(|| {
                let mut connection = database.connect();
                for _ in 0..500 {
                    assert_eq!(number(&mut connection, "SELECT sum(balance) FROM accounts"), 1000);
                }
            });
        }
    });
    database.check().unwrap();
}

/// Each transaction moves money, writes a line to an indexed journal and
/// deletes an old one. Whatever moment the power fails, the database opens
/// again with exactly the first `n` transactions, and no reported one is
/// missing.
#[test]
fn transactions_survive_a_loss_of_power() {
    let options = PagerOptions { cache_pages: 16, sync: true, checkpoint_frames: 60 };
    for seed in 0..150 {
        let mut rng = Rng::new(seed);
        let mut disk = SimDisk::default();
        let (mut reported, mut attempted) = (0, 0);
        for _ in 0..4 {
            disk.cut_power_after(rng.below(250));
            let _ = (|| -> Result<()> {
                let (db, wal) = disk.files();
                let mut connection = Database::open_on(db, wal, options)?.connect();
                loop {
                    let n = reported + 1;
                    let line = "x".repeat(rng.below(600) as usize);
                    let (from, to) = (1 + rng.below(10), 1 + rng.below(10));
                    let sql = if n == 1 {
                        "BEGIN; CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER);
                         CREATE TABLE journal (n INTEGER PRIMARY KEY, line TEXT, account INTEGER REFERENCES accounts);
                         CREATE UNIQUE INDEX by_line ON journal (line, n);
                         CREATE INDEX by_account ON journal (account);
                         INSERT INTO accounts SELECT n, 100 FROM generate_series(1, 10) AS n;
                         INSERT INTO journal VALUES (1, '', 1); COMMIT"
                            .into()
                    } else {
                        format!(
                            "BEGIN; UPDATE accounts SET balance = balance - 1 WHERE id = {from};
                             UPDATE accounts SET balance = balance + 1 WHERE id = {to};
                             INSERT INTO journal VALUES ({n}, '{line}', {from});
                             DELETE FROM journal WHERE n = {n} - 20; COMMIT"
                        )
                    };
                    attempted = n;
                    connection.execute(&sql)?;
                    reported = n;
                }
            })();
            disk = disk.crash(rng.next_u64());
            let (db, wal) = disk.files();
            let database = Database::open_on(db, wal, options).unwrap();
            database.check().unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            let mut connection = database.connect();
            let found = if number(&mut connection, "SELECT count(*) FROM quarry_tables") == 0 {
                0
            } else {
                assert_eq!(number(&mut connection, "SELECT sum(balance) FROM accounts"), 1000);
                let newest = number(&mut connection, "SELECT max(n) FROM journal");
                let lines = number(&mut connection, "SELECT count(*) FROM journal");
                assert_eq!(lines, newest.min(20), "seed {seed}: a transaction is there in part");
                newest
            };
            assert!((reported..=attempted).contains(&found), "seed {seed}: {found} transactions");
            reported = found;
            attempted = found;
        }
    }
}

#[test]
fn a_file_keeps_everything() {
    let folder = std::env::temp_dir().join(format!("quarry-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("test.quarry");
    {
        let mut connection = Database::open(&path).unwrap().connect();
        connection
            .execute(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT UNIQUE, day DATE DEFAULT '2024-02-29');
                 CREATE VIEW v AS SELECT upper(name) AS n FROM t;
                 INSERT INTO t (name) VALUES ('a'), ('b'); ANALYZE",
            )
            .unwrap();
        // The file is locked while it is open.
        assert_eq!(kind(Database::open(&path).map(drop)), ErrorKind::Busy);
    }
    let mut connection = Database::open(&path).unwrap().connect();
    assert_eq!(connection.query("SELECT n FROM v").unwrap()[1][0], Value::text("B"));
    assert_eq!(
        kind(connection.execute("INSERT INTO t (name) VALUES ('a')")),
        ErrorKind::Constraint
    );
    connection.execute("CHECKPOINT").unwrap();
    drop(connection);
    std::fs::write(&path, b"not a database at all").unwrap();
    assert_eq!(kind(Database::open(&path).map(drop)), ErrorKind::Corrupt);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_greedy_query_ends_with_an_error() {
    let database = bank();
    let mut connection = database.connect();
    connection.max_memory = 1 << 20;
    let many = "generate_series(1, 200000) AS a (n)";
    for sql in [
        &format!("SELECT * FROM {many}"),
        &format!("SELECT count(*) FROM (SELECT DISTINCT n FROM {many}) AS d"),
        &format!("SELECT n FROM {many} ORDER BY -n LIMIT 1 OFFSET 199000"),
        &format!("SELECT count(DISTINCT n) FROM {many}"),
        &format!("SELECT length(string_agg('x', '')) FROM {many}"),
        &format!(
            "SELECT sum(r) FROM (SELECT row_number() OVER (ORDER BY n) AS r FROM {many}) AS w"
        ),
        &format!("SELECT count(*) FROM {many} JOIN (SELECT n AS m FROM {many}) AS b ON m = n"),
        &format!("SELECT count(*) FROM accounts WHERE balance NOT IN (SELECT n + 200 FROM {many})"),
        &format!(
            "SELECT count(*) FROM (SELECT n FROM {many} INTERSECT SELECT n + 1 FROM {many}) AS i"
        ),
        "WITH RECURSIVE r (s) AS (SELECT 'ab' UNION ALL SELECT s || s FROM r) SELECT count(*) FROM r",
    ] {
        let kind = connection.query(sql).expect_err(sql).kind();
        assert!(matches!(kind, ErrorKind::Interrupted | ErrorKind::Runtime), "{sql}: {kind:?}");
    }
    // Memory comes back when a part of the query starts again.
    let sql = "SELECT count(*) FROM generate_series(1, 300) AS a (n)
               WHERE n >= (SELECT max(m) FROM (SELECT DISTINCT m FROM generate_series(1, 300) AS s (m) WHERE m + n > n) AS d)";
    connection.planner.rules.decorrelate = false;
    assert_eq!(number(&mut connection, sql), 1);
}

/// Pairs of tables that nothing links to other pairs. Up to eight tables the
/// planner tries every shape of tree, then only some, and then it is greedy.
#[test]
fn tables_can_fall_into_groups() {
    let database = bank();
    let mut connection = database.connect();
    for pairs in 1..=8 {
        let tables: Vec<_> = (0..pairs * 2).map(|i| format!("accounts AS t{i}")).collect();
        let links: Vec<_> = (0..pairs)
            .map(|p| format!("t{0}.id = t{1}.id AND t{1}.id <= 2", 2 * p, 2 * p + 1))
            .collect();
        let sql =
            format!("SELECT count(*) FROM {} WHERE {}", tables.join(", "), links.join(" AND "));
        assert_eq!(number(&mut connection, &sql), 1 << pairs);
    }
}

#[test]
fn a_prepared_query_keeps_up_with_changes() {
    let database = bank();
    let mut connection = database.connect();
    let mut ask = connection.prepare("SELECT balance FROM accounts WHERE id = $1").unwrap();
    let mut change = connection.prepare("UPDATE accounts SET balance = $2 WHERE id = $1").unwrap();
    let mut balance = |connection: &mut Connection, id: Value| {
        let rows = connection.run_prepared(&mut ask, &[id]).unwrap().rows();
        rows.first().map(|row| row[0].clone())
    };
    assert_eq!(balance(&mut connection, 1.into()), Some(100.into()));
    connection.run_prepared(&mut change, &[1.into(), 7.into()]).unwrap();
    assert_eq!(balance(&mut connection, 1.into()), Some(7.into()));
    assert_eq!(balance(&mut connection, 2.into()), Some(100.into()));
    // Other types, and a NULL that equals nothing.
    assert_eq!(balance(&mut connection, 2.0.into()), Some(100.into()));
    assert_eq!(balance(&mut connection, Value::Null), None);
    // A new table under the old name.
    connection
        .execute(
            "DROP TABLE accounts; CREATE TABLE accounts (balance TEXT, id INTEGER);
             INSERT INTO accounts VALUES ('much', 1)",
        )
        .unwrap();
    assert_eq!(balance(&mut connection, 1.into()), Some("much".into()));
    // The values themselves may be needed for the plan.
    let mut first = connection.prepare("SELECT $1 LIMIT $2").unwrap();
    for (limit, rows) in [(1, 1), (0, 0), (1, 1)] {
        let outcome = connection.run_prepared(&mut first, &["x".into(), limit.into()]).unwrap();
        assert_eq!(outcome.rows().len(), rows);
    }
    assert_eq!(kind(connection.prepare("SELECT 1; SELECT 2")), ErrorKind::Syntax);
    assert_eq!(kind(connection.run_prepared(&mut first, &[])), ErrorKind::Name);
}

#[test]
fn an_index_scan_passes_over_repeats() {
    let mut connection = Database::in_memory().connect();
    // Few values that come often, and many that come a few times. Texts that
    // begin alike, one with a zero byte, must stay apart.
    connection
        .execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, word TEXT, day INTEGER, many INTEGER);
             INSERT INTO t SELECT i,
                    CASE i % 5 WHEN 0 THEN NULL WHEN 1 THEN 'a' WHEN 2 THEN 'ab'
                               WHEN 3 THEN 'a\u{0}' ELSE '' END,
                    i % 7, i % 500
             FROM generate_series(1, 2000) AS s(i);
             CREATE INDEX word_day ON t (word, day);
             CREATE INDEX many ON t (many);
             ANALYZE",
        )
        .unwrap();
    let queries = [
        ("SELECT DISTINCT word FROM t", 5),
        ("SELECT DISTINCT word FROM t ORDER BY word DESC", 5),
        ("SELECT DISTINCT word, day FROM t", 35),
        ("SELECT DISTINCT day FROM t WHERE word = 'ab' AND day > 2", 4),
        ("SELECT DISTINCT word FROM t WHERE word IN ('a', 'ab', 'x')", 2),
        ("SELECT DISTINCT many FROM t WHERE many % 2 = 0", 250),
        ("SELECT word, min(day), count(DISTINCT day) FROM t GROUP BY word", 5),
    ];
    for (sql, count) in queries {
        let sorted = |connection: &mut Connection| {
            let mut rows = connection.execute(sql).unwrap().remove(0).rows();
            rows.sort();
            rows
        };
        connection.planner.index_scans = false;
        let expected = sorted(&mut connection);
        assert_eq!(expected.len(), count, "{sql}");
        connection.planner.index_scans = true;
        assert_eq!(sorted(&mut connection), expected, "{sql}");
        let plan = connection.execute(&format!("EXPLAIN {sql}")).unwrap().remove(0).rows();
        assert!(format!("{plan:?}").contains("without repeats"), "{sql}: {plan:?}");
        assert_eq!(format!("{plan:?}").contains("backwards"), sql.ends_with("DESC"), "{plan:?}");
    }
    // Here every row counts.
    for sql in ["SELECT word, count(*) FROM t GROUP BY word", "SELECT sum(many) FROM t"] {
        let plan = connection.execute(&format!("EXPLAIN {sql}")).unwrap().remove(0).rows();
        assert!(!format!("{plan:?}").contains("without repeats"), "{sql}: {plan:?}");
    }
}

#[test]
fn a_dropped_column_leaves_every_row() {
    let database = Database::in_memory();
    let mut connection = database.connect();
    connection
        .execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, long TEXT, a INTEGER, b TEXT);
             INSERT INTO t SELECT n * 3, repeat('x', n % 7000), n, 'b' || n
             FROM generate_series(1, 2500) AS n;
             CREATE INDEX by_b ON t (b);
             ALTER TABLE t ADD COLUMN c INTEGER DEFAULT 7;
             BEGIN; ALTER TABLE t DROP COLUMN long; ROLLBACK",
        )
        .unwrap();
    assert!(number(&mut connection, "SELECT sum(length(long)) FROM t") > 2_000_000);
    connection.execute("ALTER TABLE t DROP COLUMN long").unwrap();
    assert_eq!(database.check().unwrap(), 2500);
    assert_eq!(number(&mut connection, "SELECT sum(a * 3 - id + c) FROM t"), 2500 * 7);
    assert_eq!(number(&mut connection, "SELECT a FROM t WHERE b = 'b77'"), 77);
}

/// Loads rows, deletes most, and vacuums, while the power may fail at any
/// moment. The rows stay, and in the end the file is small.
#[test]
fn a_vacuum_survives_a_loss_of_power() {
    let options = PagerOptions { cache_pages: 16, sync: true, checkpoint_frames: 0 };
    let load = "CREATE TABLE a (id INTEGER PRIMARY KEY, long TEXT);
                CREATE TABLE b (id INTEGER PRIMARY KEY, a INTEGER, text TEXT);
                CREATE INDEX by_a ON b (a, text);
                INSERT INTO a SELECT n, repeat('x', n * 97 % 9000) FROM generate_series(1, 150) AS n;
                INSERT INTO b SELECT n, n % 7, 'text ' || n FROM generate_series(1, 1500) AS n;
                CREATE TABLE late (x TEXT); INSERT INTO late VALUES ('here');
                CHECKPOINT;
                DELETE FROM a WHERE id % 5 <> 0; DELETE FROM b WHERE id % 9 <> 0";
    let sums = "SELECT sum(id) FROM a UNION ALL SELECT sum(length(long)) FROM a
                UNION ALL SELECT sum(id * a) FROM b UNION ALL SELECT count(*) FROM b WHERE a = 3
                UNION ALL SELECT length(x) FROM late";
    let mut wanted = None;
    let mut cuts = 0;
    for power in (0..).step_by(3) {
        let mut disk = SimDisk::default();
        let (db, wal) = disk.files();
        let mut connection = Database::open_on(db, wal, options).unwrap().connect();
        connection.execute(load).unwrap();
        let rows = connection.query(sums).unwrap();
        assert_eq!(*wanted.get_or_insert(rows.clone()), rows);
        disk.cut_power_after(power);
        let done = connection.execute("VACUUM").is_ok();
        cuts += u32::from(!done);
        drop(connection);
        if !done {
            disk = disk.crash(power);
        }
        let (db, wal) = disk.files();
        let database = Database::open_on(db, wal, options).unwrap();
        database.check().unwrap_or_else(|e| panic!("power {power}: {e}"));
        let mut connection = database.connect();
        assert_eq!(connection.query(sums).unwrap(), rows, "power {power}");
        connection.execute("VACUUM").unwrap();
        database.check().unwrap();
        let meta = database.snapshot().unwrap().0.meta;
        assert_eq!(meta.free_count, 0);
        assert!(meta.page_count < 80, "{} pages", meta.page_count);
        assert_eq!(disk.files().0.len().unwrap(), u64::from(meta.page_count) * 4096);
        assert_eq!(connection.query(sums).unwrap(), rows, "power {power}");
        if done {
            break;
        }
    }
    assert!(cuts > 10, "{cuts}");
}

#[test]
fn a_vacuum_is_a_part_of_its_transaction() {
    let database = bank();
    let (mut connection, mut reader) = (database.connect(), database.connect());
    connection
        .execute("CREATE TABLE t (x TEXT); INSERT INTO t SELECT repeat('y', 500) FROM generate_series(1, 500) AS n")
        .unwrap();
    connection.execute("CREATE INDEX last ON accounts (balance)").unwrap();
    reader.execute("BEGIN").unwrap();
    assert_eq!(number(&mut reader, "SELECT count(*) FROM t"), 500);
    connection.execute("BEGIN; DROP TABLE t; VACUUM; ROLLBACK").unwrap();
    assert_eq!(number(&mut connection, "SELECT count(*) FROM t"), 500);
    connection
        .execute("BEGIN; DROP TABLE t; VACUUM; INSERT INTO accounts VALUES (11, 5); COMMIT; VACUUM")
        .unwrap();
    assert_eq!(
        number(&mut connection, "SELECT sum(balance) FROM accounts WHERE balance > 0"),
        1005
    );
    assert_eq!(number(&mut reader, "SELECT count(*) FROM t"), 500);
    reader.execute("COMMIT; CHECKPOINT").unwrap();
    assert_eq!(number(&mut reader, "SELECT count(*) FROM accounts"), 11);
    database.check().unwrap();
}

#[test]
fn a_statement_tells_what_its_parameters_are() {
    use quarry::Type::*;
    let mut connection = Database::in_memory().connect();
    connection
        .execute(
            "CREATE TABLE pets (id INTEGER PRIMARY KEY, name TEXT, born DATE, weight REAL, wild BOOLEAN)",
        )
        .unwrap();
    let describe = |sql: &str| {
        let description = connection.describe(&connection.prepare(sql).unwrap()).unwrap();
        let fields = description
            .fields
            .map(|fields| fields.into_iter().map(|f| (f.name, f.ty)).collect::<Vec<_>>());
        (description.params, fields)
    };
    let field = |name: &str, ty| (name.to_string(), ty);
    assert_eq!(
        describe("SELECT name, $3 AS x FROM pets WHERE id = $1 AND born > $2 AND wild LIMIT $4"),
        (
            vec![Some(Integer), Some(Date), None, Some(Integer)],
            Some(vec![field("name", Some(Text)), field("x", None)])
        )
    );
    assert_eq!(
        describe("INSERT INTO pets (weight, name) VALUES ($1, $2), ($3, upper($4)) RETURNING id"),
        (
            vec![Some(Real), Some(Text), Some(Real), Some(Text)],
            Some(vec![field("id", Some(Integer))])
        )
    );
    assert_eq!(
        describe("UPDATE pets SET weight = weight + $1, wild = $2 WHERE name IN ($3) OR $4"),
        (vec![Some(Real), Some(Boolean), Some(Text), Some(Boolean)], None)
    );
    assert_eq!(
        describe("SELECT $1::date, name LIKE $2 FROM pets WHERE weight BETWEEN $3 AND 5"),
        (
            vec![Some(Date), Some(Text), Some(Real)],
            Some(vec![field("$1", Some(Date)), field("name LIKE $2", Some(Boolean))])
        )
    );
}
