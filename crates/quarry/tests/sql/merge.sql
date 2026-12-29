CREATE TABLE stock (item TEXT PRIMARY KEY, count INTEGER NOT NULL DEFAULT 1, price NUMERIC(8, 2), value NUMERIC(10, 2) GENERATED ALWAYS AS (count * price) STORED, CHECK (value < 1000));
INSERT INTO stock VALUES ('lamp', 5, 20), ('chair', 2, 45.50), ('rug', DEFAULT, DEFAULT);
INSERT INTO stock (item, count) VALUES ('desk', 1);
CREATE TABLE delivery (item TEXT, count INTEGER, price NUMERIC(8, 2));
INSERT INTO delivery VALUES ('lamp', 3, 25), ('chair', -2, NULL), ('sofa', 1, 300), ('vase', 0, 5);
----
Created table stock
3 rows changed
1 row changed
Created table delivery
4 rows changed

SELECT * FROM stock;
----
item | count | price | value
lamp | 5 | 20.00 | 100.00
chair | 2 | 45.50 | 91.00
rug | 1 | NULL | NULL
desk | 1 | NULL | NULL

MERGE INTO stock AS s USING delivery AS d ON s.item = d.item
WHEN MATCHED AND s.count + d.count = 0 THEN DELETE
WHEN MATCHED THEN UPDATE SET count = s.count + d.count, price = coalesce(d.price, s.price)
WHEN NOT MATCHED AND d.count > 0 THEN INSERT VALUES (d.item, d.count, d.price)
WHEN NOT MATCHED THEN DO NOTHING
RETURNING *;
----
item | count | price | value
chair | 2 | 45.50 | 91.00
lamp | 8 | 25.00 | 200.00
sofa | 1 | 300.00 | 300.00

SELECT * FROM stock ORDER BY item;
----
item | count | price | value
desk | 1 | NULL | NULL
lamp | 8 | 25.00 | 200.00
rug | 1 | NULL | NULL
sofa | 1 | 300.00 | 300.00

MERGE INTO stock USING (SELECT 'rug' AS item FROM delivery) AS d ON stock.item = d.item WHEN MATCHED THEN DELETE;
----
error: Constraint failed: a row of stock has more than one match
hint: make sure that ON finds at most one row for each

MERGE INTO stock USING delivery AS d ON stock.item = d.item WHEN NOT MATCHED THEN INSERT (item) VALUES (stock.item);
----
error: Name error: there is no table stock in this query

MERGE INTO stock USING delivery AS d ON stock.item = d.item WHEN MATCHED THEN UPDATE SET value = 7;
----
error: Constraint failed: value is computed, so it cannot be given a value

MERGE INTO stock USING delivery AS d ON stock.item = d.item WHEN NOT MATCHED THEN INSERT (item, count) VALUES (d.item);
----
error: Type error: table stock expects 2 values here, not 1

MERGE INTO stock USING generate_series(1, 2) AS n(n) ON n = count WHEN NOT MATCHED THEN INSERT (item, count, price) VALUES ('no ' || n, DEFAULT, 1 / (n - 1));
----
1 row changed

EXPLAIN MERGE INTO stock USING delivery AS d ON stock.item = d.item WHEN MATCHED THEN DELETE;
----
plan
Project stock.item, stock.count, stock.price, stock.value, rowid, CASE WHEN rowid IS NOT NULL THEN 0 ELSE NULL END AS case  (cost 3.4, about 4 rows)
  -> Hash Join (Left) d.item = stock.item  (cost 3.3, about 4 rows)
    -> Table Scan delivery AS d  (cost 1.6, about 4 rows)
    -> Table Scan stock  (cost 1.6, about 5 rows)

UPDATE stock SET count = DEFAULT, price = 7 WHERE item = 'desk' RETURNING *;
----
item | count | price | value
desk | 1 | 7.00 | 7.00

UPDATE stock SET count = 100000 WHERE item = 'desk';
----
error: Constraint failed: a row of stock does not satisfy CHECK (value < 1000)

UPDATE stock SET value = 1;
----
error: Constraint failed: value is computed, so it cannot be given a value

INSERT INTO stock (item, value) VALUES ('no', 1);
----
error: Constraint failed: value is computed, so it cannot be given a value

