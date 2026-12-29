-- Exact decimal numbers. A number with a point is one.
SELECT 0.1 + 0.2 AS exact, 1e-1 + 2e-1 AS real, 0.1 + 0.2 = 0.3 AS same, typeof(1.5) AS point, typeof(1.5e0) AS power;
----
exact | real | same | point | power
0.3 | 0.30000000000000004 | true | NUMERIC | REAL

-- Results have the decimal places that PostgreSQL gives them.
SELECT 19.99 * 3, 1.10 * 1.10, 10.00 - 0.5, 1 / 3.0, 10 / 4.0, 7.5 % 2, -7.5 % 2, -(1.50), 99999999999999999999 + 1;
----
19.99 * 3 | 1.10 * 1.10 | 10.00 - 0.5 | 1 / 3.0 | 10 / 4.0 | 7.5 % 2 | -7.5 % 2 | -1.50 | NUMERIC '99999999999999999999' + 1
59.97 | 1.2100 | 9.50 | 0.33333333333333333333 | 2.5000000000000000 | 1.5 | -1.5 | -1.50 | 100000000000000000000

SELECT 1.0 / 0, 1;
----
error: Runtime error: division by zero

SELECT 9999999999999999999999999999.0 + 1;
----
error: Runtime error: the number has more than 28 digits

SELECT round(2.5), round(-2.5), round(1234.567, 2), round(1234.567, -2), ceil(1.2), floor(-1.2), trunc(-1.8), abs(-0.50), sign(-0.5);
----
round | round | round | round | ceil | floor | trunc | abs | sign
3 | -3 | 1234.57 | 1200 | 2 | -2 | -1 | 0.50 | -1

-- Converting.
SELECT 12.5::integer, 12.5::real, 12.5::text, '12.50'::numeric, 3::numeric, 0.1e0::numeric, 12.345::numeric(6, 2), 12.5::numeric(4), typeof(12.5::numeric(4, 1));
----
12.5 | 12.5 | 12.5 | '12.50' | 3 | 0.1e0 | 12.345 | 12.5 | typeof
13 | 12.5 | 12.5 | 12.50 | 3 | 0.1 | 12.35 | 13 | NUMERIC

SELECT 123.45::numeric(4, 2);
----
error: Runtime error: 123.45 does not fit NUMERIC(4, 2)

SELECT 'x1'::numeric;
----
error: Runtime error: 'x1' cannot be read as NUMERIC

SELECT 1::numeric(40, 2);
----
error: Syntax error: NUMERIC takes up to 28 digits, then the decimal places

SELECT '1.5'::numeric::numeric(3, 1) AS price, true::numeric;
----
error: Type error: BOOLEAN cannot become NUMERIC

CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT, price NUMERIC(8, 2) NOT NULL DEFAULT 9.99, rate DECIMAL, UNIQUE (item, price));
----
Created table orders

INSERT INTO orders VALUES (1, 'tea', 3.5, 0.10), (2, 'tea', 4.005, 0.1), (3, 'cup', 12, NULL), (4, 'pot', 24.999, 0.07), (5, 'pot', 1.5e1, 0.070);
----
5 rows changed

INSERT INTO orders (id, item) VALUES (6, 'jug');
----
1 row changed

SELECT * FROM orders ORDER BY id;
----
id | item | price | rate
1 | tea | 3.50 | 0.10
2 | tea | 4.01 | 0.1
3 | cup | 12.00 | NULL
4 | pot | 25.00 | 0.07
5 | pot | 15.00 | 0.070
6 | jug | 9.99 | NULL

INSERT INTO orders (id, item, price) VALUES (7, 'car', 1234567.89);
----
error: Runtime error: 1234567.89 does not fit NUMERIC(8, 2)

INSERT INTO orders (id, item, price) VALUES (8, 'tea', 3.500001);
----
error: Constraint failed: orders.item, price must be unique, and 'tea', 3.50 exist

