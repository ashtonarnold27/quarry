-- Arrays as values, their functions, and rows made of them.
CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, tags TEXT[], votes INTEGER[] DEFAULT '{}', CHECK (cardinality(tags) < 4));
----
Created table posts

INSERT INTO posts VALUES (1, 'Trees', ARRAY['storage', 'index'], '{5, 3}'), (2, 'Joins', '{planner,"hash join",NULL}', ARRAY[4]), (3, 'Drafts', NULL, NULL);
----
3 rows changed

INSERT INTO posts (id, title, tags) VALUES (4, 'Notes', '{}');
----
1 row changed

SELECT * FROM posts;
----
id | title | tags | votes
1 | Trees | {storage,index} | {5,3}
2 | Joins | {planner,"hash join",NULL} | {4}
3 | Drafts | NULL | NULL
4 | Notes | {} | {}

SELECT title FROM posts WHERE 'index' = ANY (tags);
----
title
Trees

SELECT title FROM posts WHERE tags @> ARRAY['planner'] OR tags && ARRAY['index', 'log'];
----
title
Trees
Joins

SELECT id FROM posts WHERE id = ANY (ARRAY[1, 3]) ORDER BY id;
----
id
1
3

EXPLAIN SELECT title FROM posts WHERE id = ANY ('{1,3}');
----
plan
Primary Key Lookup posts: id = 1 or id = 3  (cost 1.6, about 2 rows)

SELECT id, unnest(tags) AS tag FROM posts ORDER BY id, tag;
----
id | tag
1 | index
1 | storage
2 | NULL
2 | hash join
2 | planner

SELECT tag, count(*) FROM posts, unnest(tags) AS tag GROUP BY tag ORDER BY tag;
----
tag | count
NULL | 1
hash join | 1
index | 1
planner | 1
storage | 1

SELECT p.id, t.tag, t.place FROM posts AS p LEFT JOIN unnest(p.tags) WITH ORDINALITY AS t (tag, place) ON TRUE ORDER BY 1, 3;
----
id | tag | place
1 | storage | 1
1 | index | 2
2 | planner | 1
2 | hash join | 2
2 | NULL | 3
3 | NULL | NULL
4 | NULL | NULL

SELECT *, unnest(votes) AS vote FROM posts ORDER BY vote;
----
id | title | tags | votes | vote
1 | Trees | {storage,index} | {5,3} | 3
2 | Joins | {planner,"hash join",NULL} | {4} | 4
1 | Trees | {storage,index} | {5,3} | 5

SELECT array_agg(title ORDER BY id DESC) AS titles, array_agg(DISTINCT cardinality(votes)) AS counts FROM posts;
----
titles | counts
{Notes,Drafts,Joins,Trees} | {2,1,NULL,0}

SELECT ARRAY(SELECT title FROM posts WHERE votes IS NOT NULL ORDER BY title) AS titles, ARRAY(SELECT 1 WHERE FALSE) AS none;
----
titles | none
{Joins,Notes,Trees} | {}

SELECT id, votes[1] AS first, votes[2:9] AS rest, votes || 1 AS more, 0 || votes AS less, votes || '{8,9}' AS both FROM posts;
----
id | first | rest | more | less | both
1 | 5 | {3} | {5,3,1} | {0,5,3} | {5,3,8,9}
2 | 4 | {} | {4,1} | {0,4} | {4,8,9}
3 | NULL | NULL | {1} | {0} | {8,9}
4 | NULL | {} | {1} | {0} | {8,9}

UPDATE posts SET votes = array_append(votes, 7) WHERE id IN (1, 3) RETURNING id, votes;
----
id | votes
1 | {5,3,7}
3 | {7}

CREATE INDEX posts_votes ON posts (votes DESC);
----
Created index posts_votes

SELECT id, votes FROM posts WHERE votes > ARRAY[4] ORDER BY votes DESC;
----
id | votes
3 | {7}
1 | {5,3,7}

SELECT ARRAY[1, NULL] < ARRAY[1, 2] AS a, ARRAY[1] < ARRAY[1, 0] AS b, ARRAY[1, 2.5] = '{1.0,2.50}' AS c, ARRAY[1] = ARRAY[1.0] AS d;
----
a | b | c | d
false | true | true | true

SELECT array_to_string(ARRAY['a', NULL, 'b'], '-'), array_to_string(ARRAY[1, NULL], '-', '?'), string_to_array('a,b,,c', ',', ''), string_to_array('abc', NULL);
----
array_to_string | array_to_string | string_to_array | string_to_array
a-b | 1-? | {a,b,NULL,c} | {a,b,c}

SELECT array_position(ARRAY[7, 8], 8), array_remove(ARRAY[1, 2, 1], 1), array_length('{}'::int[], 1), cardinality('{}'::int[]), typeof(ARRAY[DATE '2024-01-01']);
----
array_position | array_remove | array_length | cardinality | typeof
2 | {2} | NULL | 0 | DATE[]

SELECT '{1, 2}'::int[]::text[], ARRAY['1', '2']::real[], ARRAY[]::boolean[], '{"a \"b\"", "null", null}'::text[];
----
'{1, 2}' | array | '{}' | '{"a \"b\"", "null", null}'
{1,2} | {1.0,2.0} | {} | {"a \"b\"","null",NULL}

SELECT 3 < ANY (ARRAY[1, 5]) AS a, 3 < ALL (ARRAY[1, 5]) AS b, 3 = ANY ('{1,NULL}'::int[]) AS c, NULL <> ALL ('{}'::int[]) AS d;
----
a | b | c | d
true | false | NULL | true

SELECT 'a%b' LIKE 'a!%b' ESCAPE '!' AS a, 'axb' LIKE 'a!%b' ESCAPE '!' AS b;
----
a | b
true | false

SELECT -1::numeric AS a, generate_series(1, 2) AS b;
----
a | b
-1 | 1
-1 | 2

INSERT INTO posts VALUES (5, 'Many', '{a,b,c,d}', '{}');
----
error: Constraint failed: a row of posts does not satisfy CHECK (cardinality(tags) < 4)

INSERT INTO posts VALUES (5, 'Wrong', '{a', '{}');
----
error: Type error: column tags has type TEXT[], but the value is TEXT
hint: arrays are written as ARRAY[1, 2] or '{1,2}'

SELECT ARRAY[1, 'x'];
----
error: Type error: 'x' cannot stand for a value of type INTEGER

SELECT ARRAY[ARRAY[1]];
----
error: Not supported: an array cannot hold arrays

SELECT ARRAY[1, DATE '2024-01-01'];
----
error: Type error: INTEGER and DATE do not go together
hint: convert one of them with CAST(… AS …)

SELECT id FROM posts WHERE 1 = ANY (tags);
----
error: Type error: TEXT and INTEGER do not go together
hint: convert one of them with CAST(… AS …)

SELECT unnest(title) FROM posts;
----
error: Type error: unnest() needs an array, not TEXT

SELECT cardinality(5);
----
error: Type error: cardinality() needs an array, not INTEGER

CREATE VIEW popular AS SELECT id FROM posts WHERE votes @> ARRAY[5] AND NOT 1 = ANY (votes);
----
Created view popular

SELECT * FROM popular;
----
id
1
