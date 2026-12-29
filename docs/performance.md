# Performance

The same SQL on the same data in Quarry and in SQLite, both in memory. The database is the one in the playground: 40,000 tickets, 8,000 trips, 3,000 passengers, 104 connections, with the same indexes and with statistics in both. Each number is the median of repeated runs on a cloud machine with four cores. The last row uses a real file, with a sync at every commit in both.

| Work | Quarry | SQLite | Quarry is |
| --- | ---: | ---: | ---: |
| Load 51,000 rows and build 8 indexes | 232.5 ms | 69.2 ms | 3.4× slower |
| Look up one row by key | 8.6 µs | 2.2 µs | 4.0× slower |
| Look up 13 rows by index | 12 µs | 3.7 µs | 3.3× slower |
| Filter 40,000 rows | 2.5 ms | 2.4 ms | 1.0× slower |
| Group 40,000 rows | 10.2 ms | 8.3 ms | 1.2× slower |
| Best 10 of 40,000 | 3.4 ms | 1.5 ms | 2.3× slower |
| Sort 40,000 rows | 16.6 ms | 13.4 ms | 1.2× slower |
| Join four tables, a few rows | 134 µs | 22 µs | 6.1× slower |
| Join five tables and group | 5.9 ms | 3.7 ms | 1.6× slower |
| Join without an index | 516 µs | 206 µs | 2.5× slower |
| Correlated subquery | 1.9 ms | 1481.6 ms | 781.3× faster |
| NOT EXISTS | 9.5 ms | 4.8 ms | 2.0× slower |
| Count distinct | 3.2 ms | 588 µs | 5.4× slower |
| Window over 8,000 rows | 4.8 ms | 8.7 ms | 1.8× faster |
| Recursive: all cities from Lisbon | 82 µs | 31 µs | 2.7× slower |
| Look up one row by key, prepared | 1.3 µs | 0.7 µs | 1.9× slower |
| Look up 13 rows by index, prepared | 6.3 µs | 3.0 µs | 2.1× slower |
| Join four tables, a few rows, prepared | 54 µs | 22 µs | 2.5× slower |
| Change 7,000 rows | 13.3 ms | 3.1 ms | 4.3× slower |
| Commit one row to disk | 191 µs | 69 µs | 2.8× slower |

Repeat it with `cargo run --release -p compare --example bench`.

## How to read it

**SQLite is better at small things.** It has had 25 years of care for exactly this. Quarry plans each query from scratch with a costly search, which is most of the time in the join of four tables with a few rows. SQLite also reads values straight from the page, while Quarry makes a row first, unless a simple condition has already ruled the row out.

**Quarry is better where the plan matters.** The correlated subquery is the clearest case. SQLite runs the inner query for each of 8,000 trips. Quarry turns it into [one join](decisions/0005-subqueries.md). This is a matter of method, not of speed: with an index on the train, SQLite's way would be far less slow.

**Commits pay for whole pages.** The [log](decisions/0001-write-ahead-log.md) syncs once per commit, as SQLite's does, and writes every changed page in full.

## What has helped so far

Each step came from a profile, and was measured with this benchmark.

| Change | Effect |
| --- | --- |
| Check simple conditions on the bytes of a record, before making the row | Filters: 4.5 ms to 2.4 ms |
| Overwrite a cell in place if the new one is not longer, instead of tidying the page | Updates: 18.6 ms to 8.9 ms |
| Let operators that keep no row share one list | Groups and top 10: about 15% to 20% less |
| Keep the plan of a prepared query | One row by key: 8.6 µs to 0.8 µs |
| Compare with the last value before asking the hash table | Count distinct: 3.1 ms to 2.3 ms |

## What would help most

1. Passing rows on in batches.
2. Planning small queries with less memory traffic: nearly half of that time goes to the allocator.
3. Finding the plan of a query by its text, for programs that do not prepare.
