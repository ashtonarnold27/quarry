use quarry::{Connection, Database, Error, Outcome, Value};
use quarry_csv::{Import, load, name_of, table_name, write};

fn connect() -> Connection {
    Database::in_memory().connect()
}

fn created(text: &str) -> String {
    let mut connection = connect();
    load(&mut connection, "t", text).unwrap();
    let rows = connection.query("SELECT sql FROM quarry_tables WHERE name = 't'").unwrap();
    rows[0][0].to_string()
}

#[test]
fn types_and_names_are_found() {
    let text = "id,Full Name,bornOn,Height,Vegan,Postcode,Order,Notes\n\
                2,Ada,1815-12-10,1.65,true,01067,1,\n\
                1,\"Hopper, Grace\",1906-12-09,2,FALSE,10115,,\"\"\n";
    let mut connection = connect();
    let import = load(&mut connection, "people", text).unwrap();
    assert_eq!(import, Import { table: "people".into(), columns: 8, rows: 2 });
    let sql = &connection.query("SELECT sql FROM quarry_tables").unwrap()[0][0];
    assert_eq!(
        sql.to_string(),
        "CREATE TABLE people (id INTEGER PRIMARY KEY, full_name TEXT, born_on DATE, height REAL, \
         vegan BOOLEAN, postcode TEXT, \"order\" INTEGER, notes TEXT)"
    );
    let rows = connection
        .query("SELECT full_name, height, \"order\", notes, notes IS NULL FROM people ORDER BY id")
        .unwrap();
    let show = |row: &[Value]| row.iter().map(Value::to_sql).collect::<Vec<_>>().join(" ");
    assert_eq!(show(&rows[0]), "'Hopper, Grace' 2.0e0 NULL '' FALSE");
    assert_eq!(show(&rows[1]), "'Ada' 1.65e0 1 NULL TRUE");
}

#[test]
fn a_file_may_have_no_header() {
    assert_eq!(created("Oslo,12\nBergen,8"), "CREATE TABLE t (column_1 TEXT, column_2 INTEGER)");
    assert_eq!(created("city,visits\nOslo,12"), "CREATE TABLE t (city TEXT, visits INTEGER)");
    assert_eq!(created("a,a,\n1,y,z"), "CREATE TABLE t (a INTEGER, a_2 TEXT, column_3 TEXT)");
}

#[test]
fn numbers_that_would_change_stay_text() {
    // Twenty digits do not fit, and neither does the last digit of the second.
    assert_eq!(created("n\n12345678901234567890"), "CREATE TABLE t (n TEXT)");
    assert_eq!(created("n\n9007199254740993\n0.5"), "CREATE TABLE t (n TEXT)");
    assert_eq!(created("n\nnan\ninf"), "CREATE TABLE t (n TEXT)");
}

#[test]
fn only_a_unique_id_becomes_the_key() {
    assert_eq!(created("id,x\n1,2\n1,3"), "CREATE TABLE t (id INTEGER, x INTEGER)");
    assert_eq!(created("id,x\n1,2\n,3"), "CREATE TABLE t (id INTEGER, x INTEGER)");
}

#[test]
fn a_file_that_cannot_be_read_leaves_nothing_behind() {
    let mut connection = connect();
    let mut fail = |text: &str| -> Error { load(&mut connection, "t", text).unwrap_err() };
    assert_eq!(fail("").message(), "the file is empty");
    let error = fail("a,b\n1,2\n1,2,3");
    assert_eq!(error.message(), "line 3 has 3 cells, but the first line has 2");
    assert!(connection.query("SELECT * FROM quarry_tables").unwrap().is_empty());

    load(&mut connection, "t", "a\n1").unwrap();
    assert!(load(&mut connection, "t", "a\n1").is_err());
    assert!(!connection.in_transaction());
}

#[test]
fn a_table_is_named_after_its_file() {
    let mut connection = connect();
    let mut name = |file: &str| table_name(&mut connection, file).unwrap();
    assert_eq!(name(r"C:\data\Sales 2024 (final).csv"), "sales_2024_final");
    assert_eq!(name("/tmp/2024.tsv"), "_2024");
    assert_eq!(name("??.csv"), "data");
    connection.execute("CREATE TABLE pets (x INTEGER)").unwrap();
    assert_eq!(table_name(&mut connection, "pets.csv").unwrap(), "pets_2");
    assert_eq!(name_of("PassengerID"), "passenger_id");
}

#[test]
fn many_rows_come_through() {
    let mut text = String::from("id;word\n");
    for i in 0..20_000 {
        text += &format!("{i};\"word {i}\"\n");
    }
    let mut connection = connect();
    load(&mut connection, "t", &text).unwrap();
    let rows = connection.query("SELECT count(*), sum(id), max(word) FROM t").unwrap();
    assert_eq!(rows[0], [20_000.into(), 199_990_000.into(), "word 9999".into()]);
    connection.database().check().unwrap();
}

#[test]
fn what_is_written_reads_back_the_same() {
    let mut connection = connect();
    connection
        .execute(
            "CREATE TABLE a (id INTEGER PRIMARY KEY, note TEXT, share REAL, day DATE, ok BOOLEAN);
             INSERT INTO a VALUES
               (1, 'plain', 0.5, '2024-02-29', TRUE), (2, 'a, \"b\"', 1.0, NULL, FALSE),
               (3, 'two\nlines', NULL, '1999-12-31', NULL),
               (4, '', -1e300, NULL, NULL), (5, NULL, NULL, NULL, NULL), (6, ' x ', 0.1, NULL, TRUE)",
        )
        .unwrap();
    let mut result = |sql: &str| match connection.execute(sql).unwrap().remove(0) {
        Outcome::Rows { fields, rows } => (fields, rows),
        other => panic!("{other:?}"),
    };
    let (fields, rows) = result("SELECT * FROM a");
    let text = write(&fields, &rows);
    assert!(text.starts_with("id,note,share,day,ok\r\n1,plain,0.5,2024-02-29,true\r\n"));
    load(&mut connection, "b", &text).unwrap();
    assert_eq!(connection.query("SELECT * FROM b").unwrap(), rows);
}
