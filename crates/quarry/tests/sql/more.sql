CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, born INTEGER);
CREATE TABLE books (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors (id), title TEXT, year INTEGER, price REAL);
INSERT INTO authors VALUES (1, 'Ada', 1815), (2, 'Alan', 1912), (3, 'Grace', 1906), (4, 'Edsger', 1930);
INSERT INTO books VALUES (1, 1, 'Notes', 1843, 10), (2, 2, 'Numbers', 1936, 20), (3, 2, 'Machinery', 1950, 15), (4, 3, 'Compilers', 1952, 30), (5, NULL, 'Folk tales', 1800, 5);
----
Created table authors
Created table books
4 rows changed
5 rows changed

CREATE TABLE prices (id INTEGER PRIMARY KEY, price REAL, note TEXT);
INSERT INTO prices VALUES (2, 22, 'up'), (3, 15, 'same'), (4, 25, 'down'), (9, 1, 'none');
----
Created table prices
4 rows changed

SELECT * FROM books NATURAL JOIN prices;
----
id | author_id | title | year | price | note
3 | 2 | Machinery | 1950 | 15.0 | same

SELECT id, title, note FROM books NATURAL LEFT JOIN prices ORDER BY id;
----
id | title | note
1 | Notes | NULL
2 | Numbers | NULL
3 | Machinery | same
4 | Compilers | NULL
5 | Folk tales | NULL

SELECT id, title, note FROM (SELECT id, title FROM books) AS b NATURAL FULL JOIN prices ORDER BY id;
----
id | title | note
1 | Notes | NULL
2 | Numbers | up
3 | Machinery | same
4 | Compilers | down
5 | Folk tales | NULL
9 | NULL | none

SELECT name, note FROM authors AS a NATURAL JOIN (SELECT note FROM prices WHERE id = 9) AS p ORDER BY name;
----
name | note
Ada | none
Alan | none
Edsger | none
Grace | none

SELECT * FROM books NATURAL;
----
error: Syntax error: expected JOIN, found ';'

UPDATE books SET price = p.price FROM prices AS p WHERE p.id = books.id AND p.note <> 'same' RETURNING id, title, price;
----
id | title | price
2 | Numbers | 22.0
4 | Compilers | 25.0

UPDATE books AS b SET title = a.name || ': ' || b.title FROM authors a JOIN prices p ON p.id = a.id WHERE a.id = b.author_id;
----
3 rows changed

SELECT id, title FROM books;
----
id | title
1 | Notes
2 | Alan: Numbers
3 | Alan: Machinery
4 | Grace: Compilers
5 | Folk tales

EXPLAIN UPDATE books SET price = p.price FROM prices AS p WHERE p.id = books.id;
----
plan
Project rowid, books.id, books.author_id, books.title, books.year, books.price, p.price AS price  (cost 3.3, about 4 rows)
  -> Merge Join p.id = books.id  (cost 3.2, about 4 rows)
    -> Table Scan prices AS p  (cost 1.6, about 4 rows)
    -> Table Scan books  (cost 1.6, about 5 rows)

UPDATE books SET price = 1 FROM books WHERE true;
----
error: Name error: two tables in FROM are called books
hint: give one another name: books AS other

DELETE FROM prices USING books AS b, authors AS a WHERE prices.id = b.id AND b.author_id = a.id AND a.name = 'Alan' RETURNING id;
----
id
2
3

CREATE TABLE totals AS SELECT name, count(b.id) AS books, sum(price) AS total FROM authors AS a LEFT JOIN books AS b ON b.author_id = a.id GROUP BY a.id;
----
Created table totals with 4 rows

SELECT * FROM totals ORDER BY name;
----
name | books | total
Ada | 1 | 10.0
Alan | 2 | 37.0
Edsger | 0 | NULL
Grace | 1 | 25.0

SELECT sql FROM quarry_tables WHERE name = 'totals';
----
sql
CREATE TABLE totals (name TEXT, books INTEGER, total REAL)

CREATE TABLE IF NOT EXISTS totals AS SELECT 1 AS a;
----
Table totals exists already

CREATE TABLE twice AS SELECT 1 AS a, 2 AS a;
----
error: Name error: there are two columns named a

ALTER TABLE authors DROP COLUMN id;
----
error: Constraint failed: the primary key of authors uses id

