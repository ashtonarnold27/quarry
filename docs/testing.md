# Testing

A database that is wrong once in a million is useless, so most of the tests look for mistakes that nobody thought of.

## Random queries against SQLite

[`crates/compare`](../crates/compare) makes random tables, fills them, and writes random queries with joins, subqueries, groups, windows, set operations, grouping sets, lateral joins, partial and descending indexes, indexes on expressions and rows of values. Where SQLite has no such thing, the generator also writes the query in words that SQLite knows, such as a `UNION ALL` for a `ROLLUP`. Each query runs in SQLite once and in Quarry under thirteen planner settings: with everything on, with one ability switched off at a time, with most of them off, and one in which every scan that can change its plan does so. All answers must be equal.

Each query also runs as a prepared one, with a plan that was made for other values.

The settings matter more than they seem to. A wrong rewrite rule usually shows up as two of Quarry's own plans that disagree, which says at once where to look.

Random inserts, updates and deletes, with triggers on some tables and a `VACUUM` now and then, are compared in the same way, including which ones must fail and what is left after they did. Then `Database::check` walks every tree and compares each index with its table.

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
- `NOT (a, b) IN (SELECT …)` forgot that the answer can be `NULL`. This came up in the first run after rows of values were added, which is what the tests are for.
- `ROLLUP (x, y)` over a subquery that selects one column as both `x` and `y` could not tell the two apart. The new seeds of a CI run found it.

A connection [keeps plans](decisions/0012-plans-that-come-back.md) for statements that differ only in their values. [Another test](../crates/quarry/tests/again.rs) sends 7,000 such statements to two databases, one of which plans each from the start, and compares results and errors.

A prepared `INSERT` takes a shorter way too, and [a test](../crates/quarry/tests/fill.rs) checks with random values, right and wrong ones, that it stores the same rows and gives the same errors as the text.

## SQLite's own tests

