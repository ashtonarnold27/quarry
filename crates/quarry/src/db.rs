//! Databases, connections and transactions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::again::{serves_all, shape};
use crate::catalog::{self, Catalog, Table};
use crate::change::{Changes, Updated, check_table};
use crate::error::{Error, ErrorKind, Result, Span, err, fail};
use crate::exec::RunOptions;
use crate::exec::build::{Execution, Measured};
use crate::exec::eval::Env;
use crate::explain::Report;
use crate::plan::bind::{Action, Binder, BoundQuery, Goal, RowNames, or_default, writable};
use crate::plan::physical::{PlannerOptions, QueryPlan, plan};
use crate::plan::rules::optimize;
use crate::plan::stats::TableStats;
use crate::plan::suggest::{Suggestion, suggest};
use crate::plan::{ColId, Logical, Scalar};
use crate::schema;
use crate::sql::ast::*;
use crate::sql::{parse, parse_one};
use crate::storage::btree::BTree;
use crate::storage::file::{DiskFile, MemoryFile, Storage};
use crate::storage::page::PAGE_SIZE;
use crate::storage::pager::{Pager, PagerOptions};
use crate::storage::txn::Txn;
use crate::storage::wal::Recovery;
use crate::trigger::{Change, MOST_NESTED};
use crate::util::{FastMap, FastSet, Rng};
use crate::vacuum::vacuum;
use crate::value::{Row, Type, Value};

type Newest = Option<(u32, Arc<Catalog>)>;

/// An open database. Clones share it, and each thread can have its own
/// [`Connection`].
#[derive(Clone)]
pub struct Database {
    pager: Arc<Pager>,
    /// The newest committed catalog and its version, so that each transaction
    /// does not have to read it again.
    catalog: Arc<Mutex<Newest>>,
    recovery: Recovery,
}

impl Database {
    pub fn in_memory() -> Self {
        let files = (MemoryFile::default(), MemoryFile::default());
        // There is no disk to fall back on, so the cache may hold everything.
        let options = PagerOptions { cache_pages: 1 << 20, ..PagerOptions::default() };
        Self::open_on(Box::new(files.0), Box::new(files.1), options)
            .expect("nothing can go wrong in memory")
    }

    /// Opens a file, or creates it. The log lies next to it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let database = DiskFile::open(path)?;
        let wal = DiskFile::open(Path::new(&wal))?;
        Self::open_on(Box::new(database), Box::new(wal), PagerOptions::default())
    }

    pub fn open_on(
        database: Box<dyn Storage>,
        wal: Box<dyn Storage>,
        options: PagerOptions,
    ) -> Result<Self> {
        let (pager, recovery) = Pager::open(database, wal, options)?;
        let database =
            Self { pager: Arc::new(pager), catalog: Arc::new(Mutex::new(None)), recovery };
        // Reads the header, so that a wrong file is refused at once.
        let session = Session::begin(&database, Duration::ZERO)?;
        let (count, most) = (session.txn.meta.page_count, database.pager.most_pages()?);
        if u64::from(count) > most.max(1) {
            fail!(Corrupt, "the file should have {count} pages, and has only {most}");
        }
        Ok(database)
    }

    pub fn connect(&self) -> Connection {
        Connection {
            database: self.clone(),
            session: None,
            planner: PlannerOptions::default(),
            max_steps: u64::MAX,
            max_memory: u64::MAX,
            patience: Duration::ZERO,
            interrupt: Arc::default(),
            now: system_time,
            seed: 0,
            recent: HashMap::new(),
        }
    }

    pub fn pager(&self) -> &Arc<Pager> {
        &self.pager
    }

    /// What was found in the log when the database was opened.
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }

    fn catalog(&self, txn: &Txn) -> Result<Arc<Catalog>> {
        let version = txn.meta.schema_version;
        let mut newest = self.catalog.lock().expect("no panic while locked");
        if let Some((known, catalog)) = &*newest
            && *known == version
        {
            return Ok(catalog.clone());
        }
        let catalog = Arc::new(Catalog::load(txn)?);
        *newest = Some((version, catalog.clone()));
        Ok(catalog)
    }

    /// The database as it is now, to look around in it.
    pub fn snapshot(&self) -> Result<(Txn, Arc<Catalog>)> {
        let session = Session::begin(self, Duration::ZERO)?;
        Ok((session.txn, session.catalog))
    }

    /// Checks every tree, every index and that each page has one owner. Gives
    /// the number of rows.
    pub fn check(&self) -> Result<u64> {
        let (txn, catalog) = self.snapshot()?;
        let mut owner = vec![false; txn.meta.page_count as usize];
        let mut own = |page: u32| -> Result<()> {
            match owner.get_mut(page as usize) {
                Some(owned) if !*owned => *owned = true,
                Some(_) => fail!(Corrupt, "page {page} is used twice"),
                None => fail!(Corrupt, "page {page} is past the end"),
            }
            Ok(())
        };
        own(0)?;
        let mut rows = 0;
        let mut trees = Vec::new();
        if txn.meta.catalog != 0 {
            trees.push(BTree { root: txn.meta.catalog });
        }
        for table in catalog.tables.values() {
            rows += check_table(&txn, table)?;
            trees.push(table.tree());
            trees.extend(table.indexes.iter().map(|i| i.tree()));
        }
        for tree in trees {
            for (page, _) in tree.pages(&txn)? {
                own(page)?;
            }
        }
        let mut free = txn.meta.free_list;
        while free != 0 {
            own(free)?;
            free = txn.read(free)?.link();
        }
        if txn.meta.page_count > 1
            && let Some(lost) = owner.iter().position(|owned| !owned)
        {
            fail!(Corrupt, "page {lost} belongs to nothing");
        }
        Ok(rows)
    }
}

/// A transaction with the catalog that it sees.
struct Session {
    database: Database,
    txn: Txn,
    catalog: Arc<Catalog>,
    /// Named savepoints, with the catalog at that time.
    savepoints: Vec<(String, Arc<Catalog>)>,
    /// When it began, for `now()`.
    now: i64,
    /// Whether a statement has run, whose result depends on the snapshot.
    used: bool,
}

impl Session {
    fn begin(database: &Database, patience: Duration) -> Result<Self> {
        let mut txn = Txn::begin(&database.pager)?;
        txn.patience = patience;
        let catalog = database.catalog(&txn)?;
        let database = database.clone();
        Ok(Self { database, txn, catalog, savepoints: Vec::new(), now: 0, used: false })
    }

    fn begin_write(&mut self) -> Result<()> {
        if self.used {
            return self.txn.begin_write();
        }
        let version = self.txn.meta.schema_version;
        self.txn.begin_write_afresh()?;
        if self.txn.meta.schema_version != version {
            self.catalog = self.database.catalog(&self.txn)?;
        }
        Ok(())
    }

