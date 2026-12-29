# Performance

The same SQL on the same data in Quarry and in SQLite, both in memory. The database is the one in the playground: 40,000 tickets, 8,000 trips, 3,000 passengers, 104 connections, with the same indexes and with statistics in both. Each number is the median of repeated runs on a cloud machine with four cores. The last row uses a real file, with a sync at every commit in both.

| Work | Quarry | SQLite | Quarry is |
| --- | ---: | ---: | ---: |
| Load 51,000 rows and build 8 indexes | 240.8 ms | 70.1 ms | 3.4× slower |
| Look up one row by key | 9 µs | 2 µs | 4.0× slower |
| Look up 13 rows by index | 12 µs | 4 µs | 3.4× slower |
| Filter 40,000 rows | 4.5 ms | 1.7 ms | 2.7× slower |
| Group 40,000 rows | 7.7 ms | 7.8 ms | 1.0× faster |
| Best 10 of 40,000 | 4.3 ms | 1.4 ms | 3.0× slower |
| Sort 40,000 rows | 18.5 ms | 14.4 ms | 1.3× slower |
| Join four tables, a few rows | 136 µs | 22 µs | 6.3× slower |
| Join five tables and group | 6.6 ms | 3.9 ms | 1.7× slower |
| Join without an index | 542 µs | 204 µs | 2.7× slower |
| Correlated subquery | 2.1 ms | 1456.4 ms | 709.0× faster |
| NOT EXISTS | 11.3 ms | 4.9 ms | 2.3× slower |
| Count distinct | 3.1 ms | 389 µs | 7.9× slower |
| Window over 8,000 rows | 3.2 ms | 5.7 ms | 1.8× faster |
| Recursive: all cities from Lisbon | 64 µs | 20 µs | 3.2× slower |
| Change 7,000 rows | 18.6 ms | 2.7 ms | 6.8× slower |
| Commit one row to disk | 167 µs | 65 µs | 2.6× slower |

Repeat it with `cargo run --release -p compare --example bench`.

## How to read it

**SQLite is better at small things.** It has had 25 years of care for exactly this. Quarry plans each query from scratch with a costly search, which is most of the time in the join of four tables with a few rows. SQLite also reads values straight from the page, while Quarry makes a row first.

**Quarry is better where the plan matters.** The correlated subquery is the clearest case. SQLite runs the inner query for each of 8,000 trips. Quarry turns it into [one join](decisions/0005-subqueries.md). This is a matter of method, not of speed: with an index on the train, SQLite's way would be far less slow.

**Commits pay for whole pages.** The [log](decisions/0001-write-ahead-log.md) syncs once per commit, as SQLite's does, and writes every changed page in full.

## What would help most

1. Reading columns straight from the page instead of making rows.
2. Passing rows on in batches.
3. Remembering plans, so the same query is not planned again.
