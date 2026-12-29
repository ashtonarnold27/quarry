\set a random(1, 500000)
\set d random(-5000, 5000)
UPDATE accounts SET balance = balance + :d WHERE id = :a;
