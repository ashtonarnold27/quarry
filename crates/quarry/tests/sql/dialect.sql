-- What programs for other databases like to write.
CREATE TABLE teams (id SERIAL PRIMARY KEY, name TEXT NOT NULL);
----
Created table teams

CREATE TABLE players (
  id INTEGER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, team INTEGER, name TEXT, points INTEGER
);
----
Created table players

INSERT INTO teams (name) VALUES ('red'), ('blue'), ('green') RETURNING id;
----
id
1
2
3

INSERT INTO players (team, name, points)
VALUES (1, 'Ann', 5), (1, 'Bo', 9), (2, 'Cy', 7), (2, 'Di', 7), (3, 'Ed', NULL), (NULL, 'Flo', 1);
----
6 rows changed

CREATE TABLE x (n SERIAL);
----
error: Not supported: only an INTEGER PRIMARY KEY counts up by itself

SELECT name FROM players WHERE points > ALL (SELECT points FROM players WHERE team = 2);
----
name
Bo

SELECT name FROM players WHERE points >= ANY (SELECT points FROM players WHERE team = 1) ORDER BY name;
----
name
Ann
Bo
Cy
Di

SELECT name FROM teams WHERE id = ANY (SELECT team FROM players WHERE points = 7);
----
name
blue

SELECT 1 < ALL (SELECT points FROM players), 0 > ANY (SELECT points FROM players), 9 >= ALL (SELECT 1 WHERE false), 1 = SOME (SELECT 1);
----
1 < ALL (SELECT points FROM players) | 0 > ANY (SELECT points FROM players) | 9 >= ALL (SELECT 1 WHERE FALSE) | 1 IN (SELECT 1)
false | NULL | true | true

SELECT (1, 2) > ALL (SELECT 1, 1);
----
error: Not supported: a row of values can only be = ANY or <> ALL

SELECT DISTINCT ON (team) team, name, points FROM players ORDER BY team, points DESC, name;
----
team | name | points
NULL | Flo | 1
1 | Bo | 9
2 | Cy | 7
3 | Ed | NULL

SELECT DISTINCT ON (t.name) t.name, count(*) FROM teams t JOIN players p ON p.team = t.id GROUP BY t.name, p.points ORDER BY 1, 2 DESC;
----
name | count
blue | 2
green | 1
red | 1

SELECT DISTINCT ON (team) team, name FROM players ORDER BY name;
----
error: Name error: ORDER BY must begin with the columns of DISTINCT ON

SELECT name, sum(points) OVER so_far, rank() OVER (w ORDER BY points DESC)
FROM players WHERE team < 3
WINDOW w AS (PARTITION BY team), so_far AS (ORDER BY id ROWS UNBOUNDED PRECEDING);
----
name | sum | rank
Ann | 5 | 2
Bo | 14 | 1
Cy | 21 | 1
Di | 28 | 1

SELECT rank() OVER nothing FROM players;
----
error: Name error: there is no window nothing

SELECT rank() OVER (w PARTITION BY team) FROM players WINDOW w AS (ORDER BY id);
----
error: Name error: window w has these already

SELECT team, string_agg(name, ', ' ORDER BY points DESC, name) FROM players GROUP BY team ORDER BY team;
----
team | string_agg
NULL | Flo
1 | Bo, Ann
2 | Cy, Di
3 | Ed

SELECT string_agg(DISTINCT points::text, ' ' ORDER BY points::text DESC), string_agg(name, '' ORDER BY id) FILTER (WHERE team = 1) FROM players;
----
string_agg | string_agg
9 7 5 1 | AnnBo

SELECT string_agg(DISTINCT name, ' ' ORDER BY id) FROM players;
----
error: Not supported: with DISTINCT, string_agg() can only ORDER BY its first argument

SELECT round(stddev(points), 4), round(variance(points), 4), stddev_pop(points), var_pop(3), var_samp(3) FROM players WHERE team < 3;
----
round | round | stddev_pop | var_pop | var_samp
1.633 | 2.6667 | 1.4142135623730951 | 0.0 | 0.0

SELECT name FROM players ORDER BY name OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY;
----
name
Bo
Cy

SELECT name FROM players ORDER BY name FETCH FIRST ROW ONLY;
----
name
Ann

SELECT 2 ^ 3 ^ 2, -2 ^ 2, 2 * 3 ^ 2, mod(7, 3), trunc(-2.7);
----
power | power | 2 * power(3, 2) | 7 % 3 | trunc
64.0 | 4.0 | 18.0 | 1 | -2.0

SELECT position('b' IN 'abc'), substring('abcdef' FROM 2 FOR 3), trim(BOTH 'x' FROM 'xxaxbx'), trim(LEADING FROM '  a '), rtrim('abcc', 'bc'), trim('x' FROM 'xa');
----
strpos | substring | trim | ltrim | rtrim | trim
2 | bcd | axb | a  | a | a

SELECT split_part('a,b,c', ',', 2), split_part('a,b,c', ',', -1), split_part('a', ',', 5), left('héllo', 2), right('héllo', 2), left('abc', -1), right('abc', -5);
----
split_part | split_part | split_part | left | right | left | right
b | c |  | hé | lo | ab | 

SELECT lpad('7', 3, '0'), rpad('ab', 5, 'xy'), lpad('long', 2), rpad('a', 3) || '|';
----
lpad | rpad | lpad | rpad('a', 3) || '|'
007 | abxyx | lo | a  |

ALTER TABLE players ALTER COLUMN name SET NOT NULL;
----
name can no longer be NULL

INSERT INTO players (team) VALUES (1);
----
error: Constraint failed: players.name cannot be NULL

ALTER TABLE players ALTER points SET NOT NULL;
----
error: Constraint failed: players.points cannot be NULL

ALTER TABLE players ALTER COLUMN name DROP NOT NULL;
----
name can now be NULL

ALTER TABLE players ALTER COLUMN id DROP NOT NULL;
----
error: Constraint failed: id belongs to the primary key of players

ALTER TABLE players ADD CONSTRAINT few CHECK (points < 9);
----
error: Constraint failed: a row of players does not satisfy CHECK (points < 9)

ALTER TABLE players ADD CHECK (points < 10);
----
Added a constraint to players

INSERT INTO players (points) VALUES (10);
----
error: Constraint failed: a row of players does not satisfy CHECK (points < 10)

ALTER TABLE players ADD FOREIGN KEY (team) REFERENCES teams ON DELETE CASCADE;
----
Added a constraint to players

INSERT INTO players (team) VALUES (9);
----
error: Constraint failed: players.team refers to 9, which is not in teams.id

DELETE FROM teams WHERE id = 1;
----
1 row changed

SELECT name FROM players ORDER BY id;
----
name
Cy
Di
Ed
Flo

INSERT INTO players (team, name) VALUES (NULL, 'Gil');
----
1 row changed

UPDATE players SET team = 2 WHERE team = 3;
----
1 row changed

ALTER TABLE players ADD UNIQUE (name);
----
error: Not supported: a table gets its keys when it is made
hint: CREATE UNIQUE INDEX does the same

TRUNCATE TABLE players;
----
5 rows changed

SELECT count(*) FROM players;
----
count
0
