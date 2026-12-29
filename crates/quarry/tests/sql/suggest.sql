CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT, town TEXT, age INTEGER);
INSERT INTO people SELECT n, 'Person ' || n, 'Town ' || n % 200, n * 7 % 90 FROM generate_series(1, 20000) AS s(n);
ANALYZE;
----
Created table people
20000 rows changed
Analyzed 1 table

SUGGEST INDEXES FOR SELECT name FROM people WHERE town = 'Town 7' AND age > 80;
----
statement | cost_before | cost_after | kb
CREATE INDEX people_town_age ON people (town, age) | 486.1 | 18.2 | 620

SUGGEST INDEX FOR UPDATE people SET age = age + 1 WHERE name = 'Person 9';
----
statement | cost_before | cost_after | kb
CREATE INDEX people_name ON people (name) | 435.8 | 3.1 | 520

SUGGEST INDEXES FOR SELECT * FROM people WHERE id = 7;
----
statement | cost_before | cost_after | kb

SUGGEST INDEXES FOR SELECT id FROM people AS a WHERE EXISTS (SELECT 1 FROM people AS b WHERE b.name = a.town);
----
statement | cost_before | cost_after | kb

SUGGEST INDEXES FOR SELECT 1;
----
statement | cost_before | cost_after | kb

SUGGEST INDEXES FOR INSERT INTO people VALUES (1);
----
error: Not supported: an index would not help this statement

SUGGEST FOR SELECT 1;
----
error: Syntax error: expected INDEX, found 'FOR'
