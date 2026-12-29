-- Indexes on expressions.
CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT, born DATE, a INTEGER, b INTEGER);
INSERT INTO people SELECT x, 'Name' || x, DATE '1950-01-01' + x * 30, x % 10, x % 3 FROM generate_series(1, 500) AS s(x);
CREATE UNIQUE INDEX people_name ON people (lower(name));
CREATE INDEX people_year ON people (year(born), a);
CREATE INDEX people_sum ON people ((a + b)) ;
CREATE INDEX people_known ON people (coalesce(a, 5)) WHERE a > 3;
ANALYZE;
SELECT name, columns, condition FROM quarry_indexes;
----
Created table people
500 rows changed
Created index people_name
Created index people_year
Created index people_sum
Created index people_known
Analyzed 1 table
name | columns | condition
people_name | lower(name) | NULL
people_year | year(born), a | NULL
people_sum | a + b | NULL
people_known | coalesce(a, 5) | a > 3

EXPLAIN SELECT id FROM people WHERE lower(name) = 'name77';
SELECT id FROM people WHERE lower(name) = 'name77';
EXPLAIN SELECT year(born), count(*) FROM people GROUP BY year(born);
EXPLAIN SELECT name FROM people ORDER BY lower(name) DESC LIMIT 2;
SELECT name FROM people ORDER BY lower(name) DESC LIMIT 2;
EXPLAIN SELECT x.id FROM people x JOIN people y ON lower(x.name) = lower(y.name || '0') WHERE y.id = 5;
-- Missing rows have no year, but they do have coalesce(a, 5).
SELECT count(*) FROM people x LEFT JOIN people y ON y.id = x.id + 490 WHERE coalesce(y.a, 5) = 5;
----
plan
Index Only Lookup people using people_name: lower(name) = 'name77'  (cost 1.5, about 1 rows)
id
77
plan
Sorted Aggregate by year(born): count(*)  (cost 12.0, about 42 rows)
  -> Index Only Scan people using people_year  (cost 9.0, about 500 rows)
plan
Limit 2  (cost 1.1, about 2 rows)
  -> Project name, lower(name)  (cost 34.1, about 500 rows)
    -> Index Scan people using people_name backwards  (cost 31.6, about 500 rows)
name
Name99
Name98
plan
Index Join people AS x using people_name: lower(name) = lower(y.name || '0') (Index Only Lookup)  (cost 3.1, about 2 rows)
  -> Primary Key Lookup people AS y: id = 5  (cost 1.6, about 1 rows)
count
491

INSERT INTO people (name) VALUES ('NAME77');
----
error: Constraint failed: people.lower(name) must be unique, and 'name77' exists

UPDATE people SET name = 'Name78' WHERE id = 77;
----
error: Constraint failed: people.lower(name) must be unique, and 'name78' exists

UPDATE people SET name = 'Other' WHERE lower(name) = 'name77';
SELECT id FROM people WHERE lower(name) = 'other';
----
1 row changed
id
77

ALTER TABLE people RENAME COLUMN born TO birth;
----
Renamed column born to birth

ALTER TABLE people DROP COLUMN name;
----
error: Constraint failed: index people_name uses name
hint: DROP INDEX people_name first

DROP INDEX people_name;
ALTER TABLE people DROP COLUMN name;
EXPLAIN SELECT id FROM people WHERE year(birth) = 1960 AND a = 3;
SELECT id FROM people WHERE year(birth) = 1960 AND a = 3;
----
Dropped index people_name
Dropped column name of people
plan
Index Only Lookup people using people_year: year(birth) = 1960 AND a = 3  (cost 1.5, about 1 rows)
id
123
133

CREATE INDEX wrong ON people (random());
----
error: Not supported: an index can only look at the row itself

CREATE INDEX wrong ON people ((1 + 1));
----
error: Type error: 1 + 1 is the same for every row

CREATE INDEX wrong ON people ((a / b));
----
error: Runtime error: division by zero

CREATE INDEX wrong ON people ((a / b)) WHERE b <> 0;
----
error: Not supported: a / b can fail for a row that is not in the index
hint: leave out the WHERE, or index a column

CREATE INDEX wrong ON people (year(birth), year(birth));
----
error: Name error: column year(birth) is named twice
