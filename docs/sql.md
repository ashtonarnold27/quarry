# The SQL it speaks

The dialect follows PostgreSQL where the two could differ. Types are strict: `1 + 'a'` is an error.

## Types

`INTEGER` (64 bits), `REAL`, `NUMERIC`, `TEXT`, `BOOLEAN`, `DATE`, `TIMESTAMP` and `INTERVAL`, and arrays of each. Adding a number to a date moves it by that many days.

`NUMERIC` is for money: its arithmetic is exact, so `0.1 + 0.2 = 0.3`. A number that is written with a point is one, as in PostgreSQL, while `1e-1` is a `REAL`. `NUMERIC(8, 2)` rounds what is stored to two decimal places and refuses more than eight digits. A number has up to 28 digits. A product or quotient that needs more loses digits after the point, and a whole part that does not fit is an error.

`TIMESTAMP` is a day with a time, down to a microsecond and without a time zone. `INTERVAL '1 month 2 days 03:30'` can be added to it, and the gap between two of them is one. A month after January 31 is the last day of February. `now()` and `current_date` give the time in UTC when the transaction began, and a column can have them as its `DEFAULT`. Parts come from `extract(hour FROM t)` or `hour(t)`, and `date_trunc` and `to_char` do what they do in PostgreSQL. `generate_series(start, stop, INTERVAL '1 day')` makes a calendar.

`TEXT[]` is an array of texts, written as `ARRAY['a', 'b']` or `'{a,b}'`. `tags[1]` is its first item and `tags[2:3]` a part of it. `||` joins arrays and items, `@>`, `<@` and `&&` compare arrays as sets, and `'a' = ANY (tags)` looks for an item. `unnest(tags)` makes a row of each item, in `FROM` (also `WITH ORDINALITY`) or in `SELECT`, and `array_agg` and `ARRAY(SELECT …)` make an array of rows. The functions are those of PostgreSQL, such as `cardinality`, `array_position`, `array_remove`, `array_to_string` and `string_to_array`. An array can be a key and have an index, but it cannot hold arrays.

## Queries