INSERT INTO orders (id, item, price) VALUES (8, 'tea', '3.5');
----
error: Type error: column price has type NUMERIC, but the value is TEXT

UPDATE orders SET price = price * 1.1 WHERE item = 'pot' RETURNING id, price;
----
id | price
4 | 27.50
5 | 16.50

INSERT INTO orders VALUES (1, 'tea', 1, 1) ON CONFLICT (id) DO UPDATE SET price = orders.price / 3 RETURNING price;
----
price
1.17

SELECT sum(price), avg(price), min(price), max(price), count(DISTINCT rate) AS rates, round(avg(price), 2) AS mean, stddev(price) FROM orders;
----
sum | avg | min | max | rates | mean | stddev
71.17 | 11.8616666666666667 | 1.17 | 27.50 | 2 | 11.86 | 9.439854695209384

-- 0.10 and 0.1 are one group, and a real compares with a decimal number.
SELECT rate, count(*) AS n, sum(price) FROM orders GROUP BY rate ORDER BY rate;
----
rate | n | sum
NULL | 2 | 21.99
0.07 | 2 | 44.00
0.10 | 2 | 5.18

SELECT id FROM orders WHERE price > 10 AND price < 2.7e1 ORDER BY price DESC;
----
id
5
3

SELECT a.id, b.id FROM orders AS a JOIN orders AS b ON a.rate = b.rate AND a.id < b.id ORDER BY 1, 2;
----
id | id
1 | 2
4 | 5

SELECT id, sum(price) OVER (ORDER BY id) AS total FROM orders ORDER BY id;
----
id | total
1 | 1.17
2 | 5.18
3 | 17.18
4 | 44.68
5 | 61.18
6 | 71.17

CREATE INDEX by_price ON orders (price);
----
Created index by_price

-- A key knows the number and its column the decimal places.
EXPLAIN SELECT price FROM orders WHERE price >= 12 ORDER BY price;
----
plan
Index Only Lookup orders using by_price: price >= 12  (cost 1.5, about 2 rows)

SELECT price FROM orders WHERE price >= 12 ORDER BY price;
----
price
12.00
16.50
27.50

CREATE INDEX by_rate ON orders (rate);
----
Created index by_rate

EXPLAIN SELECT rate FROM orders WHERE rate = 0.1;
----
plan
Table Scan orders  (cost 1.6, about 1 rows)
   filter: rate = 0.1

SELECT rate FROM orders WHERE rate = 0.1 ORDER BY id;
----
rate
0.10
0.1

-- An integer can still be found by its index.
EXPLAIN SELECT * FROM orders WHERE id = 3.0;
----
plan
Primary Key Lookup orders: id = 3  (cost 1.5, about 1 rows)

SELECT id FROM orders WHERE id = 3.0 OR id = 3.5;
----
id
3

SELECT sql FROM quarry_tables WHERE name = 'orders';
----
sql
CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT, price NUMERIC(8, 2) NOT NULL DEFAULT (9.99), rate NUMERIC, UNIQUE (item, price))

ALTER TABLE orders ADD COLUMN tax NUMERIC(4, 3) DEFAULT 0.19;
----
Added column tax to orders

SELECT id, price * (1 + tax) AS gross, (price * (1 + tax))::numeric(8, 2) AS rounded FROM orders WHERE id < 3 ORDER BY id;
----
id | gross | rounded
1 | 1.39230 | 1.39
2 | 4.77190 | 4.77

SELECT coalesce(rate, 0) AS rate, CASE WHEN rate IS NULL THEN 1 ELSE rate END AS other, greatest(rate, 0.08, 0) AS most FROM orders ORDER BY id LIMIT 3;
----
rate | other | most
0.10 | 0.10 | 0.10
0.1 | 0.1 | 0.1
0 | 1 | 0.08

SELECT 1 AS x UNION SELECT 1.0 UNION SELECT 2.50 ORDER BY x;
----
x
1
2.50
