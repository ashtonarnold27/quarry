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
Project rowid, books.id, books.author_id, books.title, books.year, books.price, p.price AS price  (cost 2.3, about 4 rows)
  -> Merge Join p.id = books.id  (cost 2.2, about 4 rows)
    -> Table Scan prices AS p  (cost 1.1, about 4 rows)
    -> Table Scan books  (cost 1.1, about 5 rows)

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
