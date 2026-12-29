CREATE TABLE parts (id INTEGER PRIMARY KEY, code TEXT UNIQUE NOT NULL, price NUMERIC(8, 2) DEFAULT 1.5, twice NUMERIC GENERATED ALWAYS AS (price * 2) STORED, CHECK (price > 0));
CREATE TABLE "Odd one" (part INTEGER REFERENCES parts ON DELETE CASCADE, day DATE, at TIMESTAMP, PRIMARY KEY (part, day));
CREATE INDEX by_price ON parts (price DESC, lower(code)) WHERE price > 5;
CREATE VIEW dear AS SELECT id, price * 2 AS double FROM parts WHERE price > 100;
CREATE TRIGGER clean AFTER DELETE ON parts BEGIN DELETE FROM "Odd one" WHERE part = OLD.id; END;
----
Created table parts
Created table Odd one
Created index by_price
Created view dear
Created trigger clean

SELECT relname, relkind, relnatts, relchecks, relhastriggers FROM pg_catalog.pg_class ORDER BY relname;
----
relname | relkind | relnatts | relchecks | relhastriggers
Odd one | r | 3 | 0 | true
Odd one_pkey | i | 2 | 0 | false
by_price | i | 2 | 0 | false
dear | v | 0 | 0 | false
parts | r | 4 | 1 | true
parts_code_key | i | 1 | 0 | false
parts_pkey | i | 1 | 0 | false

SELECT c.relname, a.attnum, a.attname, format_type(a.atttypid, a.atttypmod) AS type, a.attnotnull, a.attgenerated FROM pg_attribute AS a JOIN pg_class AS c ON c.oid = a.attrelid WHERE c.relkind <> 'i' ORDER BY 1, 2;
----
relname | attnum | attname | type | attnotnull | attgenerated
Odd one | 1 | part | bigint | true | 
Odd one | 2 | day | date | true | 
Odd one | 3 | at | timestamp without time zone | false | 
dear | 1 | id | bigint | false | 
dear | 2 | double | numeric | false | 
parts | 1 | id | bigint | true | 
parts | 2 | code | text | true | 
parts | 3 | price | numeric(8,2) | false | 
parts | 4 | twice | numeric | false | s

SELECT conrelid::regclass, contype, conname, pg_get_constraintdef(oid) AS sql, confrelid::regclass AS parent FROM pg_constraint ORDER BY conname;
----
regclass | contype | conname | sql | parent
Odd one | f | Odd one_part_fkey | FOREIGN KEY (part) REFERENCES parts(id) ON DELETE CASCADE | parts
Odd one | p | Odd one_pkey | PRIMARY KEY (part, day) | NULL
parts | c | parts_check | CHECK (price > 0) | NULL
parts | u | parts_code_key | UNIQUE (code) | NULL
parts | p | parts_pkey | PRIMARY KEY (id) | NULL

SELECT indexname, indexdef FROM pg_indexes ORDER BY 1;
----
indexname | indexdef
Odd one_pkey | CREATE UNIQUE INDEX "Odd one_pkey" ON public."Odd one" USING btree (part, day)
by_price | CREATE INDEX by_price ON public.parts USING btree (price DESC, lower(code)) WHERE (price > 5)
parts_code_key | CREATE UNIQUE INDEX parts_code_key ON public.parts USING btree (code)
parts_pkey | CREATE UNIQUE INDEX parts_pkey ON public.parts USING btree (id)

SELECT pg_get_viewdef('dear'::regclass) AS view, pg_get_triggerdef(oid) AS trigger FROM pg_trigger;
----
view | trigger
 SELECT id, price * 2 AS double FROM parts WHERE price > 100; | CREATE TRIGGER clean AFTER DELETE ON parts FOR EACH ROW BEGIN DELETE FROM "Odd one" WHERE part = old.id; END

SELECT adrelid::regclass, adnum, pg_get_expr(adbin, adrelid) AS value FROM pg_attrdef;
----
regclass | adnum | value
parts | 3 | 1.5
parts | 4 | price * 2

SELECT * FROM information_schema.tables;
----
table_catalog | table_schema | table_name | table_type
quarry | public | Odd one | BASE TABLE
quarry | public | parts | BASE TABLE
quarry | public | dear | VIEW

SELECT table_name, column_name, ordinal_position AS at, column_default, is_nullable, data_type, numeric_precision AS digits, numeric_scale AS places, generation_expression AS made FROM information_schema.columns;
----
table_name | column_name | at | column_default | is_nullable | data_type | digits | places | made
Odd one | part | 1 | NULL | NO | bigint | NULL | NULL | NULL
Odd one | day | 2 | NULL | NO | date | NULL | NULL | NULL
Odd one | at | 3 | NULL | YES | timestamp without time zone | NULL | NULL | NULL
parts | id | 1 | NULL | NO | bigint | NULL | NULL | NULL
parts | code | 2 | NULL | NO | text | NULL | NULL | NULL
parts | price | 3 | 1.5 | YES | numeric | 8 | 2 | NULL
parts | twice | 4 | NULL | YES | numeric | NULL | NULL | price * 2
dear | id | 1 | NULL | YES | bigint | NULL | NULL | NULL
dear | double | 2 | NULL | YES | numeric | NULL | NULL | NULL

SELECT * FROM information_schema.table_constraints JOIN information_schema.key_column_usage USING (constraint_schema, constraint_name, table_schema, table_name) ORDER BY constraint_name, ordinal_position;
----
constraint_schema | constraint_name | table_schema | table_name | constraint_type | column_name | ordinal_position
public | Odd one_part_fkey | public | Odd one | FOREIGN KEY | part | 1
public | Odd one_pkey | public | Odd one | PRIMARY KEY | part | 1
public | Odd one_pkey | public | Odd one | PRIMARY KEY | day | 2
public | parts_code_key | public | parts | UNIQUE | code | 1
public | parts_pkey | public | parts | PRIMARY KEY | id | 1

SELECT count(*) FROM public.parts;
----
count
0

INSERT INTO public.parts (id, code) VALUES (1, 'a');
SELECT public.parts.code, parts.id::pg_catalog.text AS id FROM public.parts WHERE code OPERATOR(pg_catalog.~) '^a' COLLATE pg_catalog."default";
----
1 row changed
code | id
a | 1

SELECT code COLLATE "sv_SE" FROM parts;
----
error: Not supported: there is no order sv_SE

SELECT E'a\tb\'c''d\\ \x41 \u00e9' AS text, e'' AS nothing;
----
text | nothing
a	b'c'd\ A é | 

SELECT E'a\'b;
----
error: Syntax error: this text has no closing quote

SELECT 5 = '5' AS five, '2.50' = 2.5 AS half, 't' = TRUE AS yes, 3 IN ('1', '3') AS three, 7 BETWEEN '1' AND '9' AS seven;
----
five | half | yes | three | seven
true | true | true | true | true

SELECT 5 = 'five';
----
error: Type error: 'five' cannot stand for a value of type INTEGER

SELECT 3 = ANY (ARRAY[1, 3]) AS a, 3 <> ALL (ARRAY[1, 3]) AS b, 3 > ANY (ARRAY[1, 9]) AS c, 3 > ALL (ARRAY[1, 9]) AS d, 3 = ANY (ARRAY[1, NULL]) AS e;
----
a | b | c | d | e
true | false | true | false | NULL

SELECT * FROM pg_catalog.pg_nothing;
----
error: Name error: there is no table pg_nothing

SELECT pg_nothing(1);
----
error: Name error: there is no function pg_nothing