ALTER TABLE authors DROP COLUMN name;
----
error: Constraint failed: a UNIQUE constraint of authors uses name

ALTER TABLE authors DROP COLUMN year;
----
error: Name error: table authors has no column year

CREATE INDEX books_by_year ON books (year, price);
----
Created index books_by_year

ALTER TABLE books DROP COLUMN year;
----
error: Constraint failed: index books_by_year uses year
hint: DROP INDEX books_by_year first

CREATE VIEW titles AS SELECT title FROM books;
----
Created view titles

ALTER TABLE books DROP COLUMN title;
----
error: Name error: view titles would stop working: there is no column title
hint: drop view titles first, and create it again after

ALTER TABLE books DROP COLUMN author_id;
----
Dropped column author_id of books

SELECT * FROM books WHERE year > 1900 ORDER BY year;
----
id | title | year | price
2 | Alan: Numbers | 1936 | 22.0
3 | Alan: Machinery | 1950 | 15.0
4 | Grace: Compilers | 1952 | 25.0

DROP TABLE authors;
----
Dropped table authors

ALTER TABLE totals DROP COLUMN total; ALTER TABLE totals DROP COLUMN name; ALTER TABLE totals DROP books;
----
error: Constraint failed: books is the only column of totals
hint: DROP TABLE removes all of it

CREATE TABLE checked (a INTEGER, b INTEGER CHECK (b > 0), c INTEGER CHECK (c > a));
ALTER TABLE checked DROP COLUMN b;
ALTER TABLE checked DROP COLUMN a;
----
error: Constraint failed: a CHECK of checked uses a

CREATE TABLE parent (k INTEGER, v INTEGER);
CREATE UNIQUE INDEX parent_k ON parent (k);
CREATE TABLE child (k INTEGER REFERENCES parent (k));
DROP INDEX parent_k;
----
error: Constraint failed: a foreign key of child needs index parent_k

CREATE TABLE tasks (id INTEGER PRIMARY KEY, owner TEXT, due DATE, done BOOLEAN NOT NULL DEFAULT false, size INTEGER);
INSERT INTO tasks SELECT n, 'u' || n % 50, date '2024-01-01' + n % 300, n % 20 <> 0, n % 100 FROM generate_series(1, 5000) AS n;
CREATE INDEX open_tasks ON tasks (due) WHERE NOT done;
CREATE INDEX big_tasks ON tasks (owner) WHERE tasks.size > 90;
ANALYZE;
----
Created table tasks
5000 rows changed
Created index open_tasks
Created index big_tasks
Analyzed 7 tables

EXPLAIN SELECT id, due FROM tasks WHERE NOT done ORDER BY due LIMIT 3;
----
plan
Limit 3  (cost 2.2, about 3 rows)
  -> Index Scan tasks using open_tasks  (cost 61.5, about 250 rows)

SELECT id, due FROM tasks WHERE NOT done ORDER BY due, id LIMIT 3;
----
id | due
300 | 2024-01-01
600 | 2024-01-01
900 | 2024-01-01

EXPLAIN SELECT id, due FROM tasks WHERE done ORDER BY due LIMIT 3;
----
plan
Top N first 3 by due  (cost 131.8, about 3 rows)
  -> Table Scan tasks  (cost 94.1, about 4756 rows)
     filter: done

EXPLAIN SELECT id FROM tasks WHERE owner = 'u7' AND size > 95;
----
plan
Index Lookup tasks using big_tasks: owner = 'u7'  (cost 13.9, about 5 rows)
   filter: size > 95

EXPLAIN SELECT id FROM tasks WHERE owner = 'u7' AND size > 50;
----
plan
Table Scan tasks  (cost 106.6, about 49 rows)
   filter: owner = 'u7' AND size > 50

ALTER TABLE tasks RENAME COLUMN size TO points; ALTER TABLE tasks RENAME TO chores;
SELECT name, table_name, columns, condition FROM quarry_indexes WHERE condition IS NOT NULL;
----
Renamed column size to points
Renamed table tasks to chores
name | table_name | columns | condition
open_tasks | chores | due | NOT done
big_tasks | chores | owner | chores.points > 90

UPDATE chores SET done = NOT done WHERE id <= 100;
SELECT count(*) FROM chores WHERE NOT done;
SELECT min(due) FROM chores WHERE NOT done;
----
100 rows changed
count
340
min
2024-01-01