    fn commit(self) -> Result<()> {
        let (version, catalog) = (self.txn.meta.schema_version, self.catalog);
        let wrote = self.txn.is_writing();
        self.txn.commit()?;
        if wrote {
            *self.database.catalog.lock().expect("no panic while locked") =
                Some((version, catalog));
        }
        Ok(())
    }

    /// Runs a change that either happens completely or not at all.
    fn atomically<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.begin_write()?;
        self.txn.savepoint()?;
        let catalog = self.catalog.clone();
        let result = f(self);
        if result.is_ok() {
            self.txn.release();
        } else {
            self.txn.rollback_to_savepoint();
            self.catalog = catalog;
        }
        result
    }
}

/// A column of a result.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    /// None if every value is `NULL`.
    pub ty: Option<Type>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Rows {
        fields: Vec<Field>,
        rows: Vec<Row>,
    },
    /// Rows added, changed or removed.
    Changed(u64),
    /// What a statement without a result did.
    Done(String),
}

impl Outcome {
    pub fn rows(self) -> Vec<Row> {
        match self {
            Self::Rows { rows, .. } => rows,
            _ => Vec::new(),
        }
    }
}

/// How to run one statement.
#[derive(Clone, Copy, Default)]
pub struct Watch<'a> {
    pub clock: Option<&'a dyn Fn() -> f64>,
    /// How many events to record for a replay.
    pub trace: usize,
}

/// Runs statements, one transaction at a time.
pub struct Connection {
    database: Database,
    /// The open transaction, if `BEGIN` started one.
    session: Option<Session>,
    pub planner: PlannerOptions,
    /// Rows that a query may look at before it is stopped.
    pub max_steps: u64,
    /// Bytes that a query may hold in memory, more or less.
    pub max_memory: u64,
    /// How long a change waits for another connection that is writing, before it
    /// gives up. At first, not at all.
    pub patience: Duration,
    /// Whoever sets this stops the running statement, from any thread.
    pub interrupt: Arc<AtomicBool>,
    /// Gives the microseconds since 1970-01-01, for `now()`. A browser has to
    /// bring its own.
    pub now: fn() -> i64,
    seed: u64,
    /// The statements that came last, by their text without some values.
    recent: HashMap<String, Recent>,
}

fn system_time() -> i64 {
    if cfg!(target_family = "wasm") {
        return 0;
    }
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    since.as_micros().try_into().unwrap_or(i64::MAX)
}

/// For expressions outside of queries.
struct RowEnv(RefCell<Rng>, i64);

impl Env for RowEnv {
    fn outer(&self, _: usize) -> Value {
        unreachable!("there is no outer query")
    }

    fn subplan(&self, _: usize, _: &[Value]) -> Result<Value> {
        unreachable!("subqueries were refused")
    }

    fn now(&self) -> i64 {
        self.1
    }

