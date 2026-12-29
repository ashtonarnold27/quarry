CREATE TABLE branches (id INTEGER PRIMARY KEY, balance INTEGER NOT NULL);
CREATE TABLE tellers (id INTEGER PRIMARY KEY, branch INTEGER, balance INTEGER NOT NULL);
CREATE TABLE accounts (id INTEGER PRIMARY KEY, branch INTEGER, balance INTEGER NOT NULL, filler TEXT);
CREATE TABLE history (teller INTEGER, branch INTEGER, account INTEGER, delta INTEGER);
INSERT INTO branches SELECT x, 0 FROM generate_series(1, 10) AS s(x);
INSERT INTO tellers SELECT x, x % 10 + 1, 0 FROM generate_series(1, 100) AS s(x);
INSERT INTO accounts SELECT x, x % 10 + 1, 0, 'some text to fill the row, some text to fill the row' FROM generate_series(1, 500000) AS s(x);
ANALYZE;
