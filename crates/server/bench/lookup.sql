\set id random(1, 500000)
SELECT balance FROM accounts WHERE id = :id;