ALTER TABLE chores DROP COLUMN points;
----
error: Constraint failed: index big_tasks uses points
hint: DROP INDEX big_tasks first

CREATE UNIQUE INDEX one_open ON chores (owner) WHERE id > 4990;
INSERT INTO chores VALUES (1, 'u7'), (6000, 'u7');
----
error: Type error: table chores expects 5 values here, not 2

INSERT INTO chores VALUES (6001, 'new', NULL, false, 1), (6002, 'new', NULL, false, 1);
----
error: Constraint failed: chores.owner must be unique, and 'new' exists

INSERT INTO chores (id, owner) VALUES (6001, 'new'), (6002, 'new') ON CONFLICT DO NOTHING;
----
1 row changed

INSERT INTO chores (id, owner) VALUES (6003, 'x') ON CONFLICT (owner) DO NOTHING;
----
error: Constraint failed: chores.owner is not a unique key

CREATE INDEX odd ON chores (owner) WHERE random() < 0.5;
----
error: Not supported: an index can only look at the row itself

CREATE INDEX odd ON chores (owner) WHERE owner;
----
error: Type error: a condition must be true or false, not TEXT

CREATE TABLE sales (region TEXT, product TEXT, year INTEGER, amount INTEGER);
INSERT INTO sales VALUES ('north', 'tea', 2023, 10), ('north', 'tea', 2024, 20), ('north', 'milk', 2024, 5), ('south', 'tea', 2023, 7), ('south', NULL, 2024, 3);
----
Created table sales
5 rows changed

SELECT region, product, sum(amount) AS total, grouping(region, product) AS level FROM sales GROUP BY ROLLUP (region, product) ORDER BY level, region, product;
----
region | product | total | level
north | milk | 5 | 0
north | tea | 30 | 0
south | NULL | 3 | 0
south | tea | 7 | 0
north | NULL | 35 | 1
south | NULL | 10 | 1
NULL | NULL | 45 | 3

SELECT region, year, count(*) FROM sales GROUP BY CUBE (region, year) ORDER BY grouping(region), grouping(year), 1, 2;
----
region | year | count
north | 2023 | 1
north | 2024 | 2
south | 2023 | 1
south | 2024 | 1
north | NULL | 3
south | NULL | 2
NULL | 2023 | 2
NULL | 2024 | 3
NULL | NULL | 5

SELECT CASE grouping(product) WHEN 1 THEN 'all' ELSE coalesce(product, 'unknown') END AS product, sum(amount) FROM sales GROUP BY GROUPING SETS ((product), ()) ORDER BY 2;
----
product | sum
unknown | 3
milk | 5
tea | 37
all | 45

SELECT year, region, sum(amount) FROM sales GROUP BY year, ROLLUP (region) HAVING sum(amount) > 7 ORDER BY 1, 2 NULLS LAST;
----
year | region | sum
2023 | north | 10
2023 | NULL | 17
2024 | north | 25
2024 | NULL | 28

SELECT region, count(*), sum(amount) FROM sales WHERE year = 1999 GROUP BY ROLLUP (region);
----
region | count | sum
NULL | 0 | NULL

SELECT count(*) FROM sales WHERE year = 1999 GROUP BY ();
----
count
0

SELECT region, sum(amount), rank() OVER (ORDER BY sum(amount) DESC) AS place FROM sales GROUP BY ROLLUP (region) ORDER BY place;
----
region | sum | place
NULL | 45 | 1
north | 35 | 2
south | 10 | 3

SELECT product FROM sales GROUP BY ROLLUP (region);
----
error: Name error: column product is not in GROUP BY
hint: a group can have many values of product; group by it too, or pick one with an aggregate such as max(product)

SELECT grouping(year), count(*) FROM sales GROUP BY region;
----
error: Name error: grouping() takes expressions that are in GROUP BY

SELECT grouping(region) FROM sales;
----
error: Name error: grouping() needs a GROUP BY

EXPLAIN SELECT region, product, sum(amount) FROM sales GROUP BY ROLLUP (region, product);
----
plan
Hash Aggregate by CASE WHEN grouping set IN (0, 1) THEN region ELSE NULL END AS region, CASE WHEN grouping set = 0 THEN product ELSE NULL END AS product, grouping set: sum(amount)  (cost 2.5, about 15 rows)
  -> Nested Loop  (cost 1.8, about 15 rows)
    -> Values 3 rows  (cost 0.0, about 3 rows)
    -> Table Scan sales  (cost 1.6, about 5 rows)

