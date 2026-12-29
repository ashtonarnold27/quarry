//! Talks to the server with a PostgreSQL driver that knows nothing of Quarry.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use chrono::{Days, NaiveDate};
use postgres::error::SqlState;
use postgres::fallible_iterator::FallibleIterator;
use postgres::{Client, NoTls, SimpleQueryMessage};
use quarry::Database;
use quarry_server::Server;

fn serve() -> SocketAddr {
    let (address, serve) =
        Server::new(Database::in_memory()).listen(&[([127, 0, 0, 1], 0).into()]).unwrap();
    thread::spawn(serve);
    address
}

fn connect(address: SocketAddr) -> Client {
    let port = address.port();
    Client::connect(&format!("host=127.0.0.1 port={port} user=test"), NoTls).unwrap()
}

#[test]
fn values_of_every_type_go_in_and_come_out() {
    let mut client = connect(serve());
    client
        .batch_execute(
            "CREATE TABLE things (id INTEGER PRIMARY KEY, name TEXT, size REAL, new BOOLEAN, made DATE)",
        )
        .unwrap();
    let insert = client.prepare("INSERT INTO things VALUES ($1, $2, $3, $4, $5)").unwrap();
    let day = |i: i64| NaiveDate::from_ymd_opt(1999, 12, 30).unwrap() + Days::new(i as u64);
    for i in 0..10_i64 {
        let name = (i != 3).then(|| format!("thing {i}"));
        let size = i as f64 / 2.0;
        let changed = client.execute(&insert, &[&i, &name, &size, &(i % 2 == 0), &day(i)]).unwrap();
        assert_eq!(changed, 1);
    }
    let rows = client
        .query(
            "SELECT id, name, size, new, made FROM things WHERE size >= $1 AND id < $2 ORDER BY id",
            &[&1.0, &5_i64],
        )
        .unwrap();
    let rows: Vec<(i64, Option<String>, f64, bool, NaiveDate)> =
        rows.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))).collect();
    assert_eq!(
        rows,
        [
            (2, Some("thing 2".into()), 1.0, true, day(2)),
            (3, None, 1.5, false, day(3)),
            (4, Some("thing 4".into()), 2.0, true, day(4))
        ]
    );
    // The type that the client names decides what this is.
    let time = SystemTime::UNIX_EPOCH + Duration::from_micros(1_709_231_405_250_000);
    let row = client
        .query_one("SELECT $1::timestamp, $1 + INTERVAL '1 day', 12.50::text", &[&time])
        .unwrap();
    assert_eq!(row.get::<_, SystemTime>(0), time);
    assert_eq!(row.get::<_, SystemTime>(1), time + Duration::from_secs(86_400));
    assert_eq!(row.get::<_, &str>(2), "12.50");
}

#[test]
fn arrays_go_in_and_come_out() {
    let mut client = connect(serve());
    client.batch_execute("CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT[], b REAL[])").unwrap();
    let insert = client.prepare("INSERT INTO t VALUES ($1, $2, $3)").unwrap();
    let texts = [None, Some(vec![]), Some(vec![Some("a \"b\""), None, Some("")])];
    for (id, a) in texts.iter().enumerate() {
        client.execute(&insert, &[&(id as i64), a, &vec![0.5, id as f64]]).unwrap();
    }
    for row in client.query("SELECT id, a, b FROM t", &[]).unwrap() {
        let id: i64 = row.get(0);
        assert_eq!(row.get::<_, Option<Vec<Option<&str>>>>(1), texts[id as usize]);
        assert_eq!(row.get::<_, Vec<f64>>(2), [0.5, id as f64]);
    }
    let rows = client.query("SELECT id FROM t WHERE id = ANY ($1)", &[&vec![2_i64, 0, 7]]).unwrap();
    let ids: Vec<i64> = rows.iter().map(|row| row.get(0)).collect();
    assert_eq!(ids, [0, 2]);
}

