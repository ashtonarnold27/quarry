# The SQL it speaks

The dialect follows PostgreSQL where the two could differ. Types are strict: `1 + 'a'` is an error.

## Types

`INTEGER` (64 bits), `REAL`, `TEXT`, `BOOLEAN` and `DATE`. Adding a number to a date moves it by that many days.

## Queries

- `WITH` and `WITH RECURSIVE`
- `INNER`, `LEFT`, `RIGHT`, `FULL` and `CROSS JOIN`, with `ON`, `USING` or `NATURAL`
- Subqueries anywhere: as a value, in `FROM`, with `IN`, `EXISTS` and correlated
- `LATERAL` subqueries, which see the tables before them
- `GROUP BY`, also with `ROLLUP`, `CUBE`, `GROUPING SETS` and `grouping()`
- `HAVING`, `DISTINCT`, `FILTER (WHERE …)`, `count(DISTINCT …)`
- Window functions with `PARTITION BY`, `ORDER BY` and frames
- `UNION [ALL]`, `INTERSECT`, `EXCEPT`, `VALUES`, `generate_series`
- `ORDER BY … NULLS FIRST`, `LIMIT`, `OFFSET`
- `CASE`, `CAST` and `::`, `LIKE`, `BETWEEN`, `IS DISTINCT FROM`
- `EXPLAIN` and `EXPLAIN ANALYZE`

Aggregates: `count`, `sum`, `avg`, `min`, `max`, `string_agg`, `bool_and`, `bool_or`. Window functions add `row_number`, `rank`, `dense_rank`, `ntile`, `lag`, `lead`, `first_value` and `last_value`.

## Changes

- `INSERT` with `VALUES` or a query, `ON CONFLICT … DO NOTHING` or `DO UPDATE`
- `UPDATE … FROM`, `DELETE … USING`, and `RETURNING` on all three
- `BEGIN [IMMEDIATE]`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `ROLLBACK TO`, `RELEASE`

## Tables

- `CREATE TABLE`, also `AS` a query, `CREATE [UNIQUE] INDEX`, `CREATE VIEW`, and `DROP` for each
- `CREATE INDEX … WHERE` for an index that holds only some rows
- `CREATE INDEX … (lower(name))` for an index on an expression, which can also be `UNIQUE`
- `ALTER TABLE` to add or drop a column, or rename a column or the table
- `PRIMARY KEY`, `UNIQUE`, `NOT NULL`, `CHECK`, `DEFAULT`, and `REFERENCES` with `ON DELETE CASCADE`, `SET NULL` or `RESTRICT`
- `ANALYZE` collects statistics for the planner
- `VACUUM` gives unused space back to the disk

The tables `quarry_tables`, `quarry_columns` and `quarry_indexes` describe the database.

## CSV files

`.import FILE [TABLE]` in the shell and the Database menu of the playground turn a CSV file into a table. The delimiter (comma, semicolon, tab or bar), the header and a type for each column are found by looking at the data. A column stays `TEXT` if any of its values would change as a number, such as the postcode `01067`. An `id` that is unique becomes the primary key.

`.export FILE QUERY` writes the result of a query to a CSV file.

## Through the PostgreSQL protocol

`quarry serve FILE` lets PostgreSQL clients use a database. `BEGIN` and `START TRANSACTION` accept isolation levels and `READ ONLY`, which change nothing: every transaction is serializable. `SET` is accepted and ignored. `COPY`, cursors made with `DECLARE`, and the tables of `pg_catalog` are not there.

## Not there

Triggers, row values such as `(a, b) = (1, 2)`, and indexes in descending order. An index can be read in both directions, so the last one only matters for mixed orders. A database file belongs to one process at a time.