    fn random(&self) -> f64 {
        (self.0.borrow_mut().next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

impl Connection {
    pub fn database(&self) -> &Database {
        &self.database
    }

    pub fn in_transaction(&self) -> bool {
        self.session.is_some()
    }

    /// Whether this connection holds the permit to write.
    pub fn is_writing(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.txn.is_writing())
    }

    /// The tables as the next statement will see them.
    pub(crate) fn catalog(&self) -> Result<Arc<Catalog>> {
        match &self.session {
            Some(session) => Ok(session.catalog.clone()),
            None => Ok(self.database.snapshot()?.1),
        }
    }

    /// The commit that an open transaction sees, once it has started to read.
    pub fn snapshot_of(&self) -> Option<u64> {
        self.session.as_ref().map(|s| s.txn.snapshot())
    }

    /// Runs one or more statements. Stops at the first error.
    pub fn execute(&mut self, sql: &str) -> Result<Vec<Outcome>> {
        self.execute_with(sql, &[])
    }

    /// Runs statements with values for `$1`, `$2` and so on.
    pub fn execute_with(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Outcome>> {
        if params.is_empty()
            && let Some(outcome) = self.run_again(sql)?
        {
            return Ok(vec![outcome]);
        }
        let mut outcomes = Vec::new();
        for (statement, _) in parse(sql)? {
            outcomes.push(self.run(&statement, params, Watch::default())?.0);
        }
        Ok(outcomes)
    }

    /// Runs statements and gives the rows of the last one.
    pub fn query(&mut self, sql: &str) -> Result<Vec<Row>> {
        Ok(self.execute(sql)?.pop().map_or_else(Vec::new, Outcome::rows))
    }

    /// Runs one statement. If it has a plan, tells how it went.
    pub fn run(
        &mut self,
        statement: &Statement,
        params: &[Value],
        watch: Watch,
    ) -> Result<(Outcome, Option<Report>)> {
        if let Some(message) = self.control(statement)? {
            return Ok((Outcome::Done(message), None));
        }
        let result =
            self.in_session(params, watch, |runner, session| runner.run(session, statement))?;
        if *statement == Statement::Vacuum && self.session.is_none() {
            // Only now can the file become shorter. If a reader is in the way,
            // a later checkpoint does it.
            self.database.pager.checkpoint()?;
        }
        Ok(result)
    }

    /// Reads a statement to run it many times, with other values for `$1`,
    /// `$2` and so on.
    pub fn prepare(&self, sql: &str) -> Result<Prepared> {
        let mut statements = parse(sql)?;
        match (statements.pop(), statements.is_empty()) {
            (Some((statement, _)), true) => Ok(Prepared { statement, known: None, filling: None }),
            _ => fail!(Syntax, "only a single statement can be prepared"),
        }
    }

    /// Runs a prepared statement. The plan of a query is made at its first run
    /// and kept until the schema, the statistics or the types of the values
    /// change. It cannot take advantage of the values themselves.
    pub fn run_prepared(&mut self, prepared: &mut Prepared, params: &[Value]) -> Result<Outcome> {
        let Prepared { statement, known, filling } = prepared;
        let statement = &*statement;
        if let Statement::Insert(insert) = statement {
            let done = self.in_session(params, Watch::default(), |runner, session| {
                session.atomically(|s| match Filling::of(filling, s, insert) {
                    Some(filling) => runner.fill(s, filling, std::iter::once(params), &mut 0),
                    None => Ok(runner.insert(s, insert)?.0),
                })
            });
            return done;
        }
        if !matches!(statement, Statement::Query(_) | Statement::Update(_) | Statement::Delete(_)) {
            return Ok(self.run(statement, params, Watch::default())?.0);
        }
        self.in_session(params, Watch::default(), |runner, session| {
            runner.run_known(session, statement, known)
        })
    }

    /// Runs a prepared `INSERT` once for each row of parameters, as a single
    /// statement: it adds all rows or none. After an error, `done` tells how
    /// many rows came before the one that is to blame.
    pub fn insert_all(
        &mut self,
        prepared: &mut Prepared,
        rows: &[Row],
        done: &mut usize,
    ) -> Result<u64> {
        let Prepared { statement: Statement::Insert(insert), filling, .. } = prepared else {
            fail!(Unsupported, "this is not an INSERT");
        };
        *done = 0;
        let outcome = self.in_session(&[], Watch::default(), |runner, session| {
            session.atomically(|s| {
                if let Some(filling) = Filling::of(filling, s, insert) {
                    return runner.fill(s, filling, rows.iter().map(Vec::as_slice), done);
                }
                let mut count = 0;
                for row in rows {
                    let runner = Runner { params: row, ..*runner };
                    match runner.insert(s, insert)?.0 {
                        Outcome::Changed(n) => count += n,
                        Outcome::Rows { rows, .. } => count += rows.len() as u64,
                        Outcome::Done(_) => {}
                    }
                    *done += 1;
                }
                Ok(Outcome::Changed(count))
            })
        })?;
        Ok(if let Outcome::Changed(count) = outcome { count } else { 0 })
    }

    /// Runs a statement with the plan of an earlier one that was the same but
    /// for the values in its conditions, if there is one and it will do.
    ///
    /// It gives nothing if the statement has to be read and planned, as it does
    /// for one that is not a query, an `UPDATE` or a `DELETE`.
    pub fn run_again(&mut self, sql: &str) -> Result<Option<Outcome>> {
        let Some((mut key, values)) = shape(sql) else { return Ok(None) };
        let length = key.len();
        key.push('\0');
        key.extend(values.iter().map(|v| if matches!(v, Value::Text(_)) { 't' } else { 'i' }));
        let Some(mut entry) = self.recent.remove(&key) else {
            // Most statements never come back, so this is all that is done for
            // one that is new.
            if self.recent.len() >= MOST_RECENT {
                self.recent.clear();
            }
            self.recent.insert(key, Recent::default());
            return Ok(None);
        };
        let used = self.session.as_ref().map(|session| session.used);
        let result = self.in_session(&values, Watch::default(), |runner, session| {
            if !entry.known.as_ref().is_some_and(|known| known.fits(session, runner)) {
                entry = Recent::judge(&key[..length], sql, session, runner);
            }
            match &entry.statement {
                Some(statement) => runner.run_known(session, statement, &mut entry.known).map(Some),
                None => Ok(None),
            }
        });
        self.recent.insert(key, entry);
        if let (Ok(None), Some(session), Some(used)) = (&result, &mut self.session, used) {
            // Nothing has run yet after all.
            session.used = used;
        }
        result
    }

    /// Runs something in the open transaction, or in one of its own.
    fn in_session<T>(
        &mut self,
        params: &[Value],
        watch: Watch,
        run: impl FnOnce(&Runner, &mut Session) -> Result<T>,
    ) -> Result<T> {
        self.seed = self.seed.wrapping_add(1);
        let runner = Runner {
            params,
            watch,
            planner: self.planner,
            max_steps: self.max_steps,
            max_memory: self.max_memory,
            interrupt: &self.interrupt,
            seed: self.seed,
            now: self.session.as_ref().map_or_else(|| (self.now)(), |session| session.now),
            row: None,
            depth: 0,
        };
        if let Some(session) = &mut self.session {
            let result = run(&runner, session);
            // One that had to give up its place in the line has seen nothing.
            session.used |= !result.as_ref().is_err_and(|e| e.kind() == ErrorKind::Busy);
            // Who writes finds out at the end.
            if !session.txn.is_writing() {
                session.txn.settle()?;
            }
            return result;
        }
        // Outside of BEGIN and COMMIT every statement is its own transaction.
        let mut session = Session::begin(&self.database, self.patience)?;
        session.now = runner.now;
        let result = run(&runner, &mut session)?;
        if session.txn.is_writing() {
            session.commit()?;
        } else {
            session.txn.settle()?;
        }
        Ok(result)
    }

    /// Statements about transactions.
    fn control(&mut self, statement: &Statement) -> Result<Option<String>> {
        let none =
            || err!(Transaction, "there is no open transaction").hint("start one with BEGIN");
        Ok(Some(match statement {
            Statement::Begin { immediate } => {
                if self.session.is_some() {
                    fail!(Transaction, "a transaction is open already");
                }
                let mut session = Session::begin(&self.database, self.patience)?;
                session.now = (self.now)();
                if *immediate {
                    session.begin_write()?;
                }
                self.session = Some(session);
                "Began a transaction".into()
            }
            Statement::Commit => {
                let session = self.session.take().ok_or_else(none)?;
                session.commit()?;
                "Committed".into()
            }
            Statement::Rollback { to: None } => {
                self.session.take().ok_or_else(none)?;
                "Rolled back".into()
            }
            Statement::Savepoint(name) => {
                let session = self.session.as_mut().ok_or_else(none)?;
                session.begin_write()?;
                session.txn.savepoint()?;
                session.savepoints.push((name.name.clone(), session.catalog.clone()));
                format!("Set savepoint {name}")
            }
            Statement::Rollback { to: Some(name) } | Statement::Release(name) => {
                let session = self.session.as_mut().ok_or_else(none)?;
                let at = session.savepoints.iter().rposition(|(n, _)| *n == name.name);
                let at = at.ok_or_else(|| {
                    err!(Transaction, "there is no savepoint {name}").at(name.span)
                })?;
                let newer = session.savepoints.split_off(at);
                if matches!(statement, Statement::Release(_)) {
                    newer.iter().for_each(|_| session.txn.release());
                    return Ok(Some(format!("Released savepoint {name}")));
                }
                newer.iter().for_each(|_| session.txn.rollback_to_savepoint());
                let (name, catalog) = newer.into_iter().next().expect("it was found");
                // The savepoint stays, to be used again.
                session.catalog = catalog.clone();
                session.txn.savepoint()?;
                let done = format!("Rolled back to {name}");
                session.savepoints.push((name, catalog));
                done
            }
            Statement::Checkpoint => {
                if self.session.is_some() {
                    fail!(Transaction, "CHECKPOINT cannot run inside a transaction");
                }
                match self.database.pager.checkpoint()? {
                    Some(pages) => format!("Moved {pages} pages into the database file"),
                    None => fail!(Busy, "another transaction still reads an older snapshot"),
                }
            }
            _ => return Ok(None),
        }))
    }
}

/// A statement that was read once. See [`Connection::prepare`].
pub struct Prepared {
    statement: Statement,
    known: Option<Known>,
    filling: Option<Filling>,
}

/// An `INSERT` with nothing but parameters and constants, ready to run.
struct Filling {
    /// The one that it was made for. See [`Known::catalog`].
    catalog: Arc<Catalog>,
    table: Arc<Table>,
    targets: Vec<usize>,
    /// None if the statement does more than that.
    rows: Option<Vec<Vec<Cell>>>,
}

enum Cell {
    Is(Value),
    Param(usize, Span),
}

impl Filling {
    /// The one that is known, if it still fits, or else a new one. None if the
    /// statement has to go the long way, which also explains what is wrong.
    fn of<'k>(known: &'k mut Option<Self>, session: &Session, insert: &Insert) -> Option<&'k Self> {
        if !known.as_ref().is_some_and(|known| Arc::ptr_eq(&known.catalog, &session.catalog)) {
            *known = Self::new(&session.catalog, insert);
        }
        known.as_ref().filter(|known| known.rows.is_some())
    }

    fn new(catalog: &Arc<Catalog>, insert: &Insert) -> Option<Self> {
        let table = catalog.table(&insert.table).ok()?.clone();
        let targets = insert_targets(&table, &insert.columns).ok()?;
        let query = &insert.source;
        let plain = insert.on_conflict.is_none()
            && insert.returning.is_empty()
            && query.with.is_empty()
            && query.order_by.is_empty()
            && query.limit.is_none()
            && query.offset.is_none();
        let rows = match &query.body {
            SetExpr::Values(rows) if plain => {
                let mut binder = Binder::new(catalog, &[]);
                rows.iter().map(|row| Self::cells(&mut binder, &table, &targets, row)).collect()
            }
            _ => None,
        };
        Some(Self { catalog: catalog.clone(), table, targets, rows })
    }

    fn cells(
        binder: &mut Binder,
        table: &Table,
        targets: &[usize],
        row: &[Expr],
    ) -> Option<Vec<Cell>> {
        if row.len() != targets.len() {
            return None;
        }
        let cell = |(expr, &column): (&Expr, &usize)| match &expr.kind {
            ExprKind::Param(index) => Some(Cell::Param(*index, expr.span)),
            ExprKind::Literal(value) => {
                let value = Scalar::Const(value.clone());
                match binder.assign(value, &table.columns[column], expr.span) {
                    Ok(Scalar::Const(value)) => Some(Cell::Is(value)),
                    _ => None,
                }
            }
            _ => None,
        };
        row.iter().zip(targets).map(cell).collect()
    }
}

impl Prepared {
    pub fn statement(&self) -> &Statement {
        &self.statement
    }
}

/// What an earlier run of a prepared query found out.
struct Known {
    // As long as this one is alive, no other catalog can have its address.
    catalog: Arc<Catalog>,
    planner: PlannerOptions,
    types: Vec<Option<Type>>,
    /// None if the query needs the values to be planned, as in `LIMIT $1`.
    plan: Option<Planned>,
}

/// How many statements a connection remembers.
const MOST_RECENT: usize = 100;

/// A statement that came before, with parameters for some of its values.
#[derive(Default)]
struct Recent {
    /// None if it is better planned each time.
    statement: Option<Statement>,
    known: Option<Known>,
}

impl Recent {
    /// Decides whether one plan will do for all values.
    fn judge(general: &str, sql: &str, session: &Session, runner: &Runner) -> Self {
        let (Ok(general), Ok(exact)) = (parse_one(general), parse_one(sql)) else {
            return Self::default();
        };
        let known = Known::new(&general, session, runner);
        let binder = runner.binder(&session.catalog);
        let exact = runner.plan_statement(&session.txn, &exact, binder);
        let will_do = known.plan.as_ref().zip(exact.ok()).is_some_and(|(general, exact)| {
            let costs = |planned: &Planned| planned.plan.root.cost;
            general.fields == exact.fields
                && costs(general) <= costs(&exact) * 1.2 + 1.0
                && serves_all(&general.plan)
        });
        Self { statement: will_do.then_some(general), known: Some(known) }
    }
}

/// A query that is ready to run.
struct Planned {
    plan: QueryPlan,
    outputs: Vec<ColId>,
    fields: Vec<Field>,
    /// The columns that get the last values of each row, in an `UPDATE`.
    targets: Vec<usize>,
}

impl Known {
    fn new(statement: &Statement, session: &Session, runner: &Runner) -> Self {
        let mut binder = Binder::new(&session.catalog, runner.params);
        binder.reusable = true;
        // If this fails, planning with the values succeeds or explains why not.
        let plan = runner.plan_statement(&session.txn, statement, binder).ok();
        let types = runner.params.iter().map(Value::type_of).collect();
        Self { catalog: session.catalog.clone(), planner: runner.planner, types, plan }
    }

