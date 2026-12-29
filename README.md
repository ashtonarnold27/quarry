# Quarry

A SQL database engine written from scratch in Rust, and a browser playground that shows how it plans and runs each query.

**[Try it in your browser](https://ashtonarnold27.github.io/quarry/)**

![A query with three joins, its result, and the plan that ran](docs/images/query.png)

Quarry has its own SQL parser, cost-based planner, executor, B+trees, page cache, write-ahead log and crash recovery. The engine has **no dependencies** and **no `unsafe` code**. The same code runs as a native library, in a command line shell, and in a web page as 750 KB of compressed WebAssembly. There is no server to run, but [there can be one](#from-other-languages).

## What you can see in the playground

| | |
| --- | --- |
| ![The plans that were weighed, with their costs](docs/images/choices.png) | **Query.** Follow a query from text to rewritten plan to chosen plan to rows. See every plan that the planner weighed and what it expected each to cost. Take an ability such as hash joins away and watch it find another way. Replay the run one row at a time. Let it suggest an index, create it, and compare. |
| ![A tree, the page that holds a row, and its bytes](docs/images/storage.png) | **Storage.** Every page of the file, the tree each belongs to, the path to any row, and the bytes that hold it. |
| ![Two sessions side by side](docs/images/transactions.png) | **Transactions.** Two sessions on one database, with four stories that show what each of them sees, or your own statements. |
| ![A database after a power cut](docs/images/crash.png) | **Crash lab.** Cut the power in the middle of a money transfer and watch recovery sort out the log. Switch off the wait for the disk to see what that would cost. |

Drop a CSV file on the page to ask questions about your own data. It never leaves your computer.

## What makes it interesting

- **It is held against SQLite.** A generator writes random tables, queries and changes. Each query runs under thirteen planner settings, and all answers must match those of SQLite. [How it is tested](docs/testing.md)
- **It passes SQLite's own tests.** Of the 5.7 million queries in sqllogictest, it agrees on 99.98%. The other 1,393 differ [on purpose](docs/testing.md#sqlites-own-tests), such as an error for a division by zero. CI runs all of them for every change.
- **It runs TPC-H.** All 22 queries of the standard benchmark for analytical databases give the same answers as in SQLite, and on average faster. [Numbers](docs/performance.md)
- **It survives power cuts.** A simulated disk loses, keeps or tears unconfirmed writes. The tests cut the power 600 times at random moments and check that every reported commit is there and that nothing is half done.
- **Any PostgreSQL client can use it.** `psql`, psycopg, SQLAlchemy, pandas and node-postgres connect to it as if it were PostgreSQL. `\d` in `psql` describes its tables, and SQLAlchemy reads their structure. With `pgbench` 16 clients look up 138,000 rows per second, a little more than from PostgreSQL itself. [How](docs/decisions/0009-postgresql-protocol.md)
- **Readers never wait.** Pages have versions, so a transaction reads the database as of one commit while another one writes. Every history is serializable, and [a checker in the manner of Jepsen](docs/testing.md#serializable-seen-from-outside) looks for one that is not. [Why](docs/decisions/0002-page-versions.md)
- **It knows which index is missing.** The planner is shown indexes that do not exist, and says which it would use and what that would save. A test builds every suggestion and holds it to its promise. [How](docs/decisions/0010-suggested-indexes.md)
- **It checks itself against PostgreSQL too.** What SQLite does not have is compared there: 150,000 calculations with decimal numbers and times, 80,000 [regular expressions](docs/decisions/0011-regular-expressions.md), 20,000 queries on arrays and 5,000 `MERGE` statements, all with the same results.
- **It rewrites subqueries.** A correlated subquery that would run once per row becomes one join. On the sample database that takes 2 ms instead of the 1.5 s that SQLite needs without a suitable index. [How](docs/decisions/0005-subqueries.md)

It looks up a row by key in 1.3 µs, and SQLite takes 2.2 µs, because it [remembers plans](docs/decisions/0012-plans-that-come-back.md). In most other small things SQLite is still faster, usually two to three times, and with many writers PostgreSQL is. [Measurements, and why](docs/performance.md)

## Run it

You need [Rust](https://rustup.rs). The right version installs itself.

```sh
cargo run --release -p quarry-cli                 # a shell on a database in memory
cargo run --release -p quarry-cli -- my.quarry    # the same on a file
```

### From other languages

```sh
cargo run --release -p quarry-cli -- serve my.quarry
psql -h 127.0.0.1 -p 5433
```

```python
import psycopg

with psycopg.connect("host=127.0.0.1 port=5433") as connection:
    connection.execute("CREATE TABLE pets (id INTEGER PRIMARY KEY, name TEXT)")
    connection.execute("INSERT INTO pets VALUES (%s, %s)", (1, "Ink"))
```

### The playground

You also need Node 22 or later:

```sh
cargo install wasm-bindgen-cli --version 0.2.131 --locked
cd web
npm ci
npm run wasm    # compiles the engine
npm run dev
```

### As a library

```rust
use quarry::{Database, Value};

let database = Database::in_memory();
let mut connection = database.connect();
connection.execute(
    "CREATE TABLE pets (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
     INSERT INTO pets (name) VALUES ('Ink'), ('Moss');",
)?;
let rows = connection.query("SELECT name FROM pets ORDER BY id")?;
assert_eq!(rows[1][0], Value::from("Moss"));

// Planned once, then run as often as you like.
let mut by_id = connection.prepare("SELECT name FROM pets WHERE id = $1")?;
let rows = connection.run_prepared(&mut by_id, &[Value::from(1)])?.rows();
```

## Find your way around

| Folder | What it holds |
| --- | --- |
| [`crates/quarry`](crates/quarry/src) | The engine |
| [`crates/cli`](crates/cli/src) | The shell |
| [`crates/server`](crates/server/src) | The server, which speaks the PostgreSQL protocol |
| [`crates/wasm`](crates/wasm/src) | The engine for the browser, and the crash lab |
| [`crates/compare`](crates/compare) | Random tests and measurements against SQLite |
| [`crates/csv`](crates/csv/src) | Turns CSV files into tables |
| [`crates/samples`](crates/samples/src) | The sample database: a year of night trains |
| [`web`](web/src) | The playground, in React and TypeScript |

- [Architecture](docs/architecture.md): the way of a query through the engine
- [Decisions](docs/decisions): what was chosen, what was not, and why
- [The SQL it speaks](docs/sql.md), and what is missing
- [Testing](docs/testing.md) and [performance](docs/performance.md)

## Check it

```sh
cargo test --workspace
cd web && npm test && npm run e2e
```

## License

[MIT](LICENSE)
