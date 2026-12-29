\set a random(1, 500000)
\set b random(1, 10)
\set t random(1, 100)
\set d random(-5000, 5000)
BEGIN;
UPDATE accounts SET balance = balance + :d WHERE id = :a;
SELECT balance FROM accounts WHERE id = :a;
UPDATE tellers SET balance = balance + :d WHERE id = :t;
UPDATE branches SET balance = balance + :d WHERE id = :b;
INSERT INTO history VALUES (:t, :b, :a, :d);
COMMIT;
