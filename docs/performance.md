# Performance

The same SQL on the same data in Quarry and in SQLite, both in memory. The database is the one in the playground: 40,000 tickets, 8,000 trips, 3,000 passengers, 104 connections, with the same indexes and with statistics in both. Each number is the median of repeated runs on a cloud machine with four cores. The last row uses a real file, with a sync at every commit in both.

| Work | Quarry | SQLite | Quarry is |
| --- | ---: | ---: | ---: |
| Load 51,000 rows and build 8 indexes | 151.3 ms | 68.7 ms | 2.2× slower |
| Look up one row by key | 8.7 µs | 2.2 µs | 4.0× slower |
| Look up 13 rows by index | 12 µs | 3.6 µs | 3.3× slower |
| Filter 40,000 rows | 2.7 ms | 1.7 ms | 1.6× slower |
| Group 40,000 rows | 6.5 ms | 7.7 ms | 1.2× faster |
| Best 10 of 40,000 | 3.2 ms | 1.4 ms | 2.2× slower |
| Sort 40,000 rows | 16.5 ms | 13.1 ms | 1.3× slower |
| Join four tables, a few rows | 119 µs | 22 µs | 5.4× slower |
| Join five tables and group | 4.1 ms | 3.7 ms | 1.1× slower |
| Join without an index | 507 µs | 205 µs | 2.5× slower |
| Correlated subquery | 1.8 ms | 1449.2 ms | 816.6× faster |
| NOT EXISTS | 2.8 ms | 4.8 ms | 1.7× faster |
| Count distinct | 774 µs | 400 µs | 1.9× slower |
| Distinct values, often repeated | 58 µs | 15 µs | 3.8× slower |
| Window over 8,000 rows | 2.8 ms | 5.6 ms | 2.0× faster |
| Recursive: all cities from Lisbon | 57 µs | 21 µs | 2.7× slower |
| Look up one row by key, prepared | 0.8 µs | 0.4 µs | 1.8× slower |
| Look up 13 rows by index, prepared | 3.9 µs | 1.8 µs | 2.2× slower |
| Join four tables, a few rows, prepared | 36 µs | 15 µs | 2.5× slower |
| Change 7,000 rows | 8.8 ms | 2.9 ms | 3.1× slower |
| Commit one row to disk | 64 µs | 54 µs | 1.2× slower |

Repeat it with `cargo run --release -p compare --example bench`.

## TPC-H

The 22 queries of the standard benchmark for analytical databases, on 100 MB of data: 600,000 order lines, 150,000 orders.

| Query | Rows | Quarry | SQLite | Quarry is |
| --- | ---: | ---: | ---: | ---: |
| 1. Pricing summary | 4 | 222.9 ms | 330.6 ms | 1.5× faster |
| 2. Minimum cost supplier | 44 | 3.4 ms | 12.7 ms | 3.8× faster |
| 3. Shipping priority | 10 | 72.4 ms | 62.1 ms | 1.2× slower |
| 4. Order priority checking | 5 | 29.5 ms | 21.1 ms | 1.4× slower |
| 5. Local supplier volume | 5 | 35.3 ms | 227.8 ms | 6.5× faster |
| 6. Forecasting revenue change | 1 | 63.7 ms | 55.5 ms | 1.1× slower |
| 7. Volume shipping | 4 | 43.5 ms | 957.1 ms | 22.0× faster |
| 8. National market share | 2 | 17.5 ms | 12.8 ms | 1.4× slower |
| 9. Product type profit | 175 | 121.6 ms | 175.9 ms | 1.4× faster |
| 10. Returned items | 20 | 48.8 ms | 105.7 ms | 2.2× faster |
| 11. Important stock | 22 | 6.2 ms | 3.8 ms | 1.6× slower |
| 12. Shipping modes | 2 | 103.7 ms | 95.1 ms | 1.1× slower |
| 13. Customer distribution | 37 | 145.0 ms | 93.9 ms | 1.5× slower |
| 14. Promotion effect | 1 | 61.8 ms | 660.1 ms | 10.7× faster |
| 15. Top supplier | 1 | 127.1 ms | 501.1 ms | 3.9× faster |
| 16. Parts and suppliers | 2762 | 10.6 ms | 9.4 ms | 1.1× slower |
| 17. Small quantity orders | 1 | 2.0 ms | 4.1 ms | 2.1× faster |
| 18. Large volume customers | 5 | 96.3 ms | 55.5 ms | 1.7× slower |
| 19. Discounted revenue | 1 | 7.7 ms | 2.4 ms | 3.2× slower |
| 20. Potential part promotion | 9 | 10.5 ms | 6.1 ms | 1.7× slower |
| 21. Suppliers who kept orders waiting | 47 | 81.5 ms | 40.5 ms | 2.0× slower |
| 22. Global sales opportunity | 7 | 7.1 ms | 4.0 ms | 1.8× slower |

