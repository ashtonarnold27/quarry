# Testing

A database that is wrong once in a million is useless, so most of the tests look for mistakes that nobody thought of.

## Random queries against SQLite

[`crates/compare`](../crates/compare) makes random tables, fills them, and writes random queries with joins, subqueries, groups, windows, set operations, grouping sets, lateral joins, partial indexes and indexes on expressions. Where SQLite has no such thing, the generator also writes the query in words that SQLite knows, such as a `UNION ALL` for a `ROLLUP`. Each query runs in SQLite once and in Quarry under thirteen planner settings: with everything on, with one ability switched off at a time, with most of them off, and one in which every scan that can change its plan does so. All answers must be equal.

Each query also runs as a prepared one, with a plan that was made for other values.

The settings matter more than they seem to. A wrong rewrite rule usually shows up as two of Quarry's own plans that disagree, which says at once where to look.

Random inserts, updates and deletes, with a `VACUUM` now and then, are compared in the same way, including which ones must fail and what is left after they did. Then `Database::check` walks every tree and compares each index with its table.

```sh
cargo test -p compare                                         # 400 seeds
QUARRY_SEED=9000 QUARRY_CASES=5000 cargo test -p compare      # look further
cargo run -p compare --example differ -- 34 "SELECT …"        # look at one
```

Every CI run also tries 1,000 seeds that no run tried before.

Mistakes that this found, all of them in queries that looked too odd to write a test for:

- A subquery that appeared twice in one expression shared its state, so the second use read the parameters of the first.
- A condition over three tables was applied twice in some join orders. The answer was right, but the estimate was not.
- Tables that fell into three or more groups with nothing to link them crashed the planner. It showed up only after about ten thousand seeds.
- An outer column that a subquery selected kept its identity, so later rules confused the two.

## TPC-H

The 22 queries of [TPC-H](https://www.tpc.org/tpch/) are the standard test for analytical queries. A test runs all of them on a small database in Quarry and in SQLite and compares the answers. The [benchmark](performance.md) uses the same data on a larger scale.

## Power cuts

The engine writes through a small [`Storage`](../crates/quarry/src/storage/file.rs) trait. One implementation, `SimDisk`, plays a disk that loses power. Each write that was not synced may then be there, be missing, or be there in part.

The test runs random transactions, cuts the power at a random write, recovers, and checks three things: every reported commit is there, no transaction is there in part, and every tree is sound. It does this in 150 histories with four cuts each. A second test has four threads that write and one that reads. No commit may be missing that a writer was told about or that the reader saw. Taking either of the two syncs out of the engine makes the test fail, which shows that it tests something.

The crash lab in the playground is the same disk with a user interface.

## The server

The tests use [`postgres`](https://crates.io/crates/postgres), an ordinary driver that knows nothing of Quarry: values of every type in both formats, error codes, transactions of two clients, rows fetched a few at a time, stopping a query. Other tests send nonsense, which may end only its own connection. `psql`, psycopg, SQLAlchemy, asyncpg, pg8000, node-postgres and `pgbench` were tried by hand.

## The rest

- Property tests hold a B+tree against `BTreeMap` through random changes.
- Scripts in [`crates/quarry/tests/sql`](../crates/quarry/tests/sql) hold statements with their expected output. `QUARRY_BLESS=1 cargo test -p quarry --test sql` rewrites them.
- A greedy query of each kind must end with an error when memory is limited.
- Playwright drives the playground in Chromium, Firefox and WebKit, and on two phones with touch: every example, the replay, the four transaction stories, power cuts, stopping an endless query, saving and opening a file, dropping CSV files on the page, and a phone's width.