    /// The plan that is known, if it still fits, or else a new one.
    fn plan<'k>(
        known: &'k mut Option<Self>,
        statement: &Statement,
        session: &Session,
        runner: &Runner,
    ) -> Option<&'k Planned> {
        if !known.as_ref().is_some_and(|k| k.fits(session, runner)) {
            *known = Some(Self::new(statement, session, runner));
        }
        known.as_ref().and_then(|k| k.plan.as_ref())
    }

    fn fits(&self, session: &Session, runner: &Runner) -> bool {
        Arc::ptr_eq(&self.catalog, &session.catalog)
            && self.planner == runner.planner
            && self.types.iter().copied().eq(runner.params.iter().map(Value::type_of))
    }
}

/// Everything about how to run one statement.
struct Runner<'a> {
    params: &'a [Value],
    watch: Watch<'a>,
    planner: PlannerOptions,
    max_steps: u64,
    max_memory: u64,
    interrupt: &'a AtomicBool,
    seed: u64,
    now: i64,
    /// The row that `OLD` and `NEW` are, inside of a trigger. Its values are
    /// the parameters.
    row: Option<RowNames<'a>>,
    /// How many triggers led here.
    depth: usize,
}

impl<'a> Runner<'a> {
    fn binder<'b>(&self, catalog: &'b Catalog) -> Binder<'b>
    where
        'a: 'b,
    {
        let mut binder = Binder::new(catalog, self.params);
        binder.row = self.row;
        binder
    }

    /// Runs a statement that may have been planned before.
    fn run_known(
        &self,
        session: &mut Session,
        statement: &Statement,
        known: &mut Option<Known>,
    ) -> Result<Outcome> {
        let done = match statement {
            Statement::Update(update) => session.atomically(|s| {
                let plan = Known::plan(known, statement, s, self);
                self.update(s, update, plan)
            }),
            Statement::Delete(delete) => session.atomically(|s| {
                let plan = Known::plan(known, statement, s, self);
                self.delete(s, delete, plan)
            }),
            _ => match Known::plan(known, statement, session, self) {
                Some(plan) => {
                    let (rows, _) = self.execute(&session.txn, plan)?;
                    return Ok(Outcome::Rows { fields: plan.fields.clone(), rows });
                }
                None => self.run(session, statement),
            },
        };
        Ok(done?.0)
    }

    fn run(
        &self,
        session: &mut Session,
        statement: &Statement,
    ) -> Result<(Outcome, Option<Report>)> {
        match statement {
            Statement::Query(query) => {
                let mut binder = self.binder(&session.catalog);
                let bound = binder.query(query)?;
                let (rows, fields, report) = self.query(&session.txn, bound, binder)?;
                Ok((Outcome::Rows { fields, rows }, Some(report)))
            }
            Statement::Explain { analyze, statement } => self.explain(session, *analyze, statement),
            Statement::Suggest(statement) => self.suggest(session, statement),
            Statement::Insert(insert) => session.atomically(|s| self.insert(s, insert)),
            Statement::Update(update) => session.atomically(|s| self.update(s, update, None)),
            Statement::Delete(delete) => session.atomically(|s| self.delete(s, delete, None)),
            Statement::Merge(merge) => session.atomically(|s| self.merge(s, merge)),
            Statement::Analyze(name) => session.atomically(|s| {
                let names = match name {
                    Some(name) => vec![s.catalog.table(name)?.name.clone()],
                    None => s.catalog.tables.keys().cloned().collect(),
                };
                let catalog = Arc::make_mut(&mut s.catalog);
                for name in &names {
                    let table = catalog.table_mut(&Ident::new(name))?;
                    let stats = TableStats::collect(&s.txn, table)?;
                    catalog::save_stats(&mut s.txn, name, &stats)?;
                    table.stats = Some(Arc::new(stats));
                }
                let s = if names.len() == 1 { "" } else { "s" };
                Ok((Outcome::Done(format!("Analyzed {} table{s}", names.len())), None))
            }),
            Statement::CreateTableAs { name, if_not_exists, query } => {
                session.atomically(|s| self.create_as(s, name, *if_not_exists, query))
            }
            Statement::Vacuum => session.atomically(|s| {
                let (catalog, fewer) = vacuum(&mut s.txn, &s.catalog)?;
                s.catalog = Arc::new(catalog);
                let kb = u64::from(fewer) * PAGE_SIZE as u64 / 1024;
                let done = match fewer {
                    0 => "There were no free pages".into(),
                    1 => format!("Gave back 1 page, {kb} KB"),
                    _ => format!("Gave back {fewer} pages, {kb} KB"),
                };
                Ok((Outcome::Done(done), None))
            }),
            _ => session.atomically(|s| {
                let (catalog, done) = schema::change(&mut s.txn, &s.catalog, statement)?;
                s.catalog = Arc::new(catalog);
                Ok((Outcome::Done(done), None))
            }),
        }
    }

    fn plan_statement(
        &self,
        txn: &Txn,
        statement: &Statement,
        mut binder: Binder,
    ) -> Result<Planned> {
        let catalog = binder.catalog;
        let (bound, targets) = match statement {
            Statement::Query(query) => (binder.query(query)?, Vec::new()),
            Statement::Update(update) => binder.change(catalog.table(&update.table)?, update)?,
            Statement::Delete(delete) => binder.removal(catalog.table(&delete.table)?, delete)?,
            _ => fail!(Unsupported, "this statement has no plan"),
        };
        Ok(Planned { targets, ..self.plan(txn, bound, binder)? })
    }

    fn plan(&self, txn: &Txn, bound: BoundQuery, binder: Binder) -> Result<Planned> {
        let outputs: Vec<ColId> = bound.outputs.iter().map(|(_, id)| *id).collect();
        let columns = binder.columns;
        let fields = bound
            .outputs
            .iter()
            .map(|(name, id)| Field { name: name.to_string(), ty: columns.get(*id).ty })
            .collect();
        let plan = plan(bound.plan, &outputs, columns, txn, self.planner)?;
        Ok(Planned { plan, outputs, fields, targets: Vec::new() })
    }

    fn execute(&self, txn: &Txn, planned: &Planned) -> Result<(Vec<Row>, Option<Measured>)> {
        let options = RunOptions {
            clock: self.watch.clock,
            trace: self.watch.trace,
            max_steps: self.max_steps,
            max_memory: self.max_memory,
            interrupt: Some(self.interrupt),
            seed: self.seed,
            now: self.now,
            params: self.params,
        };
        let mut execution = Execution::new(&planned.plan, &planned.outputs, txn, options);
        let mut rows = Vec::new();
        while let Some(row) = execution.next_row()? {
            execution.hold(&row)?;
            rows.push(row);
        }
        let measured = execution.finish();
        Ok((rows, self.watch.clock.is_some().then_some(measured)))
    }

    fn query(
        &self,
        txn: &Txn,
        bound: BoundQuery,
        binder: Binder,
    ) -> Result<(Vec<Row>, Vec<Field>, Report)> {
        let start = self.watch.clock.map(|clock| clock());
        let planned = self.plan(txn, bound, binder)?;
        let planning = self.watch.clock.zip(start).map(|(clock, start)| clock() - start);
        let (rows, measured) = self.execute(txn, &planned)?;
        Ok((rows, planned.fields, Report { plan: planned.plan, measured, planning }))
    }

    fn explain(
        &self,
        session: &mut Session,
        analyze: bool,
        statement: &Statement,
    ) -> Result<(Outcome, Option<Report>)> {
        let catalog = session.catalog.clone();
        let report = if analyze {
            // Measuring needs a clock. Without one, count but do not time.
            const STILL: fn() -> f64 = || 0.0;
            let clock = self.watch.clock.unwrap_or(&STILL);
            let runner = Runner { watch: Watch { clock: Some(clock), ..self.watch }, ..*self };
            runner.run(session, statement)?.1
        } else {
            let mut binder = self.binder(&catalog);
            let bound = match statement {
                Statement::Query(query) => Some(binder.query(query)?),
                Statement::Insert(insert) => {
                    let table = catalog.table(&insert.table)?;
                    let targets = insert_targets(table, &insert.columns)?;
                    Some(binder.insert_source(table, &targets, &insert.source)?)
                }
                Statement::Update(u) => Some(binder.change(catalog.table(&u.table)?, u)?.0),
                Statement::Delete(d) => Some(binder.removal(catalog.table(&d.table)?, d)?.0),
                Statement::Merge(m) => Some(binder.merge(catalog.table(&m.table)?, m)?.0),
                _ => None,
            };
            match bound {
                Some(bound) => {
                    let outputs: Vec<_> = bound.outputs.iter().map(|(_, id)| *id).collect();
                    let columns = binder.columns;
                    let plan = plan(bound.plan, &outputs, columns, &session.txn, self.planner)?;
                    Some(Report { plan, measured: None, planning: None })
                }
                None => None,
            }
        };
        let Some(report) = report else {
            fail!(Unsupported, "this statement has no plan to explain");
        };
        let rows = report.lines().into_iter().map(|line| vec![Value::text(line)]).collect();
        let fields = vec![Field { name: "plan".into(), ty: Some(Type::Text) }];
        Ok((Outcome::Rows { fields, rows }, Some(report)))
    }

    fn suggest(
        &self,
        session: &Session,
        statement: &Statement,
    ) -> Result<(Outcome, Option<Report>)> {
        let (catalog, txn) = (&session.catalog, &session.txn);
        let bind = |catalog: &Catalog| {
            let mut binder = self.binder(catalog);
            let bound = match statement {
                Statement::Query(query) => binder.query(query)?,
                Statement::Update(u) => binder.change(catalog.table(&u.table)?, u)?.0,
                Statement::Delete(d) => binder.removal(catalog.table(&d.table)?, d)?.0,
                Statement::Merge(m) => binder.merge(catalog.table(&m.table)?, m)?.0,
                _ => fail!(Unsupported, "an index would not help this statement"),
            };
            let outputs: Vec<_> = bound.outputs.iter().map(|(_, id)| *id).collect();
            Ok((bound.plan, outputs, binder.columns))
        };
        let plan_with = |catalog: &Catalog, record| {
            let (logical, outputs, columns) = bind(catalog)?;
            let options = PlannerOptions { record, ..self.planner };
            plan(logical, &outputs, columns, txn, options)
        };
        let (logical, outputs, mut columns) = bind(catalog)?;
        let logical = optimize(logical, &outputs, &mut columns, self.planner.rules, None);
        let (suggestions, catalog) =
            suggest(txn, catalog, &logical, &columns, &|catalog| plan_with(catalog, false))?;
        let plan = plan_with(&catalog, self.planner.record)?;
        let round = |cost: f64| Value::Real((cost * 10.0).round() / 10.0);
        let row = |suggestion: Suggestion| {
            vec![
                Value::text(suggestion.sql),
                round(suggestion.before),
                round(suggestion.after),
                Value::Integer(suggestion.size.div_ceil(1024) as i64),
            ]
        };
        let rows = suggestions.into_iter().map(row).collect();
        let report = Report { plan, measured: None, planning: None };
        Ok((Outcome::Rows { fields: suggest_fields(), rows }, Some(report)))
    }

    /// Makes a table with the columns and the rows of a query.
    fn create_as(
        &self,
        session: &mut Session,
        name: &Ident,
        if_not_exists: bool,
        query: &Query,
    ) -> Result<(Outcome, Option<Report>)> {
        if if_not_exists && session.catalog.tables.contains_key(&name.name) {
            return Ok((Outcome::Done(format!("Table {name} exists already")), None));
        }
        let mut binder = self.binder(&session.catalog);
        let bound = binder.query(query)?;
        let (rows, fields, report) = self.query(&session.txn, bound, binder)?;
        let column = |field: &Field| ColumnDef {
            name: Ident { name: field.name.clone(), span: name.span },
            // Nothing but NULL has no type.
            ty: field.ty.unwrap_or(Type::Text),
            size: None,
            primary_key: false,
            not_null: false,
            unique: false,
            default: None,
            generated: None,
            check: None,
            references: None,
        };
        let definition = CreateTable {
            name: name.clone(),
            if_not_exists: false,
            columns: fields.iter().map(column).collect(),
            constraints: Vec::new(),
        };
        let statement = Statement::CreateTable(Box::new(definition));
        let (catalog, done) = schema::change(&mut session.txn, &session.catalog, &statement)?;
        session.catalog = Arc::new(catalog);
        let table = session.catalog.table(name)?.clone();
        let env = self.env();
        let mut changes = Changes::new(&mut session.txn, session.catalog.clone(), &env);
        let count = rows.len();
        for mut row in rows {
            changes.insert(&table, &mut row)?;
        }
        let s = if count == 1 { "" } else { "s" };
        Ok((Outcome::Done(format!("{done} with {count} row{s}")), Some(report)))
    }

    fn env(&self) -> RowEnv {
        RowEnv(RefCell::new(Rng::new(!self.seed)), self.now)
    }

    /// Runs an `INSERT` for each of some lists of parameters. `done` counts
    /// them, as far as it gets.
    fn fill<'p>(
        &self,
        session: &mut Session,
        filling: &Filling,
        params: impl Iterator<Item = &'p [Value]>,
        done: &mut usize,
    ) -> Result<Outcome> {
        let Filling { catalog, table, targets, rows } = filling;
        let rows = rows.as_deref().unwrap_or_default();
        let env = self.env();
        let mut binder = Binder::new(catalog, &[]);
        let mut changes = Changes::new(&mut session.txn, catalog.clone(), &env);
        let mut count = 0;
        let mut sources: Vec<Row> = Vec::with_capacity(rows.len());
        for params in params {
            // A wrong value anywhere comes before a constraint that fails.
            for cells in rows {
                let mut values = Vec::with_capacity(cells.len());
                for (cell, &column) in cells.iter().zip(targets) {
                    let column = &table.columns[column];
                    values.push(match cell {
                        Cell::Is(value) => value.clone(),
                        Cell::Param(index, span) => match params.get(*index) {
                            None => fail!(Name, "parameter ${} has no value", index + 1),
                            Some(Value::Null) => Value::Null,
                            Some(value)
                                if value.type_of() == Some(column.ty) && column.size.is_none() =>
                            {
                                value.clone()
                            }
                            Some(value) => {
                                let value = Scalar::Const(value.clone());
                                binder.assign(value, column, *span)?.eval(&[], &env)?
                            }
                        },
                    });
                }
                sources.push(values);
            }
            for values in sources.drain(..) {
                let mut row = new_row(table, targets, values, &env)?;
                changes.insert(table, &mut row)?;
                count += 1;
            }
            *done += 1;
        }
        changes.finish()?;
        let changes = std::mem::take(&mut changes.changes);
        self.fire(session, &changes)?;
        Ok(Outcome::Changed(count))
    }

    fn insert(&self, session: &mut Session, insert: &Insert) -> Result<(Outcome, Option<Report>)> {
        let catalog = session.catalog.clone();
        let table = catalog.table(&insert.table)?.clone();
        let targets = insert_targets(&table, &insert.columns)?;
        let returning = self.returning(&catalog, &table, &None, &insert.returning)?;
        let mut binder = self.binder(&catalog);
        let conflict = match &insert.on_conflict {
            Some(conflict) => Some(bind_conflict(&mut binder, &table, conflict)?),
            None => None,
        };
        let mut bound = binder.insert_source(&table, &targets, &insert.source)?;
        // Read everything before writing anything: the source may be the table
        // itself.
        let watched = self.watch.clock.is_some() || self.planner.record;
        let constant = if watched { None } else { constant_rows(&mut bound.plan) };
        let (sources, report) = match constant {
            Some(rows) => (rows, None),
            None => {
                let (rows, _, report) = self.query(&session.txn, bound, binder)?;
                (rows, Some(report))
            }
        };
        let env = self.env();
        let mut changes = Changes::new(&mut session.txn, catalog.clone(), &env);
        let mut changed = Vec::with_capacity(sources.len());
        for source in sources {
            let mut row = new_row(&table, &targets, source, &env)?;
            if let Some((columns, set, filter)) = &conflict
                && let Some((rowid, old)) = changes.find_clash(&table, &row, columns.as_deref())?
            {
                let both = [&old[..], &row].concat();
                if set.is_empty() || !is_true(filter.as_ref(), &both, &env)? {
                    continue;
                }
                let mut new = old.clone();
                for (column, expr) in set {
                    new[*column] = expr.eval(&both, &env)?;
                }
                let mut update = [Updated { rowid, old, new }];
                let set: Vec<_> = set.iter().map(|(column, _)| *column).collect();
                changes.update(&table, &mut update, &set)?;
                let [update] = update;
                changed.push(update.new);
                continue;
            }
            changes.insert(&table, &mut row)?;
            changed.push(row);
        }
        changes.finish()?;
        let changes = std::mem::take(&mut changes.changes);
        let outcome = self.outcome(&table, returning, &changed, &env)?;
        self.fire(session, &changes)?;
        Ok((outcome, report))
    }

    fn update(
        &self,
        session: &mut Session,
        update: &Update,
        known: Option<&Planned>,
    ) -> Result<(Outcome, Option<Report>)> {
        let catalog = session.catalog.clone();
        let table = catalog.table(&update.table)?.clone();
        let returning = self.returning(&catalog, &table, &update.alias, &update.returning)?;
        let (rows, targets, report) = match known {
            Some(plan) => (self.execute(&session.txn, plan)?.0, plan.targets.clone(), None),
            None => {
                let mut binder = self.binder(&catalog);
                let (bound, targets) = binder.change(&table, update)?;
                let (rows, _, report) = self.query(&session.txn, bound, binder)?;
                (rows, targets, Some(report))
            }
        };
        let width = table.columns.len();
        let mut changed = Vec::with_capacity(rows.len());
        for mut row in once_each(rows, update.from.is_some()) {
            let values = row.split_off(1 + width);
            let old = row.split_off(1);
            let mut new = old.clone();
            targets.iter().zip(values).for_each(|(&column, value)| new[column] = value);
            changed.push(Updated { rowid: rowid_of(&row)?, old, new });
        }
        let env = self.env();
        let mut changes = Changes::new(&mut session.txn, catalog, &env);
        changes.update(&table, &mut changed, &targets)?;
        changes.finish()?;
        let changes = std::mem::take(&mut changes.changes);
        let rows: Vec<_> = changed.into_iter().map(|change| change.new).collect();
        let outcome = self.outcome(&table, returning, &rows, &env)?;
        self.fire(session, &changes)?;
        Ok((outcome, report))
    }

    fn delete(
        &self,
        session: &mut Session,
        delete: &Delete,
        known: Option<&Planned>,
    ) -> Result<(Outcome, Option<Report>)> {
        let catalog = session.catalog.clone();
        let table = catalog.table(&delete.table)?.clone();
        let returning = self.returning(&catalog, &table, &delete.alias, &delete.returning)?;
        let (rows, report) = match known {
            Some(plan) => (self.execute(&session.txn, plan)?.0, None),
            None => {
                let mut binder = self.binder(&catalog);
                let (bound, _) = binder.removal(&table, delete)?;
                let (rows, _, report) = self.query(&session.txn, bound, binder)?;
                (rows, Some(report))
            }
        };
        let env = self.env();
        let mut changes = Changes::new(&mut session.txn, catalog, &env);
        let mut removed = Vec::with_capacity(rows.len());
        for mut row in once_each(rows, delete.using.is_some()) {
            let old = row.split_off(1);
            changes.delete(&table, rowid_of(&row)?, old.clone())?;
            removed.push(old);
        }
        changes.finish()?;
        let changes = std::mem::take(&mut changes.changes);
        let outcome = self.outcome(&table, returning, &removed, &env)?;
        self.fire(session, &changes)?;
        Ok((outcome, report))
    }

    fn merge(&self, session: &mut Session, merge: &Merge) -> Result<(Outcome, Option<Report>)> {
        let catalog = session.catalog.clone();
        let table = catalog.table(&merge.table)?.clone();
        let returning = self.returning(&catalog, &table, &merge.alias, &merge.returning)?;
        let mut binder = self.binder(&catalog);
        let (bound, cases) = binder.merge(&table, merge)?;
        let (rows, _, report) = self.query(&session.txn, bound, binder)?;
        let env = self.env();
        let width = table.columns.len();
        let mut seen = FastSet::default();
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        let mut updated: Vec<Vec<Updated>> = cases.iter().map(|_| Vec::new()).collect();
        for row in rows {
            let Value::Integer(number) = row[1 + width] else { continue };
            let case = &cases[number as usize];
            if let Action::Update | Action::Delete = case.action
                && !seen.insert(row[0].clone())
            {
                let error = err!(Constraint, "a row of {} has more than one match", table.name);
                return Err(error.hint("make sure that ON finds at most one row for each"));
            }
            let old = || row[1..=width].to_vec();
            let values = &row[case.start..case.start + case.targets.len()];
            match case.action {
                Action::Nothing => {}
                Action::Delete => removed.push((rowid_of(&row)?, old())),
                Action::Update => {
                    let mut new = old();
                    let values = values.iter().cloned();
                    case.targets.iter().zip(values).for_each(|(&at, value)| new[at] = value);
                    let change = Updated { rowid: rowid_of(&row)?, old: old(), new };
                    updated[number as usize].push(change);
                }
                Action::Insert => {
                    added.push(new_row(&table, &case.targets, values.to_vec(), &env)?);
                }
            }
        }
        let mut changes = Changes::new(&mut session.txn, catalog, &env);
        let mut changed = Vec::new();
        for (rowid, row) in removed {
            changed.push(row.clone());
            changes.delete(&table, rowid, row)?;
        }
        for (case, mut rows) in cases.iter().zip(updated) {
            changes.update(&table, &mut rows, &case.targets)?;
            changed.extend(rows.into_iter().map(|change| change.new));
        }
        for mut row in added {
            changes.insert(&table, &mut row)?;
            changed.push(row);
        }
        changes.finish()?;
        let changes = std::mem::take(&mut changes.changes);
        let outcome = self.outcome(&table, returning, &changed, &env)?;
        self.fire(session, &changes)?;
        Ok((outcome, Some(report)))
    }

    /// Runs the triggers that some changes set off.
    fn fire(&self, session: &mut Session, changes: &[Change]) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        if self.depth == MOST_NESTED {
            let error = err!(Runtime, "triggers set each other off more than {MOST_NESTED} times");
            return Err(error.hint("a WHEN can end that"));
        }
        let catalog = session.catalog.clone();
        let env = self.env();
        // Each statement is planned once, for all rows.
        let mut plans: FastMap<(String, usize), Option<Planned>> = FastMap::default();
        for (number, change) in changes.iter().enumerate() {
            let (old, new) = (change.old.is_some(), change.new.is_some());
            let params = change.params();
            for trigger in &change.table.triggers {
                if !trigger.is_for(&change.table, old, new, &change.set) {
                    continue;
                }
                let runner = Runner {
                    params: &params,
                    watch: Watch::default(),
                    seed: self.seed.wrapping_mul(0x9E37_79B9).wrapping_add(number as u64),
                    row: Some(trigger.names(&change.table)),
                    depth: self.depth + 1,
                    ..*self
                };
                let mut run = || {
                    if let Some(when) = &trigger.when
                        && !runner.binder(&catalog).row_condition(when)?.is_true(&[], &env)?
                    {
                        return Ok(());
                    }
                    for (i, statement) in trigger.body.iter().enumerate() {
                        let key = (trigger.name.name.clone(), i);
                        let plan = plans.entry(key).or_insert_with(|| {
                            let mut binder = runner.binder(&catalog);
                            binder.reusable = true;
                            runner.plan_statement(&session.txn, statement, binder).ok()
                        });
                        match (statement, plan.as_ref()) {
                            (Statement::Insert(insert), _) => drop(runner.insert(session, insert)?),
                            (Statement::Update(u), plan) => drop(runner.update(session, u, plan)?),
                            (Statement::Delete(d), plan) => drop(runner.delete(session, d, plan)?),
                            (_, Some(plan)) => drop(runner.execute(&session.txn, plan)?),
                            (statement, None) => drop(runner.run(session, statement)?),
                        }
                    }
                    Ok(())
                };
                run().map_err(|error: Error| error.inside(&trigger.name.name))?;
            }
        }
        Ok(())
    }

    fn returning(
        &self,
        catalog: &Catalog,
        table: &Arc<Table>,
        alias: &Option<Ident>,
        items: &[SelectItem],
    ) -> Result<Vec<(Arc<str>, Scalar)>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        self.binder(catalog).returning(table, alias.as_ref(), items)
    }

    fn outcome(
        &self,
        table: &Table,
        returning: Vec<(Arc<str>, Scalar)>,
        rows: &[Row],
        env: &dyn Env,
    ) -> Result<Outcome> {
        if returning.is_empty() {
            return Ok(Outcome::Changed(rows.len() as u64));
        }
        let mut results: Vec<Row> = Vec::with_capacity(rows.len());
        for row in rows {
            results.push(returning.iter().map(|(_, e)| e.eval(row, env)).collect::<Result<_>>()?);
        }
        let fields = returning.into_iter().enumerate().map(|(i, (name, expr))| {
            let ty = match expr {
                Scalar::Slot(slot) => Some(table.columns[slot].ty),
                _ => results.iter().find_map(|row| row[i].type_of()),
            };
            Field { name: name.to_string(), ty }
        });
        Ok(Outcome::Rows { fields: fields.collect(), rows: results })
    }
}

