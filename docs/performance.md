# Performance

The same SQL on the same data in Quarry and in SQLite, both in memory. The database is the one in the playground: 40,000 tickets, 8,000 trips, 3,000 passengers, 104 connections, with the same indexes and with statistics in both. Each number is the median of repeated runs on a cloud machine with four cores. The last row uses a real file, with a sync at every commit in both.

| Work | Quarry | SQLite | Quarry is |
| --- | ---: | ---: | ---: |
| Load 51,000 rows and build 8 indexes | 156.4 ms | 69.7 ms | 2.2× slower |
| Look up one row by key | 8.9 µs | 2.2 µs | 4.1× slower |
| Look up 13 rows by index | 13 µs | 3.7 µs | 3.4× slower |
| Filter 40,000 rows | 2.7 ms | 1.8 ms | 1.5× slower |
| Group 40,000 rows | 6.5 ms | 8.0 ms | 1.2× faster |
| Best 10 of 40,000 | 3.2 ms | 1.5 ms | 2.2× slower |
| Sort 40,000 rows | 17.6 ms | 13.6 ms | 1.3× slower |
| Join four tables, a few rows | 121 µs | 22 µs | 5.6× slower |
| Join five tables and group | 4.1 ms | 3.7 ms | 1.1× slower |
| Join without an index | 511 µs | 205 µs | 2.5× slower |
| Correlated subquery | 1.8 ms | 1469.5 ms | 812.5× faster |
| NOT EXISTS | 2.8 ms | 4.7 ms | 1.7× faster |
| Count distinct | 776 µs | 400 µs | 1.9× slower |
| Distinct values, often repeated | 59 µs | 15 µs | 4.0× slower |
| Window over 8,000 rows | 2.9 ms | 5.9 ms | 2.1× faster |
| Recursive: all cities from Lisbon | 58 µs | 21 µs | 2.8× slower |
| Look up one row by key, prepared | 0.9 µs | 0.4 µs | 1.9× slower |
| Look up 13 rows by index, prepared | 3.9 µs | 1.8 µs | 2.2× slower |
| Join four tables, a few rows, prepared | 36 µs | 15 µs | 2.5× slower |
| Change 7,000 rows | 8.3 ms | 2.6 ms | 3.2× slower |
| Commit one row to disk | 53 µs | 69 µs | 1.3× faster |

Repeat it with `cargo run --release -p compare --example bench`.

## TPC-H

The 22 queries of the standard benchmark for analytical databases, on 100 MB of data: 600,000 order lines, 150,000 orders.

| Query | Rows | Quarry | SQLite | Quarry is |
| --- | ---: | ---: | ---: | ---: |
| 1. Pricing summary | 4 | 220.7 ms | 327.4 ms | 1.5× faster |
| 2. Minimum cost supplier | 44 | 3.4 ms | 12.7 ms | 3.8× faster |
| 3. Shipping priority | 10 | 68.4 ms | 86.9 ms | 1.3× faster |
| 4. Order priority checking | 5 | 31.7 ms | 25.9 ms | 1.2× slower |
| 5. Local supplier volume | 5 | 34.3 ms | 263.5 ms | 7.7× faster |
| 6. Forecasting revenue change | 1 | 78.1 ms | 54.0 ms | 1.4× slower |
| 7. Volume shipping | 4 | 46.1 ms | 1041.7 ms | 22.6× faster |
| 8. National market share | 2 | 19.0 ms | 11.7 ms | 1.6× slower |
| 9. Product type profit | 175 | 121.4 ms | 191.3 ms | 1.6× faster |
| 10. Returned items | 20 | 56.3 ms | 109.0 ms | 1.9× faster |
| 11. Important stock | 22 | 6.2 ms | 3.9 ms | 1.6× slower |
| 12. Shipping modes | 2 | 104.7 ms | 94.0 ms | 1.1× slower |
| 13. Customer distribution | 37 | 155.8 ms | 97.4 ms | 1.6× slower |
| 14. Promotion effect | 1 | 60.9 ms | 717.1 ms | 11.8× faster |
| 15. Top supplier | 1 | 176.9 ms | 517.6 ms | 2.9× faster |
| 16. Parts and suppliers | 2762 | 11.5 ms | 9.3 ms | 1.2× slower |
| 17. Small quantity orders | 1 | 1.9 ms | 3.9 ms | 2.0× faster |
| 18. Large volume customers | 5 | 97.5 ms | 54.1 ms | 1.8× slower |
| 19. Discounted revenue | 1 | 7.2 ms | 2.3 ms | 3.1× slower |
| 20. Potential part promotion | 9 | 7.6 ms | 6.0 ms | 1.3× slower |
| 21. Suppliers who kept orders waiting | 47 | 85.0 ms | 50.3 ms | 1.7× slower |
| 22. Global sales opportunity | 7 | 7.5 ms | 3.9 ms | 1.9× slower |