On average (geometric mean) Quarry is 1.36 times as fast.

Repeat it with `cargo run --release -p compare --example tpch -- 0.1`.

## As a server, next to PostgreSQL

`pgbench` with prepared statements, on 500,000 accounts in a file, in transactions per second. PostgreSQL 16 has its default settings, and both wait for the disk at every commit.

| Work | Clients | Quarry | PostgreSQL | Quarry is |
| --- | ---: | ---: | ---: | ---: |
| Look up one row by key | 1 | 26,600 | 23,400 | 1.1× faster |
| Look up one row by key | 4 | 79,400 | 72,800 | 1.1× faster |
| Look up one row by key | 16 | 160,500 | 136,400 | 1.2× faster |
| Change one row | 1 | 6,500 | 8,900 | 1.4× slower |
| Change one row | 4 | 11,300 | 22,600 | 2.0× slower |
| Change one row | 16 | 10,800 | 41,700 | 3.9× slower |
| A payment: 3 changes, 1 lookup, 1 new row | 1 | 2,400 | 2,700 | 1.1× slower |
| A payment: 3 changes, 1 lookup, 1 new row | 4 | 3,100 | 7,600 | 2.5× slower |
| A payment: 3 changes, 1 lookup, 1 new row | 16 | 2,800 | 11,900 | 4.2× slower |

The scripts are in [`crates/server/bench`](../crates/server/bench). Run one with `pgbench -h 127.0.0.1 -p 5433 -n -M prepared -c 4 -f lookup.sql`.

## How to read it

**SQLite is better at small things.** It has had 25 years of care for exactly this. Quarry plans each query from scratch with a costly search, which is most of the time in the join of four tables with a few rows. SQLite also reads values straight from the page, while Quarry makes a row first, unless a simple condition has already ruled the row out.

**Quarry is better where the plan matters.** The correlated subquery is the clearest case. SQLite runs the inner query for each of 8,000 trips. Quarry turns it into [one join](decisions/0005-subqueries.md). This is a matter of method, not of speed: with an index on the train, SQLite's way would be far less slow.

**Only one can write at a time.** Four clients that change one row each get more done than one, since their commits share a sync. More clients do not help further. In a payment, the client that is writing keeps the others waiting while it talks to the server six times. PostgreSQL lets writers work side by side, [at a price](decisions/0002-page-versions.md).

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
| Pass over repeats in an index by comparing bytes | Count distinct: 2.3 ms to 0.8 ms |
| Drop rows of a join during the scan, on the bytes of the record | TPC-H: 15% faster on average, query 18 by a third |
| Look up the keys of a join when there turn out to be few | TPC-H 20: 43 ms to 8 ms |
| Write over the old log instead of cutting it | One commit: 163 µs to 64 µs |
| Share a sync between commits | Four clients that write: 1.7 times as many commits as one |

## What would help most

1. Passing rows on in batches.
2. Planning small queries with less memory traffic: nearly half of that time goes to the allocator.
3. Finding the plan of a query by its text, for programs that do not prepare.