/// A row with some values, and defaults for the rest.
fn new_row(table: &Table, targets: &[usize], values: Vec<Value>, env: &dyn Env) -> Result<Row> {
    if targets.len() == table.columns.len() && targets.is_sorted() {
        // Every column has a value, so none is generated.
        return Ok(values);
    }
    let mut row: Row = table.columns.iter().map(|c| c.default.clone()).collect();
    for (at, column) in table.columns.iter().enumerate() {
        if let Some(expr) = &column.computed_default
            && !targets.contains(&at)
        {
            row[at] = expr.eval(&[], env)?;
        }
    }
    for (&target, value) in targets.iter().zip(values) {
        row[target] = value;
    }
    table.fill(&mut row)?;
    Ok(row)
}

fn is_true(filter: Option<&Scalar>, row: &[Value], env: &dyn Env) -> Result<bool> {
    filter.map_or(Ok(true), |filter| filter.is_true(row, env))
}

/// Drops all but the first of the rows with one row id. A row that finds
/// several partners in another table still changes only once.
fn once_each(mut rows: Vec<Row>, joined: bool) -> Vec<Row> {
    if joined {
        let mut seen = FastSet::default();
        rows.retain(|row| seen.insert(row[0].clone()));
    }
    rows
}

fn rowid_of(row: &[Value]) -> Result<i64> {
    match row[0] {
        Value::Integer(id) => Ok(id),
        _ => Err(err!(Corrupt, "a row has no id")),
    }
}

