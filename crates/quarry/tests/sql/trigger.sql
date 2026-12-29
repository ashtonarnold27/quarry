CREATE TABLE stock (id INTEGER PRIMARY KEY, name TEXT UNIQUE, left_over INTEGER NOT NULL);
CREATE TABLE sales (id INTEGER PRIMARY KEY, item INTEGER REFERENCES stock ON DELETE CASCADE, count INTEGER, price NUMERIC(8, 2));
CREATE TABLE journal (id INTEGER PRIMARY KEY, what TEXT);
INSERT INTO stock VALUES (1, 'Lamp', 5), (2, 'Chair', 3);
CREATE TRIGGER sale AFTER INSERT ON sales FOR EACH ROW BEGIN
  UPDATE stock SET left_over = left_over - NEW.count WHERE id = NEW.item;
  INSERT INTO journal (what) VALUES ('sold ' || NEW.count || ' for ' || coalesce(NEW.price::text, 'nothing'));
END;
CREATE TRIGGER sold_out AFTER UPDATE OF left_over ON stock WHEN NEW.left_over < 0 BEGIN
  SELECT RAISE(ABORT, 'there are only ' || OLD.left_over || ' left of ' || NEW.name);
END;
CREATE TRIGGER journal_sales AFTER UPDATE OR DELETE ON sales BEGIN
  INSERT INTO journal (what) SELECT 'sale ' || OLD.id || CASE WHEN NEW.id IS NULL THEN ' is gone' ELSE ' changed' END;
END;
----
Created table stock
Created table sales
Created table journal
2 rows changed
Created trigger sale
Created trigger sold_out
Created trigger journal_sales

INSERT INTO sales VALUES (1, 1, 2, 10), (2, 2, 1, NULL), (3, 1, 1, 9.5) RETURNING id;
----
id
1
2
3

SELECT * FROM stock;
----
id | name | left_over
1 | Lamp | 2
2 | Chair | 2

SELECT * FROM journal;
----
id | what
1 | sold 2 for 10.00
2 | sold 1 for nothing
3 | sold 1 for 9.50

INSERT INTO sales VALUES (4, 2, 1, 5), (5, 2, 7, 5);
----
error: Constraint failed: there are only 1 left of Chair
hint: this happened in trigger sold_out

SELECT (SELECT count(*) FROM sales) AS sales, (SELECT count(*) FROM journal) AS notes, left_over FROM stock WHERE id = 2;
----
sales | notes | left_over
3 | 3 | 2

UPDATE sales SET count = 9 WHERE id = 2;
----
1 row changed

DELETE FROM stock WHERE id = 1;
----
1 row changed

SELECT what FROM journal ORDER BY id;
----
what
sold 2 for 10.00
sold 1 for nothing
sold 1 for 9.50
sale 2 changed
sale 1 is gone
sale 3 is gone

UPDATE stock SET name = 'Stool' WHERE id = 2;
----
1 row changed

ALTER TABLE stock RENAME COLUMN left_over TO remaining;
----
error: Name error: trigger sale would stop working: table stock has no column left_over
hint: drop trigger sale first, and create it again after

ALTER TABLE stock DROP COLUMN name;
----
error: Constraint failed: a UNIQUE constraint of stock uses name

ALTER TABLE stock ADD COLUMN colour TEXT;
----
Added column colour to stock

ALTER TABLE stock RENAME TO goods;
----
error: Name error: trigger sale would stop working: there is no table stock
hint: drop trigger sale first, and create it again after

ALTER TABLE sales RENAME TO orders;
----
Renamed table sales to orders

SELECT name, table_name, sql FROM quarry_triggers ORDER BY name;
----
name | table_name | sql
journal_sales | orders | CREATE TRIGGER journal_sales AFTER UPDATE OR DELETE ON orders FOR EACH ROW BEGIN INSERT INTO journal (what) SELECT 'sale ' || old.id || CASE WHEN new.id IS NULL THEN ' is gone' ELSE ' changed' END; END
sale | orders | CREATE TRIGGER sale AFTER INSERT ON orders FOR EACH ROW BEGIN UPDATE stock SET left_over = left_over - new.count WHERE id = new.item; INSERT INTO journal (what) VALUES ('sold ' || new.count || ' for ' || coalesce(CAST(new.price AS TEXT), 'nothing')); END
sold_out | stock | CREATE TRIGGER sold_out AFTER UPDATE OF left_over ON stock FOR EACH ROW WHEN (new.left_over < 0) BEGIN SELECT raise('there are only ' || old.left_over || ' left of ' || new.name); END