#[test]
fn errors_have_the_codes_of_postgresql_and_the_connection_survives() {
    let mut client = connect(serve());
    client
        .batch_execute(
            "CREATE TABLE a (id INTEGER PRIMARY KEY, n INTEGER NOT NULL CHECK (n > 0));
             CREATE TABLE b (a INTEGER REFERENCES a);
             INSERT INTO a VALUES (1, 1)",
        )
        .unwrap();
    for (sql, code) in [
        ("SELEC 1", SqlState::SYNTAX_ERROR),
        ("SELECT * FROM nowhere", SqlState::UNDEFINED_TABLE),
        ("SELECT x FROM a", SqlState::UNDEFINED_COLUMN),
        ("SELECT nothing(1)", SqlState::UNDEFINED_FUNCTION),
        ("INSERT INTO a VALUES (1, 2)", SqlState::UNIQUE_VIOLATION),
        ("INSERT INTO a VALUES (2, NULL)", SqlState::NOT_NULL_VIOLATION),
        ("INSERT INTO a VALUES (2, -5)", SqlState::CHECK_VIOLATION),
        ("INSERT INTO b VALUES (9)", SqlState::FOREIGN_KEY_VIOLATION),
        ("SELECT 1 / 0", SqlState::DIVISION_BY_ZERO),
        ("COMMIT", SqlState::INVALID_TRANSACTION_STATE),
    ] {
        let extended = client.query(sql, &[]).unwrap_err();
        assert_eq!(extended.code(), Some(&code), "{sql}: {extended:?}");
        let simple = client.simple_query(sql).unwrap_err();
        assert_eq!(simple.code(), Some(&code), "{sql}: {simple:?}");
    }
    assert_eq!(client.query_one("SELECT count(*) FROM a", &[]).unwrap().get::<_, i64>(0), 1);
}

#[test]
fn several_statements_in_one_message_happen_together_or_not_at_all() {
    let mut client = connect(serve());
    client.batch_execute("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    client.batch_execute("INSERT INTO t VALUES (1); INSERT INTO t VALUES (1)").unwrap_err();
    let answers = client
        .simple_query("SELECT count(*) AS n FROM t; INSERT INTO t VALUES (1), (2); SELECT id FROM t ORDER BY id")
        .unwrap();
    let shown: Vec<String> = answers
        .iter()
        .filter_map(|answer| match answer {
            SimpleQueryMessage::Row(row) => row.get(0).map(String::from),
            SimpleQueryMessage::CommandComplete(count) => Some(format!("({count})")),
            _ => None,
        })
        .collect();
    assert_eq!(shown, ["0", "(1)", "(2)", "1", "2", "(2)"]);
}

#[test]
fn transactions_of_two_clients_do_not_see_each_other() {
    let address = serve();
    let (mut one, mut two) = (connect(address), connect(address));
    one.batch_execute("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1)").unwrap();
    let sum = |client: &mut Client| {
        client.query_one("SELECT sum(n) FROM t", &[]).unwrap().get::<_, i64>(0)
    };
    let mut change = one.transaction().unwrap();
    change.execute("UPDATE t SET n = n + $1", &[&10_i64]).unwrap();
    assert_eq!(sum(&mut two), 1);
    // The second one waits for the first.
    let waiting = thread::spawn(move || {
        two.execute("UPDATE t SET n = n * 2", &[]).unwrap();
        two
    });
    thread::sleep(Duration::from_millis(50));
    change.commit().unwrap();
    assert_eq!(sum(&mut waiting.join().unwrap()), 22);
    // One that is dropped changes nothing.
    one.transaction().unwrap().execute("DELETE FROM t", &[]).unwrap();
    assert_eq!(sum(&mut one), 22);
}

#[test]
fn rows_can_be_fetched_a_few_at_a_time() {
    let mut client = connect(serve());
    let mut transaction = client.transaction().unwrap();
    let portal = transaction.bind("SELECT * FROM generate_series(1, 7)", &[]).unwrap();
    let mut sizes = Vec::new();
    loop {
        let rows = transaction.query_portal(&portal, 3).unwrap();
        sizes.push(rows.len());
        if rows.len() < 3 {
            break;
        }
    }
    assert_eq!(sizes, [3, 3, 1]);
    drop(transaction);
    let rows = client.query_raw("SELECT * FROM generate_series(1, 50000)", None::<i64>);
    assert_eq!(rows.unwrap().count().unwrap(), 50_000);
}

#[test]
fn a_long_query_can_be_stopped() {
    let mut client = connect(serve());
    let token = client.cancel_token();
    let stop = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        token.cancel_query(NoTls).unwrap();
    });
    let start = Instant::now();
    let endless = "SELECT count(*) FROM generate_series(1, 100000) a, generate_series(1, 100000) b WHERE a + b = 7";
    let error = client.query(endless, &[]).unwrap_err();
    assert_eq!(error.code(), Some(&SqlState::QUERY_CANCELED), "{error:?}");
    assert!(start.elapsed() < Duration::from_secs(20));
    stop.join().unwrap();
    assert_eq!(client.query_one("SELECT 5", &[]).unwrap().get::<_, i64>(0), 5);
}

