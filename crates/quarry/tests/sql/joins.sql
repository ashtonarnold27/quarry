CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE players (id INTEGER PRIMARY KEY, team INTEGER, name TEXT, score INTEGER); CREATE INDEX players_team ON players (team);
----
Created table teams
Created table players
Created index players_team

INSERT INTO teams VALUES (1, 'red'), (2, 'blue'), (3, 'green'); INSERT INTO players VALUES (1, 1, 'a', 10), (2, 1, 'b', 20), (3, 2, 'c', 30), (4, NULL, 'd', 40), (5, 9, 'e', 50);
----
3 rows changed
5 rows changed

SELECT t.name, p.name FROM teams t JOIN players p ON p.team = t.id ORDER BY p.id;
----
name | name
red | a
red | b
blue | c

SELECT t.name, p.name FROM teams t LEFT JOIN players p ON p.team = t.id ORDER BY t.id, p.id;
----
name | name
red | a
red | b
blue | c
green | NULL

SELECT t.name, p.name FROM teams t RIGHT JOIN players p ON p.team = t.id ORDER BY p.id;
----
name | name
red | a
red | b
blue | c
NULL | d
NULL | e

SELECT t.name, p.name FROM teams t FULL JOIN players p ON p.team = t.id ORDER BY t.id, p.id;
----
name | name
NULL | d
NULL | e
red | a
red | b
blue | c
green | NULL

SELECT count(*) FROM teams CROSS JOIN players;
----
count
15

SELECT count(*) FROM teams, players WHERE teams.id < players.team;
----
count
4

SELECT t.name, count(p.id), sum(p.score) FROM teams t LEFT JOIN players p ON p.team = t.id GROUP BY t.id, t.name ORDER BY t.id;
----
name | count | sum
red | 2 | 30
blue | 1 | 30
green | 0 | NULL

SELECT name FROM teams WHERE id IN (SELECT team FROM players) ORDER BY id;
----
name
red
blue

SELECT name FROM teams WHERE id NOT IN (SELECT team FROM players);
----
name

SELECT name FROM teams WHERE id NOT IN (SELECT team FROM players WHERE team IS NOT NULL);
----
name
green

SELECT name FROM teams t WHERE NOT EXISTS (SELECT 1 FROM players p WHERE p.team = t.id);
----
name
green

SELECT t.name, (SELECT max(score) FROM players p WHERE p.team = t.id) AS best, (SELECT count(*) FROM players p WHERE p.team = t.id) AS n FROM teams t ORDER BY t.id;
----
name | best | n
red | 20 | 2
blue | 30 | 1
green | NULL | 0

SELECT p.name FROM players p WHERE p.score > (SELECT avg(q.score) FROM players q WHERE q.team = p.team);
----
name
b

SELECT a.name, b.name FROM players a JOIN players b ON a.team = b.team AND a.id < b.id;
----
name | name
a | b

SELECT p.name, t.name FROM players p LEFT JOIN teams t ON t.id = p.team AND t.name = 'red' ORDER BY p.id;
----
name | name
a | red
b | red
c | NULL
d | NULL
e | NULL

SELECT p.name FROM players p LEFT JOIN teams t ON t.id = p.team WHERE t.id IS NULL ORDER BY 1;
----
name
d
e

SELECT x.n, p.name FROM (SELECT team, count(*) AS n FROM players GROUP BY team) x JOIN players p ON p.team = x.team ORDER BY p.id;
----
n | name
2 | a
2 | b
1 | c
1 | e

SELECT id FROM teams JOIN players ON teams.id = players.team;
----
error: Name error: column id is ambiguous
hint: write teams.id or players.id

EXPLAIN SELECT t.name, p.name FROM teams t JOIN players p ON p.team = t.id WHERE p.id = 3;
----
plan
Hash Join t.id = p.team  (cost 2.6, about 1 rows)
  -> Table Scan teams AS t, only where the join has t.id  (cost 1.1, about 1 rows)
  -> Primary Key Lookup players AS p: id = 3  (cost 1.5, about 1 rows)