- `WITH` and `WITH RECURSIVE`
- `INNER`, `LEFT`, `RIGHT`, `FULL` and `CROSS JOIN`, with `ON`, `USING` or `NATURAL`
- Subqueries anywhere: as a value, in `FROM`, with `IN`, `EXISTS` and correlated
- `LATERAL` subqueries, which see the tables before them
- `GROUP BY`, also with `ROLLUP`, `CUBE`, `GROUPING SETS` and `grouping()`
- `HAVING`, `DISTINCT`, `DISTINCT ON (…)`, `FILTER (WHERE …)`, `count(DISTINCT …)`
- Window functions with `PARTITION BY`, `ORDER BY` and a `WINDOW` clause to name them. Frames count `ROWS`, `GROUPS` of equal rows, or a `RANGE` of values, such as `RANGE BETWEEN INTERVAL '7 days' PRECEDING AND CURRENT ROW`, and can `EXCLUDE` the row itself or its equals
- `UNION [ALL]`, `INTERSECT`, `EXCEPT`, `VALUES`, `generate_series`
- `ORDER BY … NULLS FIRST` or `LAST`, where `NULL` counts as the smallest value if nothing is said, as in SQLite, `LIMIT`, `OFFSET`, `FETCH FIRST n ROWS ONLY`
- `= ANY (SELECT …)`, `> ALL (SELECT …)` and the like
- `= ANY (array)`, `<> ALL (array)` and the like. A list of keys as a parameter, `id = ANY ($1)`, uses the index
- `CASE`, `CAST` and `::`, `LIKE … ESCAPE`, `BETWEEN`, `IS DISTINCT FROM`
- `~`, `~*`, `!~` and `!~*` for [regular expressions](decisions/0011-regular-expressions.md), and `regexp_replace`, `regexp_substr`, `regexp_count`, `regexp_instr` and `regexp_like`, with the syntax and the choices of PostgreSQL. `\1` inside a pattern and looking ahead or behind are not there.
- `EXPLAIN` and `EXPLAIN ANALYZE`
- `SUGGEST INDEXES FOR` a query, an update or a removal, which is [Quarry's own](decisions/0010-suggested-indexes.md)

Aggregates: `count`, `sum`, `avg`, `min`, `max`, `string_agg` and `array_agg` (also with an `ORDER BY` inside), `bool_and`, `bool_or`, `stddev`, `variance` and their `_samp` and `_pop` forms. `percentile_cont(0.5) WITHIN GROUP (ORDER BY price)` is a median, and `percentile_disc` and `mode` work in the same way. Window functions add `row_number`, `rank`, `dense_rank`, `percent_rank`, `cume_dist`, `ntile`, `lag`, `lead`, `first_value`, `last_value` and `nth_value`.

## Changes

- `INSERT` with `VALUES` or a query, `ON CONFLICT … DO NOTHING` or `DO UPDATE`
- `UPDATE … FROM`, `DELETE … USING`, and `RETURNING` on all of them
- `MERGE INTO t USING … ON … WHEN MATCHED [AND …] THEN UPDATE SET …`, `DELETE` or `DO NOTHING`, and `WHEN NOT MATCHED … THEN INSERT`
- `DEFAULT` for a value in `INSERT`, `UPDATE` and `MERGE`, and `INSERT … DEFAULT VALUES`
- `TRUNCATE`
- `BEGIN [IMMEDIATE]`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `ROLLBACK TO`, `RELEASE`

## Tables

- `CREATE TABLE`, also `AS` a query, `CREATE [UNIQUE] INDEX`, `CREATE VIEW`, and `DROP` for each
- `CREATE INDEX … WHERE` for an index that holds only some rows
- `CREATE INDEX … (lower(name))` for an index on an expression, which can also be `UNIQUE`
- `CREATE INDEX … (day DESC, name)` for mixed orders
- Rows of values: `(year, month) > (2024, 5)`, `(a, b) IN ((1, 2), (3, 4))`, `(a, b) IN (SELECT …)`
- `VARCHAR(20)`, which is a `TEXT` with a `CHECK` on its length
- `CREATE TRIGGER … AFTER INSERT OR UPDATE OF price ON tickets WHEN (…) BEGIN …; END`, which runs statements for each row that changes, with `OLD` and `NEW`. `RAISE(ABORT, 'message')` in one undoes the whole statement. In `psql`, write `\;` between the statements of a trigger.
- `ALTER TABLE` to add or drop a column, rename a column or the table, set or drop `NOT NULL` or a `DEFAULT`, or add a `CHECK` or `FOREIGN KEY`, which are checked against the rows that are there
- `GENERATED ALWAYS AS (price * count) STORED` for a column that is computed from the rest of its row, and which can have an index or a `CHECK`
- `SERIAL` and `GENERATED … AS IDENTITY` for an integer primary key
- `PRIMARY KEY`, `UNIQUE`, `NOT NULL`, `CHECK`, `DEFAULT`, and `REFERENCES` with `ON DELETE CASCADE`, `SET NULL` or `RESTRICT`
- `ANALYZE` collects statistics for the planner
- `VACUUM` gives unused space back to the disk

The tables `quarry_tables`, `quarry_columns`, `quarry_indexes` and `quarry_triggers` describe the database. So do `information_schema.tables`, `columns`, `table_constraints` and `key_column_usage`, and the tables of `pg_catalog` that `psql` reads.

## CSV files

`.import FILE [TABLE]` in the shell and the Database menu of the playground turn a CSV file into a table. The delimiter (comma, semicolon, tab or bar), the header and a type for each column are found by looking at the data. A column stays `TEXT` if any of its values would change as a number, such as the postcode `01067`. An `id` that is unique becomes the primary key.

`.export FILE QUERY` writes the result of a query to a CSV file.

## Through the PostgreSQL protocol

`quarry serve FILE` lets PostgreSQL clients use a database. `BEGIN` and `START TRANSACTION` accept isolation levels and `READ ONLY`, which change nothing: every transaction is serializable. `SET` is accepted and ignored. `\d` in `psql` lists and describes tables, views and indexes, and SQLAlchemy and pandas can create tables, fill them, read them, and find out how a table is made, with its keys and indexes. `COPY` fills a table or saves a query, in the formats `text`, `csv` and `binary`, so `\copy` in `psql` and the bulk loaders of drivers work. It adds all rows or none, and an error names the line and the column. Cursors made with `DECLARE` are not there.

## Not there

Time zones, stored functions and triggers that run `BEFORE` a change. A database file belongs to one process at a time.
