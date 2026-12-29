//! Quarry for the browser. Each call gives one JSON document, whose shape is in
//! `web/src/engine/types.ts`.

mod inspect;
mod json;
mod lab;
mod show;

use quarry::db::Watch;
use quarry::error::Span;
use quarry::plan::physical::PlannerOptions;
use quarry::sql::ast::{Ident, Statement};
use quarry::sql::parse;
use quarry::storage::file::MemoryFile;
use quarry::storage::pager::PagerOptions;
use quarry::{Connection, Database, Error, Outcome, Value};
use wasm_bindgen::prelude::*;

use json::{Json, object};
pub use lab::CrashLab;

/// Rows of a result that are handed over. Nobody scrolls further.
const MOST_ROWS: usize = 1_000;
/// Rows that a query may look at. More would freeze the page for too long.
const MOST_STEPS: u64 = 50_000_000;
/// Bytes that a query may hold. A tab that runs out of memory cannot recover.
const MOST_MEMORY: u64 = 512 << 20;

#[cfg(target_arch = "wasm32")]
mod time {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = performance)]
        pub fn now() -> f64;

        #[wasm_bindgen(js_namespace = Date, js_name = now)]
        fn milliseconds() -> f64;
    }

    /// What SQL calls `now()`, in microseconds.
    pub fn calendar() -> i64 {
        milliseconds() as i64 * 1000
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod time {
    use std::sync::LazyLock;
    use std::time::Instant;

    pub fn now() -> f64 {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        START.elapsed().as_secs_f64() * 1000.0
    }

    /// A day in 2024, so that tests see the same every time.
    pub fn calendar() -> i64 {
        1_709_231_400_000_000
    }
}

fn fail(error: &Error) -> JsError {
    JsError::new(&error.to_string())
}

/// JavaScript counts characters in UTF-16.
fn utf16(sql: &str, at: usize) -> usize {
    sql.char_indices().take_while(|(i, _)| *i < at).map(|(_, c)| c.len_utf16()).sum()
}

fn span(sql: &str, span: Span) -> Json {
    Json::list([utf16(sql, span.start), utf16(sql, span.end)])
}

fn error(error: &Error, sql: &str) -> Json {
    object! {
        kind: error.kind().label(),
        message: error.message(),
        hint: error.hint_text(),
        span: error.span().map(|s| span(sql, s)),
    }
}

/// A database with two connections, so that transactions can meet.
#[wasm_bindgen]
pub struct Engine {
    files: [MemoryFile; 2],
    database: Database,
    connections: [Connection; 2],
}

impl Engine {
    fn on(file: Vec<u8>, log: Vec<u8>) -> quarry::Result<Self> {
        let files = [MemoryFile::new(file), MemoryFile::new(log)];
        let storage = files.clone().map(Box::new);
        let [file, wal] = storage;
        let options = PagerOptions { cache_pages: 2048, ..PagerOptions::default() };
        let database = Database::open_on(file, wal, options)?;
        let mut connections = [database.connect(), database.connect()];
        connections.iter_mut().for_each(|connection| connection.now = time::calendar);
        Ok(Self { files, database, connections })
    }

    fn sample(name: &str) -> quarry::Result<Self> {
        let engine = Self::on(Vec::new(), Vec::new())?;
        let statements = match name {
            "night-trains" => samples::night_trains(1.0),
            _ => Vec::new(),
        };
        let mut connection = engine.database.connect();
        connection.execute("BEGIN")?;
        for sql in statements {
            connection.execute(&sql)?;
        }
        connection.execute("COMMIT; CHECKPOINT")?;
        Ok(engine)
    }

    /// Runs statements up to the first error.
    fn run_all(&mut self, session: usize, sql: &str, trace: usize, off: u32) -> Json {
        let connection = &mut self.connections[session & 1];
        connection.planner = planner(off);
        connection.max_steps = MOST_STEPS;
        connection.max_memory = MOST_MEMORY;
        let start = time::now();
        let statements = match parse(sql) {
            Ok(statements) => statements,
            Err(e) => {
                return object! { parsing: time::now() - start, results: Json::list([object! { error: error(&e, sql) }]) };
            }
        };
        let parsing = time::now() - start;
        let mut results = Vec::new();
        for (statement, place) in statements {
            let before = time::now();
            let watch = Watch { clock: Some(&time::now), trace };
            let result = connection.run(&statement, &[], watch);
            let time = time::now() - before;
            let text = &sql[place.start..place.end];
            let mut fields = vec![
                ("sql", Json::from(text)),
                ("span", span(sql, place)),
                ("time", Json::from(time)),
            ];
            let failed = result.is_err();
            match result {
                Ok((outcome, report)) => {
                    match outcome {
                        Outcome::Rows { fields: columns, rows } => {
                            let columns = columns.iter().map(|c| {
                                object! { name: &*c.name, type: c.ty.map(|t| t.to_string()) }
                            });
                            fields.push(("columns", Json::list(columns)));
                            fields.push(("count", rows.len().into()));
                            let rows = rows.iter().take(MOST_ROWS);
                            fields.push(("rows", Json::list(rows.map(Json::list))));
                        }
                        Outcome::Changed(count) => fields.push(("changed", count.into())),
                        Outcome::Done(message) => fields.push(("message", message.into())),
                    }
                    fields.push(("report", report.as_ref().map(show::report).into()));
                }
                Err(e) => fields.push(("error", error(&e, sql))),
            }
            results.push(Json::Object(fields));
            if failed {
                break;
            }
        }
        object! { parsing: parsing, results: results }
    }

    fn import(&mut self, file: &str, text: &str) -> quarry::Result<Json> {
        let connection = &mut self.connections[0];
        let table = quarry_csv::table_name(connection, file)?;
        let import = quarry_csv::load(connection, &table, text)?;
        let name = Ident::new(import.table).to_string();
        Ok(object! { table: name, columns: import.columns, rows: import.rows })
    }

    /// The indexes that would help the last statement of a text.
    fn improve(&mut self, sql: &str, off: u32) -> quarry::Result<Json> {
        let connection = &mut self.connections[0];
        connection.planner = PlannerOptions { record: false, ..planner(off) };
        let Some((statement, _)) = parse(sql)?.pop() else {
            return Ok(Json::list([] as [Json; 0]));
        };
        let statement = Statement::Suggest(Box::new(statement));
        let rows = connection.run(&statement, &[], Watch::default())?.0.rows();
        Ok(Json::list(rows.iter().map(|row| match &row[..] {
            [Value::Text(sql), Value::Real(before), Value::Real(after), Value::Integer(kb)] => {
                object! { sql: &**sql, before: *before, after: *after, kb: *kb as f64 }
            }
            _ => unreachable!("that is what it gives"),
        })))
    }

    fn describe(&self) -> quarry::Result<Json> {
        let (txn, catalog) = self.database.snapshot()?;
        inspect::schema(&txn, &catalog)
    }

    fn sessions(&self) -> Json {
        Json::list(self.connections.iter().map(|c| {
            object! {
                open: c.in_transaction(),
                writing: c.is_writing(),
                snapshot: c.snapshot_of(),
            }
        }))
    }
}

/// Everything, except for the abilities whose bit is set.
fn planner(off: u32) -> PlannerOptions {
    let on = |bit: u32| off >> bit & 1 == 0;
    let mut options = PlannerOptions { record: true, ..PlannerOptions::default() };
    options.rules.simplify = on(0);
    options.rules.decorrelate = on(1);
    options.rules.push_down = on(2);
    options.rules.prune = on(3);
    options.reorder_joins = on(4);
    options.index_scans = on(5);
    options.hash_joins = on(6);
    options.merge_joins = on(7);
    options.index_joins = on(8);
    options
}

#[wasm_bindgen]
impl Engine {
    /// A new database: `night-trains`, or anything else for an empty one.
    #[wasm_bindgen(constructor)]
    pub fn new(sample: &str) -> Result<Self, JsError> {
        Self::sample(sample).map_err(|e| fail(&e))
    }

    /// Opens the bytes of a database file.
    pub fn open(bytes: Vec<u8>) -> Result<Self, JsError> {
        Self::on(bytes, Vec::new()).map_err(|e| fail(&e))
    }

    /// The database as a file, which the command line can open too.
    pub fn export(&self) -> Result<Vec<u8>, JsError> {
        match self.database.pager().checkpoint() {
            Ok(Some(_)) => Ok(self.files[0].bytes()),
            Ok(None) => Err(JsError::new("Finish the open transactions first.")),
            Err(e) => Err(fail(&e)),
        }
    }

    /// Goes on from copies of both files.
    pub fn recover(file: Vec<u8>, log: Vec<u8>) -> Result<Self, JsError> {
        Self::on(file, log).map_err(|e| fail(&e))
    }

    /// All that a disk would have now. A copy of both files is enough to go on
    /// from the last commit, even while a transaction is open.
    pub fn file(&self) -> Vec<u8> {
        self.files[0].bytes()
    }

    pub fn log(&self) -> Vec<u8> {
        self.files[1].bytes()
    }

    /// Runs statements in one of the two sessions. `trace` limits the events
    /// that are recorded, and the bits of `off` switch off planner abilities.
    pub fn run(&mut self, session: usize, sql: &str, trace: usize, off: u32) -> String {
        self.run_all(session, sql, trace, off).to_string()
    }

    /// Indexes that do not exist, but would make a query cheaper.
    pub fn suggest(&mut self, sql: &str, off: u32) -> Result<String, JsError> {
        self.improve(sql, off).map(|json| json.to_string()).map_err(|e| fail(&e))
    }

    /// Turns the text of a CSV file into a table.
    pub fn load(&mut self, file: &str, text: &str) -> String {
        self.import(file, text).unwrap_or_else(|e| object! { error: error(&e, "") }).to_string()
    }

    /// All rows of a query as a CSV file. It has run before, so it is known to
    /// be only a question.
    pub fn csv(&mut self, sql: &str) -> Result<String, JsError> {
        let connection = &mut self.connections[0];
        match connection.execute(sql).map_err(|e| fail(&e))?.pop() {
            Some(Outcome::Rows { fields, rows }) => Ok(quarry_csv::write(&fields, &rows)),
            _ => Err(JsError::new("That gives no rows.")),
        }
    }

    /// Tables, columns, indexes and views.
    pub fn schema(&self) -> Result<String, JsError> {
        self.describe().map(|json| json.to_string()).map_err(|e| fail(&e))
    }

    /// The pages of the tree with this root.
    pub fn tree(&self, root: u32) -> Result<String, JsError> {
        let (txn, catalog) = self.database.snapshot().map_err(|e| fail(&e))?;
        inspect::tree(&txn, &catalog, root).map(|j| j.to_string()).map_err(|e| fail(&e))
    }

    /// One page, down to its bytes. `root` says how to read the keys.
    pub fn page(&self, root: u32, id: u32) -> Result<String, JsError> {
        let (txn, catalog) = self.database.snapshot().map_err(|e| fail(&e))?;
        inspect::page(&txn, &catalog, root, id).map(|j| j.to_string()).map_err(|e| fail(&e))
    }

    /// What the file holds: a kind for every page, and the log.
    pub fn storage(&self) -> Result<String, JsError> {
        inspect::storage(&self.database).map(|j| j.to_string()).map_err(|e| fail(&e))
    }

    /// The transactions of both sessions.
    pub fn transactions(&self) -> String {
        self.sessions().to_string()
    }

    /// Checks every page. Gives the number of rows.
    pub fn check(&self) -> Result<f64, JsError> {
        self.database.check().map(|rows| rows as f64).map_err(|e| fail(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_comes_with_its_whole_story() {
        let mut engine = Engine::sample("night-trains").unwrap();
        let sql = "SELECT s.city, count(*) FROM stations s JOIN legs l ON l.origin = s.id GROUP BY s.city LIMIT 3";
        let json = engine.run_all(0, sql, 100, 0).to_string();
        for part in ["\"columns\"", "\"steps\"", "\"alternatives\"", "\"events\"", "Hash Join"] {
            assert!(json.contains(part), "{part} is missing in {json}");
        }
        let json = engine.run_all(0, "SELECT 'ä', x", 0, 0).to_string();
        assert!(json.contains("\"span\":[12,13]"), "{json}");
    }

    #[test]
    fn an_index_is_suggested_until_it_exists() {
        let mut engine = Engine::sample("night-trains").unwrap();
        let sql = "SELECT day FROM trips WHERE delay > 200";
        let json = engine.improve(sql, 0).unwrap().to_string();
        let index = "CREATE INDEX trips_delay ON trips (delay)";
        assert!(json.contains(index), "{json}");
        engine.run_all(0, index, 0, 0);
        assert_eq!(engine.improve(sql, 0).unwrap().to_string(), "[]");
    }

    #[test]
    fn a_file_becomes_a_table() {
        let mut engine = Engine::sample("empty").unwrap();
        let json = engine.load("My pets.csv", "id,name\n1,Ink\n2,Moss");
        assert_eq!(json, r#"{"table":"my_pets","columns":2,"rows":2}"#);
        assert!(engine.load("x.csv", "").contains("the file is empty"));
    }

    #[test]
    fn storage_can_be_inspected() {
        let engine = Engine::sample("night-trains").unwrap();
        assert!(engine.describe().unwrap().to_string().contains("\"tickets\""));
        let (txn, catalog) = engine.database.snapshot().unwrap();
        for table in catalog.tables.values() {
            for root in [table.root].into_iter().chain(table.indexes.iter().map(|i| i.root)) {
                let tree = inspect::tree(&txn, &catalog, root).unwrap().to_string();
                assert!(tree.contains("\"first\""));
                inspect::page(&txn, &catalog, root, root).unwrap();
            }
        }
        inspect::storage(&engine.database).unwrap();
    }
}
