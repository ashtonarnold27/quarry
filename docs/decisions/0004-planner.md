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

**Sieves.** In `lineitem JOIN part ON … WHERE part.name LIKE '%green%'` a plain scan of `lineitem` would make millions of rows, and the join throws most of them away. The side that is read first already knows which keys can match. So the join hands these keys to the scan of the other side, and the scan drops rows before it makes them. Sieves are added once the best plan is known. They make it faster, but do not yet sway the choice.

**Changing the plan while it runs.** Statistics can be wrong by a factor of a hundred, and then a full scan is chosen where a few lookups would do. With a sieve the scan knows the truth before it starts: these are the keys that can match. If there are few of them and the column has an index, the scan looks them up instead. The planner has worked out beforehand from how many keys on the scan is cheaper. The profile shows that a scan jumped.

**Rows that lie in order.** Fetching a thousand rows through an index costs a thousand reads if they are spread over the table, and a few dozen if they lie together, as orders do by date. `ANALYZE` therefore measures how well the order of a column agrees with the order of the rows, and the cost of an index scan follows from it.

**Conditions that follow.** `(a = 1 AND b = 2) OR (a = 3 AND b = 4)` cannot use an index, but `a IN (1, 3)` follows from it, and that can. The planner adds such a condition to the scan and keeps the original above.

**Partial indexes.** An index with `WHERE delay > 60` may answer a query only if every row that the query wants is in it. So the planner looks for a proof: each part of the index's condition must follow from some condition of the query. `delay > 90` and `delay = 75` prove it, and so does `delay BETWEEN 70 AND 80`. If there is no proof the index is not used, even where a person could see that it would do. The random tests check this well: with the proof broken on purpose, 69 of 200 seeds fail.

**Indexes on expressions.** `CREATE INDEX … ON people (lower(name))` gives the table a hidden column that is computed and not stored. One rule looks for the same expression in a query and puts that column in its place. Nothing else in the planner had to learn about it: lookups, sorted reads, joins, groups and statistics all work as for any other column. There is one trap. In a left join the columns of a missing row are `NULL`, but `coalesce(name, 'x')` of a missing name is not. So such an expression stays as written above the join.

**`LATERAL`.** Read literally, it runs a subquery once per row. The same rules that turn a correlated subquery into a join are tried first, and what remains, mostly a `LIMIT` inside, does run once per row. With an index that is the best plan there is for "the two latest orders of each customer".

**Prepared queries.** For a lookup of one row, planning takes ten times as long as running. A prepared query keeps its plan, in which `$1` stays open. The plan then cannot use the value: it does not know whether `class = $1` asks for a common class or a rare one, and takes the average. PostgreSQL plans the first five runs with their values and then compares. Quarry keeps the simpler rule, because a program can always leave the value in the text. The plan is dropped when the schema, the statistics or the types of the values change, and never made where the value shapes it, as in `LIMIT $1`.

**Cost.** The number of sets doubles with each table. Beyond eight tables the planner adds one table at a time instead of joining any two sets, and beyond twelve it builds the order greedily.