#[test]
fn questions_about_postgresql_itself_get_an_answer() {
    let mut client = connect(serve());
    client.batch_execute("CREATE TABLE t (id INTEGER); CREATE VIEW v AS SELECT id FROM t").unwrap();
    client.batch_execute("SET search_path TO nowhere").unwrap();
    client.execute("SET extra_float_digits = 3", &[]).unwrap();
    let version: String = client.query_one("SELECT version()", &[]).unwrap().get(0);
    assert!(version.starts_with("PostgreSQL 16.0, played by Quarry"));
    // What psql sends for \d.
    let list = r#"SELECT n.nspname as "Schema",
          c.relname as "Name",
          CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' END as "Type",
          pg_catalog.pg_get_userbyid(c.relowner) as "Owner"
        FROM pg_catalog.pg_class c
             LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam
        WHERE c.relkind IN ('r','p','v','m','S','f','')
              AND n.nspname <> 'pg_catalog'
              AND n.nspname !~ '^pg_toast'
              AND n.nspname <> 'information_schema'
          AND pg_catalog.pg_table_is_visible(c.oid)
        ORDER BY 1,2;"#;
    let names: Vec<String> =
        client.query(list, &[]).unwrap().iter().map(|row| row.get("Name")).collect();
    assert_eq!(names, ["t", "v"]);
    // The first and the third question for \d t.
    let find = "SELECT c.oid, n.nspname, c.relname
        FROM pg_catalog.pg_class c
             LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname OPERATOR(pg_catalog.~) '^(t)$' COLLATE pg_catalog.default
          AND pg_catalog.pg_table_is_visible(c.oid)
        ORDER BY 2, 3;";
    let oid: i64 = client.query_one(find, &[]).unwrap().get(0);
    let columns = format!(
        "SELECT a.attname,
          pg_catalog.format_type(a.atttypid, a.atttypmod),
          (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid, true)
           FROM pg_catalog.pg_attrdef d
           WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum AND a.atthasdef),
          a.attnotnull,
          (SELECT c.collname FROM pg_catalog.pg_collation c, pg_catalog.pg_type t
           WHERE c.oid = a.attcollation AND t.oid = a.atttypid AND a.attcollation <> t.typcollation) AS attcollation
        FROM pg_catalog.pg_attribute a
        WHERE a.attrelid = '{oid}' AND a.attnum > 0 AND NOT a.attisdropped
        ORDER BY a.attnum;"
    );
    let column = client.query_one(&columns, &[]).unwrap();
    assert_eq!((column.get(0), column.get(1)), ("id", "bigint"));
}

/// Whatever comes in, the server goes on for the others.
#[test]
fn nonsense_ends_only_its_own_connection() {
    let address = serve();
    let mut client = connect(address);
    let hello = b"\0\0\0\x11\0\x03\0\0user\0me\0\0";
    let nonsense: [&[u8]; 6] = [
        b"GET / HTTP/1.1\r\n\r\n",
        b"\0\0\0\0",
        b"\xff\xff\xff\xff\0\x03\0\0",
        b"Q\0\0\0\x02",
        b"Q\0\0\0\x06ab",
        b"B\0\0\0\x0a\0\0\0\0\xff\xffE\0\0\0\x04D\0\0\0\x05x",
    ];
    for (i, bytes) in nonsense.iter().enumerate() {
        let mut stream = TcpStream::connect(address).unwrap();
        if i >= 3 {
            stream.write_all(hello).unwrap();
        }
        stream.write_all(bytes).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        // The server may close it with some of it unread.
        let _ = stream.read_to_end(&mut Vec::new());
    }
    assert_eq!(client.query_one("SELECT 5", &[]).unwrap().get::<_, i64>(0), 5);
}

