-- Window frames by distance and by group, and aggregates over an order.
CREATE TABLE sales (id INTEGER PRIMARY KEY, shop TEXT, day DATE, amount INTEGER);
INSERT INTO sales VALUES
    (1, 'north', '2024-03-01', 10), (2, 'north', '2024-03-02', 20), (3, 'north', '2024-03-02', 30),
    (4, 'north', '2024-03-09', 40), (5, 'south', '2024-03-05', 5), (6, 'south', NULL, 50);
----
Created table sales
6 rows changed

SELECT id, sum(amount) OVER (PARTITION BY shop ORDER BY day RANGE BETWEEN INTERVAL '7 days' PRECEDING AND CURRENT ROW) AS week FROM sales ORDER BY id;
----
id | week
1 | 10
2 | 60
3 | 60
4 | 90
5 | 5
6 | 50

SELECT id, sum(amount) OVER (ORDER BY day RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW) AS around FROM sales ORDER BY id;
----
id | around
1 | 50
2 | 40
3 | 30
4 | NULL
5 | NULL
6 | NULL

SELECT id, count(*) OVER (ORDER BY day GROUPS 1 PRECEDING) AS groups, count(*) OVER (ORDER BY day GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE GROUP) AS others FROM sales ORDER BY id;
----
id | groups | others
1 | 2 | 3
2 | 3 | 2
3 | 3 | 2
4 | 2 | 1
5 | 3 | 3
6 | 1 | 1

SELECT id, first_value(id) OVER w AS first, nth_value(id, 2) OVER w AS second, last_value(id) OVER w AS last FROM sales WINDOW w AS (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW) ORDER BY id;
----
id | first | second | last
1 | 2 | NULL | 2
2 | 1 | 3 | 3
3 | 2 | 4 | 4
4 | 3 | 5 | 5
5 | 4 | 6 | 6
6 | 5 | NULL | 5

SELECT id, percent_rank() OVER (ORDER BY amount) AS share, round(cume_dist() OVER (ORDER BY day), 3) AS upto FROM sales ORDER BY id;
----
id | share | upto
1 | 0.2 | 0.333
2 | 0.4 | 0.667
3 | 0.6 | 0.667
4 | 0.8 | 1.0
5 | 0.0 | 0.833
6 | 1.0 | 0.167

SELECT shop, percentile_cont(0.5) WITHIN GROUP (ORDER BY amount) AS median, percentile_disc(0.5) WITHIN GROUP (ORDER BY amount DESC) AS upper, mode() WITHIN GROUP (ORDER BY day) AS busiest FROM sales GROUP BY shop ORDER BY shop;
----
shop | median | upper | busiest
north | 25.0 | 30 | 2024-03-02
south | 27.5 | 50 | 2024-03-05

SELECT percentile_disc(0.9) WITHIN GROUP (ORDER BY shop) FILTER (WHERE amount < 30), percentile_cont(0.5) WITHIN GROUP (ORDER BY day - DATE '2024-03-01') FROM sales;
----
percentile_disc | percentile_cont
south | 1.0

SELECT percentile_cont(0.25) WITHIN GROUP (ORDER BY gap) FROM (VALUES (INTERVAL '1 day'), (INTERVAL '3 days')) AS v (gap);
----
percentile_cont
1 day 12:00:00

SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY amount), mode() WITHIN GROUP (ORDER BY amount) FROM sales WHERE FALSE;
----
percentile_cont | mode
NULL | NULL

SELECT percentile_cont(1.5) WITHIN GROUP (ORDER BY amount) FROM sales;
----
error: Type error: percentile_cont() needs a number from 0 to 1

SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY shop) FROM sales;
----
error: Type error: percentile_cont() needs numbers, not TEXT
hint: percentile_disc() takes any

SELECT percentile_cont(0.5) FROM sales;
----
error: Syntax error: percentile_cont() needs one column to put in order
hint: write percentile_cont(…) WITHIN GROUP (ORDER BY …)

SELECT sum(amount) WITHIN GROUP (ORDER BY amount) FROM sales;
----
error: Syntax error: sum() has no WITHIN GROUP

SELECT mode() WITHIN GROUP (ORDER BY amount) OVER () FROM sales;
----
error: Not supported: window functions cannot use DISTINCT, FILTER or an inner ORDER BY

SELECT sum(amount) OVER (ORDER BY shop RANGE 1 PRECEDING) FROM sales;
----
error: Type error: cannot compute TEXT - INTEGER

SELECT sum(amount) OVER (ORDER BY shop, id RANGE 1 PRECEDING) FROM sales;
----
error: Type error: RANGE with a distance needs one ORDER BY

SELECT sum(amount) OVER (ORDER BY id ROWS -1 PRECEDING) FROM sales;
----
error: Type error: the distance of a frame must be a whole number, and not negative

SELECT sum(amount) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 PRECEDING) FROM sales;
----
error: Syntax error: this frame ends before it starts

SELECT nth_value(id, 0) OVER (ORDER BY id) FROM sales;
----
error: Runtime error: nth_value() counts from 1

EXPLAIN SELECT sum(amount) OVER (ORDER BY day RANGE INTERVAL '7 days' PRECEDING), percentile_cont(0.5) WITHIN GROUP (ORDER BY amount) FROM sales GROUP BY amount, day;
----
plan
Window sum(amount) OVER (ORDER BY day RANGE day::timestamp - INTERVAL '7 days' to current)  (cost 2.0, about 6 rows)
  -> Hash Aggregate by amount, day: percentile_cont(amount::real AT 0.5)  (cost 1.9, about 6 rows)
    -> Table Scan sales  (cost 1.6, about 6 rows)
