# 5. Subqueries as joins

**Problem.** This asks for trips that were four times as late as is usual for their train:

```sql
SELECT count(*) FROM trips t
WHERE t.delay > (SELECT 4 * avg(u.delay) FROM trips u WHERE u.train = t.train);
```

Read literally, the inner query runs once for each of 8,000 trips and reads the table each time.

**Decision.** Rewrite it, where that is safe, into

```sql
SELECT count(*) FROM trips t
LEFT JOIN (SELECT train, avg(delay) AS a FROM trips GROUP BY train) u ON u.train = t.train
WHERE t.delay > 4 * u.a;
```

`EXISTS` and `IN` become semi joins, and `NOT EXISTS` becomes an anti join.

**The traps.** Most of the work is in knowing when *not* to do it, or what else to do:

- `count(*)` of nothing is 0, but the outer join gives `NULL`. The rewrite has to put the 0 back.
- `NOT IN` is not `NOT EXISTS`: one `NULL` in the subquery makes the condition unknown for every row that has no match.
- A subquery that gives two rows is an error. A join would quietly double the outer row.
- With an index and few outer rows, running the subquery for each row is faster.

Because of the last one the planner builds both versions and compares their costs. The subquery that stays gets a cache, so equal parameters are computed once.

**How we know it is right.** The [random tests](../testing.md) run each query with and without this rule and compare both with SQLite.
