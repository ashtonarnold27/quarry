CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER, city TEXT, joined DATE);
----
Created table people

INSERT INTO people VALUES (1, 'Ada', 36, 'London', '2024-01-15'), (2, 'Grace', 45, 'New York', '2024-02-20'), (3, 'Alan', 41, 'London', '2024-02-29'), (4, 'Edsger', NULL, 'Austin', '2024-05-01'), (5, 'Barbara', 45, NULL, NULL);
----
5 rows changed

SELECT * FROM people;
----
id | name | age | city | joined
1 | Ada | 36 | London | 2024-01-15
2 | Grace | 45 | New York | 2024-02-20
3 | Alan | 41 | London | 2024-02-29
4 | Edsger | NULL | Austin | 2024-05-01
5 | Barbara | 45 | NULL | NULL

SELECT name, age + 1 AS next FROM people WHERE age > 40 ORDER BY age DESC, name;
----
name | next
Barbara | 46
Grace | 46
Alan | 42

SELECT name FROM people WHERE id = 3;
----
name
Alan

SELECT name FROM people WHERE id IN (5, 1, 9) ORDER BY id;
----
name
Ada
Barbara

SELECT name FROM people WHERE city IS NULL OR age IS NULL ORDER BY name;
----
name
Barbara
Edsger

SELECT city, count(*) AS n, avg(age) AS mean, min(name), max(joined) FROM people GROUP BY city ORDER BY n DESC, city;
----
city | n | mean | min | max
London | 2 | 38.5 | Ada | 2024-02-29
NULL | 1 | 45.0 | Barbara | NULL
Austin | 1 | NULL | Edsger | 2024-05-01
New York | 1 | 45.0 | Grace | 2024-02-20

SELECT city, count(*) FROM people GROUP BY city HAVING count(*) > 1;
----
city | count
London | 2

SELECT count(*), count(age), count(DISTINCT age), sum(age), min(age), max(age) FROM people;
----
count | count | count | sum | min | max
5 | 4 | 3 | 167 | 36 | 45

SELECT count(*), sum(age) FROM people WHERE id > 100;
----
count | sum
0 | NULL

SELECT DISTINCT age FROM people ORDER BY age;
----
age
NULL
36
41
45

SELECT name FROM people ORDER BY joined DESC LIMIT 2 OFFSET 1;
----
name
Alan
Grace

SELECT name FROM people ORDER BY age NULLS LAST, name;
----
name
Ada
Alan
Barbara
Grace
Edsger

SELECT name FROM people WHERE name LIKE 'A%' OR name LIKE '_r%';
----
name
Ada
Grace
Alan

SELECT upper(name) || ', ' || coalesce(city, 'nowhere') AS label FROM people WHERE id BETWEEN 2 AND 5 AND id <> 4;
----
label
GRACE, New York
ALAN, London
BARBARA, nowhere

SELECT CASE WHEN age >= 45 THEN 'senior' WHEN age IS NULL THEN 'unknown' ELSE 'junior' END AS level, count(*) FROM people GROUP BY 1 ORDER BY 1;
----
level | count
junior | 2
senior | 2
unknown | 1

SELECT name, joined + 30, extract(month FROM joined) FROM people WHERE joined > '2024-02-01' ORDER BY joined;
----
name | joined + 30 | month
Grace | 2024-03-21 | 2
Alan | 2024-03-30 | 2
Edsger | 2024-05-31 | 5

SELECT name FROM people WHERE age = (SELECT max(age) FROM people) ORDER BY name;
----
name
Barbara
Grace

SELECT p.name FROM people p WHERE EXISTS (SELECT 1 FROM people q WHERE q.city = p.city AND q.id <> p.id) ORDER BY p.name;
----
name
Ada
Alan

SELECT name, rank() OVER (ORDER BY age DESC NULLS LAST) AS place, sum(age) OVER (PARTITION BY city) AS city_age FROM people ORDER BY place, name;
----
name | place | city_age
Barbara | 1 | 45
Grace | 1 | 45
Alan | 3 | 77
Ada | 4 | 77
Edsger | 5 | NULL

SELECT name, lag(name) OVER (ORDER BY id), row_number() OVER (ORDER BY name) FROM people ORDER BY id;
----
name | lag | row_number
Ada | NULL | 1
Grace | Ada | 5
Alan | Grace | 2
Edsger | Alan | 4
Barbara | Edsger | 3

SELECT 1 + 2 * 3, 7 / 2, 7 % 3, -7 / 2, 7 / 2.0, 'a' || 'b', NOT TRUE, NULL IS NULL, 2 > 1;
----
1 + 2 * 3 | 7 / 2 | 7 % 3 | -7 / 2 | 7 / 2.0 | 'a' || 'b' | NOT TRUE | NULL IS NULL | 2 > 1
7 | 3 | 1 | -3 | 3.5000000000000000 | ab | false | true | true

SELECT 1 / 0;
----
error: Runtime error: division by zero

SELECT nme FROM people;
----
error: Name error: there is no column nme
hint: did you mean name?

SELECT * FROM peple;
----
error: Name error: there is no table peple
hint: did you mean people?

SELECT name FROM people WHERE name > 5;
----
error: Type error: TEXT and INTEGER do not go together
hint: convert one of them with CAST(… AS …)

SELECT name, count(*) FROM people;
----
error: Name error: column name is not in GROUP BY
hint: a group can have many values of name; group by it too, or pick one with an aggregate such as max(name)

SELECT 1 UNION SELECT 2 UNION ALL SELECT 2 ORDER BY 1;
----
1
1
2
2

SELECT city FROM people WHERE city IS NOT NULL EXCEPT SELECT 'London';
----
city
New York
Austin

SELECT age FROM people INTERSECT SELECT 45;
----
age
45

WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5) SELECT i, i * i FROM n;
----
i | i * i
1 | 1
2 | 4
3 | 9
4 | 16
5 | 25

VALUES (1, 'x'), (2, 'y');
----
column1 | column2
1 | x
2 | y

SELECT n FROM generate_series(1, 10, 3) AS n;
----
n
1
4
7
10
