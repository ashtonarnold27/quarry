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

**Cost.** The number of sets doubles with each table. Beyond eight tables the planner adds one table at a time instead of joining any two sets, and beyond twelve it builds the order greedily.
