# 7. SQLite as the judge

**Problem.** Who says that an answer is right? Tests written by the author of the engine share the author's blind spots.

**Decision.** SQLite is the judge, on random input. It is the most widely tested database there is, it runs inside the test process, and it speaks nearly the same language.

"Nearly" takes some care. The generator only writes queries with one right answer in both dialects:

- `LIMIT` comes only with an order that has no ties.
- Integer division, dates and text comparison are kept to where both agree.
- Numbers are such that a sum does not depend on the order of its rows.
- For changes, it counts whether both succeed or both fail, not how the error reads.

**One query, twelve planners.** Every query also runs with single planner abilities switched off. A database has many ways to compute the same thing, and each one is a test of the others.

**Cost.** What SQLite cannot judge needs other tests: strict types, snapshots, and crashes. Those are [written by hand](../testing.md). For types and functions that SQLite does not have, [PostgreSQL is the judge](../testing.md#random-work-against-postgresql) in the same way.