/// The rows of a `VALUES` that holds nothing but constants. There is nothing to
/// plan about it, and most inserts are like that.
fn constant_rows(plan: &mut Logical) -> Option<Vec<Row>> {
    let Logical::Project { input, exprs } = plan else { return None };
    let Logical::Values { columns, rows } = &mut **input else { return None };
    let plain = exprs.iter().zip(columns).all(|((_, e), id)| *e == Scalar::Column(*id));
    let constant = |scalar: &Scalar| matches!(scalar, Scalar::Const(_));
    if !plain || !rows.iter().flatten().all(constant) {
        return None;
    }
    let value = |scalar| match scalar {
        Scalar::Const(value) => value,
        _ => unreachable!("all are constant"),
    };
    let rows = std::mem::take(rows);
    Some(rows.into_iter().map(|row| row.into_iter().map(value).collect()).collect())
}

pub(crate) fn suggest_fields() -> Vec<Field> {
    let field = |(name, ty): (&str, _)| Field { name: name.into(), ty: Some(ty) };
    let fields = [
        ("statement", Type::Text),
        ("cost_before", Type::Real),
        ("cost_after", Type::Real),
        ("kb", Type::Integer),
    ];
    fields.into_iter().map(field).collect()
}

pub(crate) fn insert_targets(table: &Table, columns: &[Ident]) -> Result<Vec<usize>> {
    if columns.is_empty() {
        let given = |at: &usize| table.columns[*at].generated.is_none();
        return Ok((0..table.columns.len()).filter(given).collect());
    }
    let targets = table.columns(columns)?;
    for (&at, name) in targets.iter().zip(columns) {
        writable(table, at, name)?;
    }
    Ok(targets)
}