DROP TRIGGER sale;
----
Dropped trigger sale

DROP TRIGGER sale;
----
error: Name error: there is no trigger sale

DROP TRIGGER IF EXISTS sale;
----
There was no trigger sale

INSERT INTO sales VALUES (10, 2, 100, 1);
----
error: Name error: there is no table sales

SELECT * FROM stock;
----
id | name | left_over | colour
2 | Stool | 2 | NULL

CREATE TRIGGER journal_sales AFTER DELETE ON journal BEGIN SELECT 1; END;
----
error: Name error: there is already a trigger named journal_sales

CREATE TRIGGER IF NOT EXISTS journal_sales AFTER DELETE ON journal BEGIN SELECT 1; END;
----
Trigger journal_sales exists already

CREATE TRIGGER a AFTER INSERT ON journal BEGIN SELECT OLD.id; END;
----
error: Name error: a trigger for INSERT has no OLD row

CREATE TRIGGER a AFTER DELETE ON journal BEGIN SELECT NEW.id; END;
----
error: Name error: a trigger for DELETE has no NEW row

CREATE TRIGGER a AFTER INSERT ON journal BEGIN SELECT NEW.wat; END;
----
error: Name error: table journal has no column wat
hint: did you mean what?

CREATE TRIGGER a AFTER INSERT ON journal BEGIN INSERT INTO nowhere VALUES (1); END;
----
error: Name error: there is no table nowhere

CREATE TRIGGER a AFTER INSERT ON journal BEGIN DROP TABLE stock; END;
----
error: Syntax error: expected SELECT, INSERT, UPDATE, DELETE or END, found 'DROP'

CREATE TRIGGER a BEFORE INSERT ON journal BEGIN SELECT 1; END;
----
error: Not supported: a trigger runs AFTER the change
hint: a CHECK or a DEFAULT may do what you want

CREATE TRIGGER a AFTER INSERT ON journal WHEN (SELECT true) BEGIN SELECT 1; END;
----
error: Not supported: WHEN cannot contain a subquery
hint: put it into the WHERE of a statement of the trigger

CREATE TABLE steps (n INTEGER);
CREATE TRIGGER next AFTER INSERT ON steps WHEN NEW.n < 10 BEGIN INSERT INTO steps VALUES (NEW.n + 1); END;
INSERT INTO steps VALUES (1);
----
Created table steps
Created trigger next
1 row changed

SELECT count(*), max(n) FROM steps;
----
count | max
10 | 10

DROP TRIGGER next ON steps;
CREATE TRIGGER next AFTER INSERT ON steps BEGIN INSERT INTO steps VALUES (NEW.n + 1); END;
----
Dropped trigger next
Created trigger next

INSERT INTO steps VALUES (1);
----
error: Runtime error: triggers set each other off more than 32 times
hint: a WHEN can end that

SELECT count(*) FROM steps;
----
count
10

CREATE TABLE seen (n INTEGER PRIMARY KEY, times INTEGER);
CREATE TRIGGER count_it AFTER INSERT ON seen BEGIN SELECT 1; END;
DROP TRIGGER next;
CREATE TRIGGER next AFTER INSERT ON steps BEGIN
  INSERT INTO seen VALUES (NEW.n, 1) ON CONFLICT (n) DO UPDATE SET times = seen.times + 1 WHERE NEW.n > 1;
  DELETE FROM seen WHERE n = NEW.n - 2;
END;
INSERT INTO steps VALUES (1), (1), (2), (2), (3), (3), (3);
----
Created table seen
Created trigger count_it
Dropped trigger next
Created trigger next
7 rows changed

SELECT * FROM seen ORDER BY n;
----
n | times
2 | 2
3 | 3

SELECT raise('stop here');
----
error: Constraint failed: stop here

DROP TABLE stock;
----
error: Constraint failed: orders has a foreign key to stock
hint: drop orders first

DROP TABLE steps;
SELECT name FROM quarry_triggers ORDER BY name;
----
Dropped table steps
name
count_it
journal_sales
sold_out
