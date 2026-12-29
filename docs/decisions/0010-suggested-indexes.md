# 10. Indexes that do not exist

**Problem.** The playground shows why a query is slow, but not what to do about it. Most of the time the answer is an index, and which one is not obvious: the columns, their order, and whether to add more so that the table is not needed.

**Decision.** Ask the planner. `SUGGEST INDEXES FOR SELECT …` shows it indexes that do not exist, with the height and the number of pages that they would have, and lets it plan the query again. An index that it would use, and that makes the plan clearly cheaper, is suggested.

1. The rewritten query tells which columns of each table are compared, sorted by, grouped by or read. A subquery that became a join counts as a join.
2. From these come the keys to try: columns compared for being equal first, then one with a range or an order, and once more with everything else that the query reads.
3. Each key becomes an imagined index in a copy of the catalog, and the query is planned with it. A smaller index wins over one that saves only a little more.
4. The best one stays, and the search starts again, up to three times. That finds a second index that helps once the first one is there.

**Why this way.** The planner is the only one who knows what it would do. Rules such as "index what is in the `WHERE`" suggest indexes that are never used, because most rows match, or because another order avoids a sort. Nothing is built, so an answer takes about as long as planning the query a few dozen times: milliseconds, however large the table is. The idea is from [Microsoft's AutoAdmin](https://dl.acm.org/doi/10.1145/276305.276337), and [HypoPG](https://hypopg.readthedocs.io) does the same for PostgreSQL.

**How it is checked.** [A test](../../crates/compare/tests/suggest.rs) builds every index that is suggested for the sample queries and for TPC-H. The planner must then use it, at a cost close to what was promised.

**Cost.** It looks at one query at a time. An index also makes every change of the table a little slower, and only someone who knows the whole workload can weigh that. The suggestion says how much room the index takes and leaves the choice to you. It does not think of indexes on expressions or with a `WHERE`.