SQLite has a collection of tests that hold for any SQL database: sqllogictest. Its answers were checked in SQLite, PostgreSQL, MySQL, SQL Server and Oracle. A copy is [on Maven Central](https://central.sonatype.com/artifact/net.hydromatic/sql-logic-test), with 622 files, 211,000 statements and 5.7 million queries.

**Quarry agrees on 5,727,551 of 5,728,944 queries, which is 99.98%.** The run takes 50 seconds on four cores, and CI repeats it for every change. The other 1,393 are differences on purpose:

| Queries | What Quarry does |
| ---: | --- |
| 1,278 | refuses a column that is neither grouped nor in an aggregate, as the standard says |
| 84 | gives `coalesce(1, avg(x))` one type, `REAL`, whichever argument it takes, so a division after it is not a whole one |
| 21 | reports a division by zero, where SQLite gives `NULL` |
| 10 | does not know something that only SQLite has: `REPLACE INTO`, `x'30'`, one column set twice, or a text among numbers |

```sh
curl -O https://repo1.maven.org/maven2/net/hydromatic/sql-logic-test/0.3/sql-logic-test-0.3.jar
unzip sql-logic-test-0.3.jar 'test/*' -d /tmp/logic
cargo run --release -p compare --example logic -- /tmp/logic/test
```

The first run found one wrong answer. `nullif(53, avg(x)) / 71` was divided as a real number, because `nullif` took the type of both arguments instead of the first. It also showed what was missing: descending indexes, `VARCHAR(30)`, `max(ALL x)`, and joins of more than 30 tables.

## Random work against PostgreSQL

SQLite has no decimal numbers, times, intervals, regular expressions or `MERGE`, so it cannot judge them. [`tools/against_postgres.py`](../tools/against_postgres.py) sends random calculations to PostgreSQL and to Quarry's server and compares the text of the answers, digit by digit: divisions with their number of decimal places, a month after January 31, a third of an interval, week 53, patterns of `to_char`. **Of 150,000 calculations all agree**, apart from the 0.4% that need more than the 28 digits that Quarry keeps.

With `--patterns` it sends random regular expressions with random texts instead, and compares every match and every group. 200,000 patterns with six texts each agree. 1,500 answers from PostgreSQL are kept in [`regex.txt`](../crates/quarry/tests/regex.txt), so every CI run checks them without a server.

[`tools/merge_against_postgres.py`](../tools/merge_against_postgres.py) runs random `MERGE` statements in both and compares the count, the errors and the table that is left. 5,000 of 5,000 agree. One thing is left open on purpose: PostgreSQL looks for duplicate keys after each row, so a `MERGE` that deletes a row and inserts its key again works or fails there depending on the order of the rows. Quarry looks once at the end and accepts it.

[`tools/windows_against_postgres.py`](../tools/windows_against_postgres.py) asks for random window frames, percentiles and modes. All of 10,000 answers agree.

[`tools/copy_against_postgres.py`](../tools/copy_against_postgres.py) sends random data through `COPY`, with random delimiters, quotation marks and escapes, cut into pieces anywhere. Two thirds of it is broken. Both accept the same data, keep the same rows and write the same bytes back, in the binary format too, in all of 30,000 rounds.

[`tools/arrays_against_postgres.py`](../tools/arrays_against_postgres.py) builds arrays out of arrays, compares them, and takes them apart into rows. 20,000 of 20,000 queries agree. On the way it found that `-1::bigint` was not understood, which has nothing to do with arrays.

[`tools/reflect.py`](../tools/reflect.py) lets SQLAlchemy make tables and then ask how they are made. It must find what it made.

GitHub runs all of these tools for each change, with new random numbers each time. Setting that up paid off at once, although no answer differed: the patterns took a minute longer than in PostgreSQL. Quarry looked through all of Unicode for each `[[:alpha:]]` and `\s` in a new pattern. Now it does that once, and the random patterns run seven times faster.

The first run showed what was not there yet, such as `DY` in a pattern, and that `max` of 0.50 and 0.5 keeps the later one.

## TPC-H

The 22 queries of [TPC-H](https://www.tpc.org/tpch/) are the standard test for analytical queries. A test runs all of them on a small database in Quarry and in SQLite and compares the answers. The [benchmark](performance.md) uses the same data on a larger scale.

## Power cuts

The engine writes through a small [`Storage`](../crates/quarry/src/storage/file.rs) trait. One implementation, `SimDisk`, plays a disk that loses power. Each write that was not synced may then be there, be missing, or be there in part.

The test runs random transactions, cuts the power at a random write, recovers, and checks three things: every reported commit is there, no transaction is there in part, and every tree is sound. It does this in 150 histories with four cuts each. A second test has four threads that write and one that reads. No commit may be missing that a writer was told about or that the reader saw. Taking either of the two syncs out of the engine makes the test fail, which shows that it tests something.

The crash lab in the playground is the same disk with a user interface.

## Serializable, seen from outside

Six threads read lists and append to them in random transactions, and write down what they saw. [The checker](../crates/quarry/tests/serializable.rs) knows nothing about the engine. It works out who must have come before whom: the writer of a number before its reader, a reader before the next writer of what it read, and a finished transaction before one that began later. If this graph has a cycle, no order of the transactions explains what they saw. Jepsen's [Elle](https://github.com/jepsen-io/elle) finds mistakes in databases in this way.

Two deliberate mistakes show that it works. Letting a transaction write although it read an old snapshot gives a cycle (write skew), and leaving out the check for conflicts loses committed numbers.

## The server

The tests use [`postgres`](https://crates.io/crates/postgres), an ordinary driver that knows nothing of Quarry: values of every type in both formats, error codes, transactions of two clients, rows fetched a few at a time, stopping a query. Other tests send nonsense, which may end only its own connection. `psql`, psycopg, SQLAlchemy, asyncpg, pg8000, node-postgres and `pgbench` were tried by hand.

## The rest

- Property tests hold a B+tree against `BTreeMap` through random changes.
- Scripts in [`crates/quarry/tests/sql`](../crates/quarry/tests/sql) hold statements with their expected output. `QUARRY_BLESS=1 cargo test -p quarry --test sql` rewrites them.
- Random queries with words dropped, swapped or replaced must end with a result or an error, never with a panic. A run over 170,000 seeds tried four million of them.
- Database files with changed bytes, pages in each other's place and pages that point to the wrong ones, all with their checksums made right again, must be answered with an error or a result, never with a panic or an endless loop. So a file from a stranger is safe to open. A run tried 117,000 of them.
- A greedy query of each kind must end with an error when memory is limited.
- Playwright drives the playground in Chromium, Firefox and WebKit, and on two phones with touch: every example, the replay, the four transaction stories, power cuts, stopping an endless query, saving and opening a file, dropping CSV files on the page, and a phone's width.
