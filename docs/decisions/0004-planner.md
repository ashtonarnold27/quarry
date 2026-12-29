# 4. Weighing plans

**Problem.** Joining five tables can take a millisecond or an hour. It depends on the order and on the method, and the text of the query says nothing about either.

**Options.**

- *Follow the query's own order*, with some rules of thumb. Fast to plan, and at the mercy of whoever writes the query.
- *Cascades*: rules and costs in one large search, as in SQL Server. Powerful, and a project of its own.
- *Dynamic programming over sets of tables*, as in System R.

**Decision.** Rewrite rules first, for changes that nearly always help, then dynamic programming for the order of joins. The best plan for a set of tables is built from the best plans for its parts, so no part is planned twice.

**Useful orders.** The cheapest plan for a part is not always the right one to keep. A dearer one whose rows come sorted may save a sort, or allow a merge join, further up. So for each set the planner keeps the cheapest plan for each order that something above could use.

**Guesses about rows.** `ANALYZE` reads a table once and feeds two sketches of fixed size: a random sample for common values and a histogram, and a HyperLogLog for the number of distinct values, which a sample cannot tell. Without statistics the planner falls back on fixed guesses.

**Where it goes wrong.** Conditions are taken to be independent. "City is Vienna and country is Austria" is therefore thought to be rarer than it is. The playground marks operators whose guess was far off, because that is where bad plans come from.

**Repeats in an index.** For `DISTINCT` and `count(DISTINCT x)` it does not matter how often a row comes. An index holds equal values next to each other, so the planner tells the scan that it may leave out repeats. The scan compares the bytes of each key with the last one and makes no row for a repeat. After 16 repeats in a row it goes down the tree to the next value instead, which costs about as much as 16 steps. That bounds the loss: a wrong guess about the number of values cannot cost more than twice the better way.

**Prepared queries.** For a lookup of one row, planning takes ten times as long as running. A prepared query keeps its plan, in which `$1` stays open. The plan then cannot use the value: it does not know whether `class = $1` asks for a common class or a rare one, and takes the average. PostgreSQL plans the first five runs with their values and then compares. Quarry keeps the simpler rule, because a program can always leave the value in the text. The plan is dropped when the schema, the statistics or the types of the values change, and never made where the value shapes it, as in `LIMIT $1`.

**Cost.** The number of sets doubles with each table. Beyond eight tables the planner adds one table at a time instead of joining any two sets, and beyond twelve it builds the order greedily.
