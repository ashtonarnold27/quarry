-- Times and intervals.
SELECT TIMESTAMP '2024-02-29 18:30' AS t, '2024-02-29T18:30:05.250Z'::timestamp AS iso, '2024-02-29'::timestamp AS day, INTERVAL '1 year 2 months 3 days 04:05:06' AS i, INTERVAL '90' MINUTE AS m, typeof(now()), typeof(now() - now());
----
t | iso | day | i | m | typeof | typeof
2024-02-29 18:30:00 | 2024-02-29 18:30:05.25 | 2024-02-29 00:00:00 | 1 year 2 mons 3 days 04:05:06 | 01:30:00 | TIMESTAMP | INTERVAL

SELECT TIMESTAMP '2024-01-31 10:00' + INTERVAL '1 month' AS a, DATE '2024-03-31' - INTERVAL '1 month' AS b, INTERVAL '45 minutes' + DATE '2024-12-31' AS c, TIMESTAMP '2024-03-01' - DATE '2024-02-28' AS d, DATE '2024-03-01' - DATE '2024-02-28' AS e;
----
a | b | c | d | e
2024-02-29 10:00:00 | 2024-02-29 00:00:00 | 2024-12-31 00:45:00 | 2 days | 2

SELECT INTERVAL '1 day' * 2.5 AS a, 3 * INTERVAL '20 minutes' AS b, INTERVAL '1 month' / 2 AS c, INTERVAL '1 day' - INTERVAL '30 hours' AS d, -INTERVAL '1 month 2 days' AS e, INTERVAL '1 month' = INTERVAL '30 days' AS f;
----
a | b | c | d | e | f
2 days 12:00:00 | 01:00:00 | 15 days | 1 day -30:00:00 | -1 mons -2 days | true

SELECT TIMESTAMP '2024-01-01' + 1;
----
error: Type error: cannot compute TIMESTAMP + INTEGER
hint: add an interval, such as INTERVAL '2 hours'

SELECT TIMESTAMP '9999-12-31 12:00' + INTERVAL '1 day', 1;
----
error: Runtime error: the time is out of range

SELECT TIMESTAMP '2024-02-30';
----
error: Syntax error: '2024-02-30' is not a time
hint: times are written as '2024-02-29 18:30:00'

SELECT '2024-01-01 25:00'::timestamp;
----
error: Runtime error: '2024-01-01 25:00' cannot be read as TIMESTAMP

SELECT INTERVAL '3 fortnights';
----
error: Syntax error: '3 fortnights' is not an interval
hint: intervals are written as '2 days 3 hours'

CREATE TABLE bad (a TIMESTAMP WITH TIME ZONE);
----
error: Not supported: a TIMESTAMP has no time zone
hint: store times in UTC

SELECT extract(year FROM t) AS y, extract(quarter FROM t) AS q, extract(month FROM t) AS m, extract(week FROM t) AS w, extract(day FROM t) AS d, extract(dow FROM t) AS dow, extract(isodow FROM t) AS iso, extract(doy FROM t) AS doy, hour(t), minute(t), second(t), epoch(t) FROM (VALUES (TIMESTAMP '2024-12-29 18:30:05.25')) AS v (t);
----
y | q | m | w | d | dow | iso | doy | hour | minute | second | epoch
2024 | 4 | 12 | 52 | 29 | 0 | 7 | 364 | 18 | 30 | 5.250000 | 1735497005.250000

SELECT extract(epoch FROM INTERVAL '1 day 1 second') AS e, hour(INTERVAL '30 hours') AS h, epoch(DATE '1970-01-02') AS d;
----
e | h | d
86401.000000 | 30 | 86400

SELECT date_trunc('hour', t) AS h, date_trunc('week', t) AS w, date_trunc('month', t) AS m, date_trunc('month', t::date) AS d, to_char(t, 'FMDay, DD Mon YYYY HH24:MI') AS c FROM (SELECT TIMESTAMP '2024-12-29 18:30:05' AS t) AS v;
----
h | w | m | d | c
2024-12-29 18:00:00 | 2024-12-23 00:00:00 | 2024-12-01 00:00:00 | 2024-12-01 | Sunday, 29 Dec 2024 18:30

SELECT date_trunc('eon', now());
----
error: Runtime error: 'eon' is not second, minute, hour, day, week, month, quarter or year

CREATE TABLE visits (id INTEGER PRIMARY KEY, page TEXT, at TIMESTAMP NOT NULL DEFAULT now(), stay INTERVAL, day DATE DEFAULT current_date);
----
Created table visits