/// The key that may clash, the new values and the condition of `DO UPDATE`.
type BoundConflict = (Option<Vec<usize>>, Vec<(usize, Scalar)>, Option<Scalar>);

pub(crate) fn bind_conflict(
    binder: &mut Binder,
    table: &Arc<Table>,
    conflict: &OnConflict,
) -> Result<BoundConflict> {
    let columns = if conflict.columns.is_empty() {
        None
    } else {
        let columns = table.columns(&conflict.columns)?;
        let same =
            |key: &[usize]| key.len() == columns.len() && key.iter().all(|c| columns.contains(c));
        if !same(&table.primary_key)
            && !table.indexes.iter().any(|i| i.is_key() && same(&i.columns))
        {
            let shown = table.column_names(&columns);
            return Err(err!(Constraint, "{}.{shown} is not a unique key", table.name)
                .at(conflict.columns[0].span));
        }
        Some(columns)
    };
    let targets = conflict.set.iter().map(|(name, _)| table.column(name));
    let targets: Vec<_> = targets.collect::<Result<_>>()?;
    let set: Vec<_> = targets.iter().zip(&conflict.set).collect();
    let values: Vec<_> = set.iter().map(|(at, (_, expr))| or_default(expr, table, **at)).collect();
    let mut exprs = Vec::new();
    for ((at, (name, _)), expr) in set.iter().zip(&values) {
        exprs.push((&**expr, Goal::Store(writable(table, **at, name)?)));
    }
    if let Some(filter) = &conflict.filter {
        exprs.push((filter, Goal::Condition));
    }
    let mut bound = binder.row_exprs(table, Some("excluded"), &exprs, "ON CONFLICT")?;
    let filter = if conflict.filter.is_some() { bound.pop() } else { None };
    Ok((columns, targets.into_iter().zip(bound).collect(), filter))
}