#[test]
fn many_rows_are_copied_in_and_out() {
    let mut client = connect(serve());
    client.batch_execute("CREATE TABLE cities (id INTEGER PRIMARY KEY, name TEXT, size REAL, twice INTEGER GENERATED ALWAYS AS (id * 2) STORED)").unwrap();

    // The pieces end where they like, also in the middle of a letter.
    let text = "1\tLisbon\t0.5\n2\tA\\tB\\\\\t\\N\n3\tZürich\t0.4\n".as_bytes();
    let mut copy = client.copy_in("COPY cities FROM STDIN").unwrap();
    for piece in text.chunks(5) {
        copy.write_all(piece).unwrap();
        copy.flush().unwrap();
    }
    assert_eq!(copy.finish().unwrap(), 3);
    let mut out = Vec::new();
    client.copy_out("COPY cities TO STDOUT").unwrap().read_to_end(&mut out).unwrap();
    assert_eq!(String::from_utf8_lossy(&out), String::from_utf8_lossy(text));

    let csv = "COPY cities (name, id) FROM STDIN WITH (FORMAT csv, HEADER match, DELIMITER ';')";
    let mut copy = client.copy_in(csv).unwrap();
    copy.write_all(b"name;id\r\n\"Say \"\"hi\"\";\nor not\";4\r\n;5").unwrap();
    assert_eq!(copy.finish().unwrap(), 2);
    let query =
        "COPY (SELECT id, name, twice FROM cities WHERE id > 3 ORDER BY id) TO STDOUT CSV HEADER";
    let mut out = String::new();
    client.copy_out(query).unwrap().read_to_string(&mut out).unwrap();
    assert_eq!(out, "id,name,twice\n4,\"Say \"\"hi\"\";\nor not\",8\n5,,10\n");

    let mut binary = Vec::new();
    client.copy_out("COPY cities TO STDOUT BINARY").unwrap().read_to_end(&mut binary).unwrap();
    client.batch_execute("DELETE FROM cities").unwrap();
    let mut copy = client.copy_in("COPY cities FROM STDIN (FORMAT binary)").unwrap();
    copy.write_all(&binary).unwrap();
    assert_eq!(copy.finish().unwrap(), 5);
}

#[test]
fn a_copy_adds_all_rows_or_none() {
    let mut client = connect(serve());
    client.batch_execute("CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER)").unwrap();
    let mut transaction = client.transaction().unwrap();
    transaction.execute("INSERT INTO t VALUES (1, 1)", &[]).unwrap();
    let mut refused = |data: &str, code: SqlState, message: &str| {
        let mut inside = transaction.transaction().unwrap();
        let mut copy = inside.copy_in("COPY t FROM STDIN CSV").unwrap();
        copy.write_all(data.as_bytes()).unwrap();
        let error = copy.finish().unwrap_err();
        let error = error.as_db_error().unwrap();
        assert_eq!((error.code(), error.message()), (&code, message));
        inside.rollback().unwrap();
        let count: i64 = transaction.query_one("SELECT count(*) FROM t", &[]).unwrap().get(0);
        assert_eq!(count, 1);
    };
    let wrong = SqlState::DATATYPE_MISMATCH;
    refused("2,2\n3,x\n", wrong.clone(), "line 2: n: 'x' is not of type INTEGER");
    refused("2,2\n3\n", wrong.clone(), "line 2: 2 values are needed, and 1 came");
    refused("2,2\n3,\"3\n", wrong, "line 2: a quotation mark is missing");
    let twice = "line 2: t.id must be unique, and 1 exists";
    refused("2,2\n1,3\n", SqlState::UNIQUE_VIOLATION, twice);
    // One that the client gives up.
    let mut inside = transaction.transaction().unwrap();
    let mut copy = inside.copy_in("COPY t FROM STDIN CSV").unwrap();
    copy.write_all(b"2,2\n").unwrap();
    drop(copy);
    inside.rollback().unwrap();
    transaction.commit().unwrap();
    let count: i64 = client.query_one("SELECT count(*) FROM t", &[]).unwrap().get(0);
    assert_eq!(count, 1);

    for (sql, message) in [
        ("COPY nothing FROM STDIN", "there is no table nothing"),
        ("COPY t FROM '/etc/passwd'", "COPY works only with STDIN"),
        ("COPY t (n, m) FROM STDIN", "table t has no column m"),
        ("COPY (SELECT 1) FROM STDIN", "COPY can only fill a table"),
        ("COPY t TO STDOUT (FORMAT csv, FORCE_QUOTE *)", "COPY has no option 'force_quote' here"),
    ] {
        let error = client.batch_execute(sql).unwrap_err();
        assert_eq!(error.as_db_error().unwrap().message(), message, "{sql}");
    }
}
