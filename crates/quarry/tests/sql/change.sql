CREATE TABLE accounts (id INTEGER PRIMARY KEY, owner TEXT NOT NULL UNIQUE, balance INTEGER NOT NULL DEFAULT 0 CHECK (balance >= 0));
----
Created table accounts

INSERT INTO accounts (owner, balance) VALUES ('ada', 100), ('bob', 50) RETURNING id, owner;
----
id | owner
1 | ada
2 | bob

INSERT INTO accounts (owner) VALUES ('cy') RETURNING *;
----
id | owner | balance
3 | cy | 0

INSERT INTO accounts (owner) VALUES ('ada');
----
error: Constraint failed: accounts.owner must be unique, and 'ada' exists

INSERT INTO accounts (id, owner) VALUES (1, 'dee');
----
error: Constraint failed: accounts.id must be unique, and 1 exists

INSERT INTO accounts (owner, balance) VALUES (NULL, 1);
----
error: Constraint failed: accounts.owner cannot be NULL

UPDATE accounts SET balance = balance - 60 WHERE owner IN ('ada', 'bob');
----
error: Constraint failed: a row of accounts does not satisfy CHECK (balance >= 0)

SELECT * FROM accounts;
----
id | owner | balance
1 | ada | 100
2 | bob | 50
3 | cy | 0

INSERT INTO accounts (owner, balance) VALUES ('ada', 5) ON CONFLICT (owner) DO UPDATE SET balance = accounts.balance + excluded.balance RETURNING balance;
----
balance
105

INSERT INTO accounts (owner, balance) VALUES ('ada', 5), ('eve', 7) ON CONFLICT DO NOTHING;
----
1 row changed

UPDATE accounts SET id = id + 1;
----
4 rows changed

SELECT id, owner FROM accounts ORDER BY id;
----
id | owner
2 | ada
3 | bob
4 | cy
5 | eve

UPDATE accounts SET owner = 'same';
----
error: Constraint failed: accounts.owner must be unique, and 'same' exists

DELETE FROM accounts WHERE balance = 0 RETURNING owner;
----
owner
cy

INSERT INTO accounts (owner, balance) SELECT owner || '2', balance * 2 FROM accounts;
----
3 rows changed

SELECT * FROM accounts;
----
id | owner | balance
2 | ada | 105
3 | bob | 50
5 | eve | 7
6 | ada2 | 210
7 | bob2 | 100
8 | eve2 | 14

BEGIN; DELETE FROM accounts; SELECT count(*) FROM accounts; ROLLBACK;
----
Began a transaction
6 rows changed
count
0
Rolled back

SELECT count(*) FROM accounts;
----
count
6

BEGIN; SAVEPOINT a; DELETE FROM accounts WHERE id < 4; ROLLBACK TO a; DELETE FROM accounts WHERE id = 2; COMMIT; SELECT count(*) FROM accounts;
----
Began a transaction
Set savepoint a
2 rows changed
Rolled back to a
1 row changed
Committed
count
5

COMMIT;
----
error: Transaction error: there is no open transaction
hint: start one with BEGIN

CREATE TABLE posts (id INTEGER PRIMARY KEY, author INTEGER REFERENCES accounts (id) ON DELETE CASCADE, parent INTEGER REFERENCES posts ON DELETE SET NULL, body TEXT);
----
Created table posts

INSERT INTO posts VALUES (1, 3, NULL, 'hi'), (2, 3, 1, 're'), (3, 5, 2, 're re');
----
3 rows changed

INSERT INTO posts VALUES (4, 99, NULL, 'x');
----
error: Constraint failed: posts.author refers to 99, which is not in accounts.id

UPDATE accounts SET id = 77 WHERE id = 3;
----
error: Constraint failed: 2 rows still refer to 3 in accounts through posts.author

DELETE FROM posts WHERE id = 1;
----
1 row changed

SELECT * FROM posts;
----
id | author | parent | body
2 | 3 | NULL | re
3 | 5 | 2 | re re

DELETE FROM accounts WHERE id = 3;
----
1 row changed

SELECT * FROM posts;
----
id | author | parent | body
3 | 5 | NULL | re re

DROP TABLE accounts;
----
error: Constraint failed: posts has a foreign key to accounts
hint: drop posts first

ALTER TABLE accounts RENAME COLUMN balance TO amount;
----
Renamed column balance to amount

ALTER TABLE accounts RENAME TO wallets;
----
Renamed table accounts to wallets

INSERT INTO wallets (owner, amount) VALUES ('zed', -1);
----
error: Constraint failed: a row of wallets does not satisfy CHECK (amount >= 0)

INSERT INTO posts VALUES (9, 1234, NULL, 'x');
----
error: Constraint failed: posts.author refers to 1234, which is not in wallets.id

ALTER TABLE wallets ADD COLUMN level TEXT DEFAULT 'basic';
----
Added column level to wallets

SELECT * FROM wallets;
----
id | owner | amount | level
5 | eve | 7 | basic
6 | ada2 | 210 | basic
7 | bob2 | 100 | basic
8 | eve2 | 14 | basic

CREATE VIEW rich AS SELECT owner, amount FROM wallets WHERE amount > 10;
----
Created view rich

SELECT * FROM rich;
----
owner | amount
ada2 | 210
bob2 | 100
eve2 | 14

ALTER TABLE wallets RENAME COLUMN amount TO cash;
----
error: Name error: view rich would stop working: there is no column amount
hint: drop view rich first, and create it again after

CREATE UNIQUE INDEX by_level ON wallets (level);
----
error: Constraint failed: wallets.level has a value more than once, so it cannot be unique

CREATE INDEX by_level ON wallets (level, owner);
----
Created index by_level

DROP INDEX by_level;
----
Dropped index by_level

DROP INDEX accounts_owner_key;
----
error: Constraint failed: a constraint of wallets needs index accounts_owner_key

ANALYZE;
----
Analyzed 2 tables

SELECT name FROM quarry_tables;
----
name
posts
wallets
rich

DROP VIEW rich;
----
Dropped view rich

DROP TABLE posts; DROP TABLE wallets;
----
Dropped table posts
Dropped table wallets