SELECT a.name, b.title, b.price FROM (VALUES (1, 'Alan'), (2, 'Grace'), (3, 'Nobody')) AS a (id, name) LEFT JOIN LATERAL (SELECT title, price FROM books WHERE title LIKE a.name || ':%' ORDER BY price DESC LIMIT 1) AS b ON true;
----
name | title | price
Alan | Alan: Numbers | 22.0
Grace | Grace: Compilers | 25.0
Nobody | NULL | NULL

SELECT n, i FROM generate_series(1, 3) AS n, generate_series(1, n) AS i ORDER BY n, i;
----
n | i
1 | 1
2 | 1
2 | 2
3 | 1
3 | 2
3 | 3

SELECT s.region, t.* FROM (SELECT DISTINCT region FROM sales) AS s CROSS JOIN LATERAL (SELECT count(*) AS sold, max(amount) AS best FROM sales AS x WHERE x.region = s.region AND product = 'tea') AS t ORDER BY 1;
----
region | sold | best
north | 2 | 20
south | 1 | 7

EXPLAIN SELECT s.region, t.* FROM (SELECT DISTINCT region FROM sales) AS s CROSS JOIN LATERAL (SELECT count(*) AS sold FROM sales AS x WHERE x.region = s.region) AS t;
----
plan
Project sales.region, coalesce(t.sold, 0) AS t.sold  (cost 3.8, about 5 rows)
  -> Hash Join (Left) sales.region = x.region  (cost 3.8, about 5 rows)
    -> Hash Distinct by sales.region  (cost 1.8, about 5 rows)
      -> Table Scan sales  (cost 1.6, about 5 rows)
    -> Hash Aggregate by x.region: count(*)  (cost 1.8, about 5 rows)
      -> Table Scan sales AS x  (cost 1.6, about 5 rows)

EXPLAIN SELECT c.owner, t.due FROM (SELECT DISTINCT owner FROM chores) AS c JOIN LATERAL (SELECT due FROM chores WHERE owner = c.owner AND NOT done ORDER BY due LIMIT 2) AS t ON t.due > '2024-02-01';
----
plan
Lateral Join  (cost 1548.8, about 89 rows)
  -> Hash Distinct by chores.owner  (cost 145.7, about 50 rows)
    -> Table Scan chores  (cost 81.6, about 5006 rows)
  for each chores.owner:
  -> Filter chores.due > DATE '2024-02-01'  (cost 28.0, about 2 rows)
    -> Limit 2  (cost 28.0, about 2 rows)
      -> Index Scan chores using open_tasks  (cost 67.9, about 5 rows)
         filter: chores.owner = chores.owner

SELECT * FROM sales AS s RIGHT JOIN LATERAL (SELECT s.amount + 1 AS more) AS t ON true;
----
error: Not supported: t uses rows that this join may leave out
hint: a lateral query needs an INNER or LEFT JOIN

SELECT * FROM sales AS s JOIN (SELECT s.amount + 1 AS more) AS t ON true;
----
error: Name error: there is no table s in this query

SELECT * FROM sales AS s JOIN LATERAL chores ON true;
----
error: Syntax error: expected a query or a function after LATERAL, found 'ON'

-- One column that a subquery selects twice can be in a set once.
SELECT x, y, grouping(x) AS no_x, grouping(y) AS no_y, count(*) AS n FROM (SELECT g % 2 AS z, g % 2 AS w FROM generate_series(1, 5) AS s (g)) AS t (x, y) GROUP BY ROLLUP (x, y) ORDER BY 1, 2;
----
x | y | no_x | no_y | n
NULL | NULL | 1 | 1 | 5
0 | NULL | 0 | 1 | 2
0 | 0 | 0 | 0 | 2
1 | NULL | 0 | 1 | 3
1 | 1 | 0 | 0 | 3

WITH t (x, y) AS (SELECT g, g FROM generate_series(1, 2) AS s (g)) SELECT x, y, grouping(x) AS no_x, grouping(y) AS no_y FROM t GROUP BY ROLLUP (x, y) ORDER BY 1, 2;
----
x | y | no_x | no_y
NULL | NULL | 1 | 1
1 | NULL | 0 | 1
1 | 1 | 0 | 0
2 | NULL | 0 | 1
2 | 2 | 0 | 0
