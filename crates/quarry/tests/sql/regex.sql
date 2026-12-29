CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, mail TEXT, phone TEXT);
INSERT INTO people VALUES (1, 'Ada Lovelace', 'ada@analytical.org', '+44 20 7946 0001'), (2, 'Grace Hopper', 'grace.hopper@navy.mil', '555-0199'), (3, 'Édith Piaf', NULL, 'none'), (4, 'alan turing', 'alan@bletchley', '020 7946 0999');
----
Created table people
4 rows changed

SELECT name FROM people WHERE name ~ '^[A-Z]\w+ [A-Z]\w+$';
----
name
Ada Lovelace
Grace Hopper

SELECT name FROM people WHERE name ~* '^a' AND name !~ 'ing$';
----
name
Ada Lovelace

SELECT name, mail !~* '\.(org|MIL)$' AS other FROM people;
----
name | other
Ada Lovelace | false
Grace Hopper | false
Édith Piaf | NULL
alan turing | true

SELECT regexp_replace(name, '(\w+) (\w+)', '\2, \1') AS sorted, regexp_replace(phone, '\D', '', 'g') AS digits FROM people;
----
sorted | digits
Lovelace, Ada | 442079460001
Hopper, Grace | 5550199
Piaf, Édith | 
turing, alan | 02079460999

SELECT regexp_substr(mail, '@(\w+)', 1, 1, '', 1) AS host, regexp_instr(mail, '@') AS at, regexp_count(phone, '\d+') AS numbers FROM people;
----
host | at | numbers
analytical | 4 | 4
navy | 13 | 2
NULL | NULL | 0
bletchley | 5 | 3

SELECT regexp_like('Line one
line two', '^line', 'n') AS second, regexp_like('Line one
line two', '^line') AS first, regexp_count('a1b22', '[0-9]', 3) AS later;
----
second | first | later
true | false | 2

SELECT regexp_replace('aaa', 'a{2}?', '[\&]'), regexp_replace('xaxbx', 'x(.*?)x', '<\1>'), regexp_replace('abcd', '(a|ab)(c|bcd)(d*)', '\1-\2-\3'), regexp_replace('banana', '(an)+', '\\');
----
regexp_replace | regexp_replace | regexp_replace | regexp_replace
[aa]a | <a>bx | ab-c-d | b\a

SELECT 'a' ~ NULL, NULL ~ 'a', 'a' ~ '', regexp_replace(NULL, 'a', 'b');
----
regexp_like | regexp_like | regexp_like | regexp_replace
NULL | NULL | true | NULL

SELECT 1 ~ 'a';
----
error: Type error: expected TEXT, found INTEGER

SELECT 'a' ~ '(';
----
error: Runtime error: invalid regular expression: a ( has no )

SELECT 'a' ~ 'a)';
----
error: Runtime error: invalid regular expression: a ) has no (

SELECT 'a' ~ '*a';
----
error: Runtime error: invalid regular expression: there is nothing to repeat

SELECT 'a' ~ '[b-a]';
----
error: Runtime error: invalid regular expression: the range b-a is backwards

SELECT 'a' ~ '[[:letters:]]';
----
error: Runtime error: invalid regular expression: there is no class letters

SELECT 'a' ~ 'a{3,2}';
----
error: Runtime error: invalid regular expression: the numbers in { } are not right

SELECT 'a' ~ 'a{256}';
----
error: Runtime error: invalid regular expression: something can be repeated 255 times at most

SELECT 'a' ~ '((a{255}){255}){255}';
----
error: Runtime error: the regular expression is too long

SELECT 'a' ~ '(a)\1';
----
error: Not supported: \1 in a regular expression

SELECT 'a' ~ 'a(?=b)';
----
error: Not supported: looking ahead or behind in a regular expression

SELECT 'a' ~ '\';
----
error: Runtime error: invalid regular expression: it ends with a backslash

SELECT regexp_like('a', 'a', 'z');
----
error: Runtime error: a regular expression has no option "z"

SELECT regexp_count('a', 'a', 0);
----
error: Runtime error: regexp_count does not take 0 here

CREATE INDEX by_name ON people (name);
INSERT INTO people SELECT n, 'person ' || n, NULL, NULL FROM generate_series(5, 3000) AS g(n);
ANALYZE;
----
Created index by_name
2996 rows changed
Analyzed 1 table

EXPLAIN SELECT id FROM people WHERE name ~ '^person 29\d+$';
----
plan
Index Only Lookup people using by_name: name >= 'person 29' AND name < 'person 2:'  (cost 3.5, about 4 rows)
   filter: regexp_like(name, '^person 29\d+$')

SELECT count(*), min(name), max(name) FROM people WHERE name ~ '^person 29\d+$';
----
count | min | max
110 | person 290 | person 2999

EXPLAIN SELECT id FROM people WHERE name ~ 'person|^Ada';
----
plan
Table Scan people  (cost 60.0, about 3007 rows)
   filter: regexp_like(name, 'person|^Ada')

SELECT NOT 'abc' ~ 'b' AS no, 'abc' ~ 'b' = true AS yes, 'abc' ~ 'a' || 'b' AS joined;
----
no | yes | joined
false | true | true

SELECT chr(233), ascii('é'), ascii(''), initcap('hello wORLD, it''s 3rd'), translate('12-34-5', '1-4', 'x'), length(chr(10));
----
chr | ascii | ascii | initcap | translate | length
é | 233 | 0 | Hello World, It'S 3rd | x235 | 1

SELECT chr(0);
----
error: Runtime error: there is no character 0

SELECT chr(55296);
----
error: Runtime error: there is no character 55296
