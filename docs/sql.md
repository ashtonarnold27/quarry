# The SQL it speaks

The dialect follows PostgreSQL where the two could differ. Types are strict: `1 + 'a'` is an error.

## Types

`INTEGER` (64 bits), `REAL`, `TEXT`, `BOOLEAN` and `DATE`. Adding a number to a date moves it by that many days.

## Queries

- `WITH` and `WITH RECURSIVE`
- `INNER`, `LEFT`, `RIGHT`, `FULL` and `CROSS JOIN`, with `ON` or `USING`
- Subqueries anywhere: as a value, in `FROM`, with `IN`, `EXISTS` and correlated
- `GROUP BY`, `HAVING`, `DISTINCT`, `FILTER (WHERE …)`, `count(DISTINCT …)`
- Window functions with `PARTITION BY`, `ORDER BY` and frames
- `UNION [ALL]`, `INTERSECT`, `EXCEPT`, `VALUES`, `generate_series`
- `ORDER BY … NULLS FIRST`, `LIMIT`, `OFFSET`
- `CASE`, `CAST` and `::`, `LIKE`, `BETWEEN`, `IS DISTINCT FROM`
- `EXPLAIN` and `EXPLAIN ANALYZE`

Aggregates: `count`, `sum`, `avg`, `min`, `max`, `string_agg`, `bool_and`, `bool_or`. Window functions add `row_number`, `rank`, `dense_rank`, `ntile`, `lag`, `lead`, `first_value` and `last_value`.

## Changes

- `INSERT` with `VALUES` or a query, `ON CONFLICT … DO NOTHING` or `DO UPDATE`
- `UPDATE`, `DELETE`, and `RETURNING` on all three
- `BEGIN [IMMEDIATE]`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `ROLLBACK TO`, `RELEASE`

## Tables

- `CREATE TABLE`, `CREATE [UNIQUE] INDEX`, `CREATE VIEW`, and `DROP` for each
- `ALTER TABLE` to add a column, or rename a column or the table
- `PRIMARY KEY`, `UNIQUE`, `NOT NULL`, `CHECK`, `DEFAULT`, and `REFERENCES` with `ON DELETE CASCADE`, `SET NULL` or `RESTRICT`
- `ANALYZE` collects statistics for the planner

The tables `quarry_tables`, `quarry_columns` and `quarry_indexes` describe the database.

## Not there

Triggers, `LATERAL`, `NATURAL JOIN`, row values such as `(a, b) = (1, 2)`, `UPDATE … FROM`, `DROP COLUMN`, partial, descending and expression indexes, `ROLLUP`, and a command that shrinks the file. A database file belongs to one process at a time.