INSERT INTO visits (id, page, at, stay, day) VALUES (1, 'home', '2024-05-01 09:00', '5 minutes', '2024-05-01'), (2, 'home', '2024-05-01 17:45:30', '90 seconds', NULL), (3, 'shop', '2024-05-02', NULL, now()), (4, 'shop', DATE '2024-05-03', '1 hour', NULL);
----
4 rows changed

INSERT INTO visits (id, page) VALUES (5, 'new');
----
1 row changed

-- What now() gives depends on the day, but not within a transaction.
SELECT at = day AS midnight, at::date = day AS same_day, at <= now() AS past, at > now() - INTERVAL '1 hour' AS recent FROM visits WHERE id = 5;
----
midnight | same_day | past | recent
false | true | true | true

DELETE FROM visits WHERE id = 5;
----
1 row changed

SELECT id, at, stay FROM visits ORDER BY at DESC;
----
id | at | stay
4 | 2024-05-03 00:00:00 | 01:00:00
3 | 2024-05-02 00:00:00 | NULL
2 | 2024-05-01 17:45:30 | 00:01:30
1 | 2024-05-01 09:00:00 | 00:05:00

SELECT page, sum(stay), avg(stay), min(at), max(at), max(at) - min(at) AS span FROM visits GROUP BY page ORDER BY page;
----
page | sum | avg | min | max | span
home | 00:06:30 | 00:03:15 | 2024-05-01 09:00:00 | 2024-05-01 17:45:30 | 08:45:30
shop | 01:00:00 | 01:00:00 | 2024-05-02 00:00:00 | 2024-05-03 00:00:00 | 1 day

SELECT id FROM visits WHERE at >= '2024-05-01 12:00' AND at < DATE '2024-05-03' ORDER BY id;
----
id
2
3

CREATE INDEX visits_at ON visits (at);
----
Created index visits_at

EXPLAIN SELECT id FROM visits WHERE at > now() - INTERVAL '1 day';
----
plan
Index Only Lookup visits using visits_at: at > now() - INTERVAL '1 day'  (cost 1.5, about 1 rows)

SELECT id, at FROM visits WHERE at > now() - INTERVAL '1 day';
----
id | at

CREATE UNIQUE INDEX visits_stay ON visits (stay);
----
Created index visits_stay

INSERT INTO visits (id, stay) VALUES (6, '3600 seconds');
----
error: Constraint failed: visits.stay must be unique, and INTERVAL '01:00:00' exists

SELECT sql FROM quarry_tables WHERE name = 'visits';
----
sql
CREATE TABLE visits (id INTEGER PRIMARY KEY, page TEXT, at TIMESTAMP NOT NULL DEFAULT (now()), stay INTERVAL, day DATE DEFAULT (CAST(now() AS DATE)))

ALTER TABLE visits ADD COLUMN seen TIMESTAMP DEFAULT now();
----
error: Not supported: existing rows need a value that is the same for all
hint: add the column without a DEFAULT, then UPDATE it

CREATE INDEX i ON visits ((at < now()));
----
error: Not supported: an index can only look at the row itself

SELECT s.day::date AS day, count(v.id) AS n FROM generate_series('2024-05-01'::timestamp, '2024-05-04', '1 day') AS s (day) LEFT JOIN visits AS v ON v.at::date = s.day GROUP BY 1 ORDER BY 1;
----
day | n
2024-05-01 | 2
2024-05-02 | 1
2024-05-03 | 1
2024-05-04 | 0

SELECT g FROM generate_series(TIMESTAMP '2024-01-31', '2024-05-01', INTERVAL '1 month') AS s (g);
----
g
2024-01-31 00:00:00
2024-02-29 00:00:00
2024-03-29 00:00:00
2024-04-29 00:00:00

SELECT g FROM generate_series(DATE '2024-01-01', DATE '2024-01-02') AS s (g);
----
error: Type error: generate_series needs a step between times
hint: such as INTERVAL '1 day'

SELECT current_date = now()::date AS a, current_timestamp = now() AS b;
----
a | b
true | true

SELECT coalesce(stay, '0 minutes') AS stay, CASE WHEN id = 1 THEN at ELSE '2000-01-01' END AS at FROM visits ORDER BY id LIMIT 3;
----
stay | at
00:05:00 | 2024-05-01 09:00:00
00:01:30 | 2000-01-01 00:00:00
00:00:00 | 2000-01-01 00:00:00