INSERT INTO stock VALUES ('no', 1, 1, 1);
----
error: Type error: table stock expects 3 values here, not 4

SELECT DEFAULT;
----
error: Syntax error: DEFAULT can only stand for a value that is stored

INSERT INTO stock SELECT item, DEFAULT FROM delivery;
----
error: Syntax error: DEFAULT can only stand for a value that is stored

ALTER TABLE stock ALTER COLUMN count SET DEFAULT 12;
INSERT INTO stock (item, price) VALUES ('mug', 3);
----
count has another default
1 row changed

ALTER TABLE stock ALTER count DROP DEFAULT;
INSERT INTO stock (item, price) VALUES ('cup', 3);
----
error: Constraint failed: stock.count cannot be NULL

ALTER TABLE stock ALTER value SET DEFAULT 1;
----
error: Constraint failed: value is computed, so it has no default

ALTER TABLE stock ADD COLUMN label TEXT GENERATED ALWAYS AS (upper(item)) STORED NOT NULL;
CREATE UNIQUE INDEX by_label ON stock (label);
INSERT INTO stock (item, count) VALUES ('MUG', 1) ON CONFLICT (label) DO UPDATE SET count = stock.count + 1, price = DEFAULT;
----
Added column label to stock
Created index by_label
1 row changed

ALTER TABLE stock ADD COLUMN colour TEXT DEFAULT 'red';
ALTER TABLE stock ALTER colour SET DEFAULT 'blue';
INSERT INTO stock (item, count) VALUES ('pen', 4);
----
Added column colour to stock
colour has another default
1 row changed

ALTER TABLE stock RENAME COLUMN item TO name;
----
Renamed column item to name

SELECT * FROM stock ORDER BY name;
----
name | count | price | value | label | colour
desk | 1 | 7.00 | 7.00 | DESK | red
lamp | 8 | 25.00 | 200.00 | LAMP | red
mug | 13 | NULL | NULL | MUG | red
no 2 | 1 | 1.00 | 1.00 | NO 2 | red
pen | 4 | NULL | NULL | PEN | blue
rug | 1 | NULL | NULL | RUG | red
sofa | 1 | 300.00 | 300.00 | SOFA | red

SELECT sql FROM quarry_tables WHERE name = 'stock';
----
sql
CREATE TABLE stock (name TEXT PRIMARY KEY, count INTEGER NOT NULL, price NUMERIC(8, 2), value NUMERIC(10, 2) GENERATED ALWAYS AS (count * price) STORED, label TEXT NOT NULL GENERATED ALWAYS AS (upper(name)) STORED, colour TEXT DEFAULT ('blue'), CHECK (value < 1000))

ALTER TABLE stock DROP COLUMN price;
----
error: Constraint failed: a generated column of stock uses price

ALTER TABLE stock DROP COLUMN label;
----
error: Constraint failed: index by_label uses label
hint: DROP INDEX by_label first

DROP INDEX by_label;
ALTER TABLE stock DROP COLUMN label;
----
Dropped index by_label
Dropped column label of stock

CREATE TABLE t (a INTEGER, b INTEGER GENERATED ALWAYS AS (a + 1) STORED, c INTEGER GENERATED ALWAYS AS (b + 1) STORED);
----
error: Not supported: a generated column cannot use another one

CREATE TABLE t (a INTEGER, b INTEGER GENERATED ALWAYS AS (random()) STORED);
----
error: Type error: column b has type INTEGER, but the value is REAL
hint: round it with CAST(… AS INTEGER)

CREATE TABLE t (a INTEGER, b INTEGER GENERATED ALWAYS AS ('x' || a) STORED);
----
error: Type error: column b has type INTEGER, but the value is TEXT

CREATE TABLE t (a INTEGER, b INTEGER GENERATED ALWAYS AS (a) VIRTUAL);
----
error: Not supported: a generated column is STORED

CREATE TABLE t (id INTEGER PRIMARY KEY, a INTEGER DEFAULT 5, b INTEGER GENERATED ALWAYS AS (a * a));
INSERT INTO t DEFAULT VALUES;
INSERT INTO t DEFAULT VALUES RETURNING *;
----
Created table t
1 row changed
id | a | b
2 | 5 | 25
