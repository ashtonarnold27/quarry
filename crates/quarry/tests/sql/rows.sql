-- Rows of values.
CREATE TABLE days (year INTEGER, month INTEGER, sales INTEGER, PRIMARY KEY (year, month));
INSERT INTO days SELECT 2020 + x / 12, x % 12 + 1, x * 10 FROM generate_series(0, 59) AS s(x);
CREATE INDEX days_down ON days (sales DESC, year);
ANALYZE;
----
Created table days
60 rows changed
Created index days_down
Analyzed 1 table

SELECT year, month FROM days WHERE (year, month) > (2021, 11) ORDER BY year, month LIMIT 3;
EXPLAIN SELECT year, month FROM days WHERE (year, month) > (2021, 11) ORDER BY year, month LIMIT 3;
SELECT count(*) FROM days WHERE (year, month) BETWEEN (2020, 11) AND (2021, 2);
SELECT sales FROM days WHERE (year, month) IN ((2020, 1), (2024, 12), (2030, 1)) ORDER BY sales;
SELECT count(*) FROM days WHERE (year, month) IN (SELECT 2020, month FROM days WHERE month > 9);
SELECT (1, NULL) = (2, 3) AS a, (1, NULL) = (1, 3) AS b, (1, NULL) < (2, 3) AS c, (1, 2) <= (1, 2) AS d;
----
year | month
2021 | 12
2022 | 1
2022 | 2
plan
Limit 3  (cost 1.6, about 3 rows)
  -> Index Only Lookup days using days_pkey: year >= 2021  (cost 2.1, about 29 rows)
     filter: (year > 2021 OR year = 2021 AND month > 11)
count
4
sales
0
590
count
3
a | b | c | d
false | NULL | true | true

EXPLAIN SELECT year FROM days WHERE sales >= 100 ORDER BY sales DESC, year LIMIT 2;
EXPLAIN SELECT year FROM days WHERE sales < 100 ORDER BY sales, year DESC LIMIT 2;
SELECT sales, year FROM days WHERE sales < 100 ORDER BY sales, year DESC LIMIT 2;
SELECT max(sales), min(sales) FROM days;
SELECT columns FROM quarry_indexes WHERE name = 'days_down';
----
plan
Limit 2  (cost 1.5, about 2 rows)
  -> Index Only Lookup days using days_down: sales >= 100  (cost 2.0, about 49 rows)
plan
Limit 2  (cost 1.5, about 2 rows)
  -> Index Only Lookup days using days_down backwards: sales < 100  (cost 1.6, about 11 rows)
sales | year
0 | 2020
10 | 2020
max | min
590 | 0
columns
sales DESC, year

SELECT (1, 2);
----
error: Type error: a row of values can only be compared
hint: as in (a, b) < (1, 2) or (a, b) IN ((1, 2), (3, 4))

SELECT (1, 2) = 3;
----
error: Type error: a row of values compares only with another one

SELECT (1, 2) = (1, 2, 3);
----
error: Type error: 2 values against 3

SELECT (1, 2) IN (SELECT 1, NULL) AS a, (1, 2) IN (SELECT 2, NULL) AS b, (1, 2) NOT IN (SELECT 1, 2) AS c;
EXPLAIN SELECT 1 FROM days WHERE (year, month) IN (SELECT sales, year FROM days);
----
a | b | c
NULL | false | false
plan
Project 1  (cost 4.8, about 25 rows)
  -> Index Join (Semi) days using days_down: sales = days.year AND year = days.month (Index Only Lookup)  (cost 4.7, about 25 rows)
    -> Table Scan days  (cost 1.6, about 60 rows)

SELECT 1 WHERE (1, 2) IN (SELECT 1);
----
error: Name error: "(row)" has 1 columns, but 2 names

-- Limits on the length of a text, more than one check, and lists without values.
CREATE TABLE codes (code VARCHAR(3) NOT NULL CHECK (code <> 'no'), note VARCHAR);
INSERT INTO codes VALUES ('abc', 'as long as you like');
SELECT 1 IN () AS a, NULL NOT IN () AS b, max(ALL code) AS c, nullif(7, 2.5) / 2 AS d FROM codes;
----
Created table codes
1 row changed
a | b | c | d
false | true | abc | 3

INSERT INTO codes VALUES ('abcd', NULL);
----
error: Constraint failed: a row of codes does not satisfy CHECK (length(code) <= 3 AND code <> 'no')

INSERT INTO codes VALUES ('no', NULL);
----
error: Constraint failed: a row of codes does not satisfy CHECK (length(code) <= 3 AND code <> 'no')

SELECT CAST('abcd' AS VARCHAR(2));
----
error: Not supported: a conversion does not shorten texts
hint: use substr(text, 1, 20)
