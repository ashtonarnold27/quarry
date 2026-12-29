# Architecture

```mermaid
flowchart TD
  sql[SQL text] --> parser[Lexer and parser]
  parser -->|syntax tree| binder[Binder]
  binder -->|logical plan| rules[Rewrite rules]
  rules -->|better logical plan| planner[Planner]
  planner -->|physical plan| exec[Executor]
  exec -->|rows| result[Result]
  catalog[(Catalog and statistics)] --> binder
  catalog --> planner
  exec <--> tree[B+trees]
  tree <--> txn[Transaction]
  txn <--> pager[Pager and cache]
  pager <--> wal[Write-ahead log]
  pager <--> file[Database file]
```

Each layer knows only the one below it. The code is in [`crates/quarry/src`](../crates/quarry/src).

## From text to a plan

**The parser** ([`sql`](../crates/quarry/src/sql)) is written by hand: recursive descent for statements, precedence climbing for expressions. Every node remembers where it is in the text, so an error can point at the exact word. The syntax tree can also be written back as SQL, which is how the catalog stores tables and views.

**The binder** ([`plan/bind.rs`](../crates/quarry/src/plan/bind.rs)) looks up every name and checks every type. Its output is a logical plan, which says *what* to compute. Each column gets an id that is unique in the whole query. Parts of a plan can then move around without any expression changing its meaning. The binder also takes apart what is only another way to say something: `ROLLUP` becomes a join with a short list of numbers, one for each set, and one ordinary grouping by the columns and the number.

**The rewrite rules** ([`plan/rules.rs`](../crates/quarry/src/plan/rules.rs)) turn the plan into an equivalent one with less work:

1. *Simplify* computes constants and drops conditions that cannot matter.
2. *Decorrelate* turns subqueries into joins.
3. *Push down* moves conditions next to the tables they are about, and turns outer joins into inner ones where a later condition makes that safe.
4. *Infer* derives new conditions: from `a = b` and `b = 5` follows `a = 5`, and from `(a = 1 AND b = 2) OR (a = 3 AND b = 4)` follows `a IN (1, 3)`.
5. *Prune* reads only the columns that are needed.

**The planner** ([`plan/physical.rs`](../crates/quarry/src/plan/physical.rs)) decides *how* to do it. It orders joins by dynamic programming over sets of tables, as [System R](https://dl.acm.org/doi/10.1145/582095.582099) did. For each set it keeps the cheapest plan, and also dearer plans whose rows come in a useful order, since they may save a sort. Costs come from statistics that `ANALYZE` collects: the most common values, a histogram, and the number of distinct values from a HyperLogLog sketch. The same planner also [suggests indexes](decisions/0010-suggested-indexes.md), by planning a query as if they existed.

**Plans are kept.** A connection remembers the plans of its last 100 statements, with parameters in place of the values in their conditions ([`again.rs`](../crates/quarry/src/again.rs)). The next statement of the same shape skips all the steps above, if [the plan is good for any value](decisions/0012-plans-that-come-back.md).

## From a plan to rows

**The executor** ([`exec`](../crates/quarry/src/exec)) is a tree of operators. Each hands out one row when asked and asks its inputs only when it must, so a `LIMIT` stops all work below it. Sorts, hash tables and windows are the only operators that hold many rows. An operator can be wrapped in a probe that counts rows, time and pages. Without a request for measurements there is no probe, and so no cost.

A hash join also leaves a *sieve* for the scan of its other side: the keys that it holds, as a range and a bitmap. The scan checks it on the bytes of a record and never makes the rows that the join would throw away.

**Changes** ([`change.rs`](../crates/quarry/src/change.rs)) keep tables and indexes in step and check constraints at the end of each statement. `UPDATE t SET id = id + 1` works, although ids clash on the way.

## Where rows live

**B+trees** ([`storage/btree.rs`](../crates/quarry/src/storage/btree.rs)) hold everything: tables, indexes and the catalog itself. A table maps row ids to records. An index maps its columns and the row id to nothing. Keys are encoded so that comparing bytes gives the same order as comparing values, so the tree needs no knowledge of types.

**A transaction** ([`storage/txn.rs`](../crates/quarry/src/storage/txn.rs)) sees the pages as of one commit, plus its own changes, which it keeps in memory.

**The pager** ([`storage/pager.rs`](../crates/quarry/src/storage/pager.rs)) finds the right version of a page in the cache, the log or the database file.

**The write-ahead log** ([`storage/wal.rs`](../crates/quarry/src/storage/wal.rs)) is where a commit goes. The database file changes only in a checkpoint, once the log has grown long and nobody reads an old version.

**`VACUUM`** ([`vacuum.rs`](../crates/quarry/src/vacuum.rs)) moves pages from the end of the file into the gaps that deleted rows left. It is an ordinary transaction: the moved pages go through the log like any other change, so a power cut in the middle leaves the file as it was or done. The next checkpoint cuts the file.

## A commit, step by step

1. The transaction hands its changed pages to the pager.
2. The log appends them. The last one carries a mark that says "commit". Each checksum continues from the one before.
3. New transactions see the new versions, and the next writer can start. Older ones go on reading the old ones.
4. The log is synced, together with other commits that have joined it meanwhile. Only now is the commit reported, to whoever made it and to whoever read it.

After a crash, recovery follows the chain of checksums from the start of the log. The last mark that it can reach is the last commit. Everything after that is cut off.

## Around the engine

**The server** ([`crates/server`](../crates/server/src)) speaks the [PostgreSQL protocol](decisions/0009-postgresql-protocol.md). `wire.rs` reads and writes messages, `types.rs` translates values, `session.rs` does what a client asks, and `courtesy.rs` answers questions that only PostgreSQL would know.

**CSV files** ([`crates/csv`](../crates/csv/src)) are read in one pass that finds the delimiter, the header and the types, and a second one that inserts the rows.

## The playground

The engine runs in a Web Worker, so a slow query never freezes the page. Each call gives one JSON document. Its shape is in [`web/src/engine/types.ts`](../web/src/engine/types.ts). A run can record its events (this operator read that page, passed on that row), which is what the replay shows. The recording stops after 4,000 events, and the query goes on.