On average (geometric mean) Quarry is 1.38 times as fast.

Repeat it with `cargo run --release -p compare --example tpch -- 0.1`.

## As a server, next to PostgreSQL

`pgbench` with prepared statements, on 500,000 accounts in a file, in transactions per second. PostgreSQL 16 has its default settings, and both wait for the disk at every commit. Each number is the mean of two runs.

| Work | Clients | Quarry | PostgreSQL | Quarry is |
| --- | ---: | ---: | ---: | ---: |
| Look up one row by key | 1 | 25,700 | 22,300 | 1.2× faster |
| Look up one row by key | 4 | 73,800 | 66,800 | 1.1× faster |
| Look up one row by key | 16 | 138,300 | 119,000 | 1.2× faster |
| Change one row | 1 | 7,100 | 8,600 | 1.2× slower |
| Change one row | 4 | 14,000 | 19,700 | 1.4× slower |
| Change one row | 16 | 18,400 | 39,600 | 2.2× slower |
| A payment: 3 changes, 1 lookup, 1 new row | 1 | 2,400 | 2,500 | 1.0× slower |
| A payment: 3 changes, 1 lookup, 1 new row | 4 | 3,400 | 8,300 | 2.4× slower |
| A payment: 3 changes, 1 lookup, 1 new row | 16 | 3,400 | 10,600 | 3.1× slower |

The scripts are in [`crates/server/bench`](../crates/server/bench). Run one with `pgbench -h 127.0.0.1 -p 5433 -n -M prepared -c 4 -f lookup.sql`.

## How to read it

**SQLite is better at small things.** It has had 25 years of care for exactly this. Quarry plans each query from scratch with a costly search, which is most of the time in the join of four tables with a few rows. SQLite also reads values straight from the page, while Quarry makes a row first, unless a simple condition has already ruled the row out.

**Quarry is better where the plan matters.** The correlated subquery is the clearest case. SQLite runs the inner query for each of 8,000 trips. Quarry turns it into [one join](decisions/0005-subqueries.md). This is a matter of method, not of speed: with an index on the train, SQLite's way would be far less slow.

**Only one can write at a time.** Four clients that change one row each get twice as much done as one, since their commits share a sync. Sixteen add little, because each change still waits for the one before it. In a payment, the client that is writing keeps the others waiting while it talks to the server six times. PostgreSQL lets writers work side by side, [at a price](decisions/0002-page-versions.md).

**Commits pay for whole pages.** The [log](decisions/0001-write-ahead-log.md) syncs once per commit, as SQLite's does, and writes every changed page in full. It is a little faster here, because the file already has room for the next commit.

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
| Write over the old log instead of cutting it, and let it grow in steps | One commit: 163 µs to 53 µs |
| Keep the plans of prepared changes too | A payment in memory: 56 µs to 28 µs |
| XXH64 for the checksums instead of a CRC-32 from tables, and page 0 in the log only if it changed | A payment in memory: 28 µs to 14 µs, 16 clients that write: 1.7 times as many commits |
| Share a sync between commits | Four clients that write: 1.7 times as many commits as one |

## What would help most

1. Passing rows on in batches.
2. Planning small queries with less memory traffic: nearly half of that time goes to the allocator.
3. Finding the plan of a query by its text, for programs that do not prepare.
