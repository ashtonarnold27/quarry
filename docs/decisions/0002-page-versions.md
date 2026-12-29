# 2. Versions of pages, not of rows

**Problem.** A report that reads the whole database should not stop a payment, and should not see half of it.

**Options.**

- *Locks*: simple to explain, but readers and writers wait for each other, and deadlocks appear.
- *Versions of rows*, as in PostgreSQL: many writers at once. Each row carries the transactions that made and ended it, indexes point at versions, and dead versions must be collected later. Serializable isolation needs more machinery on top.
- *Versions of pages*: the log already holds them, since every commit appends whole pages.

**Decision.** Versions of pages, with one writer at a time. A transaction remembers the newest commit when it starts. For each page it reads the newest version that is not newer than that. Commits add versions and never change one, so a reader needs no lock.

**Serializable for free.** A transaction may start to write only if its snapshot is still the newest. If another one has committed since, it gets a `Conflict` and has to start again. So a writer always works on the present state, and the histories are the same as if transactions had run one after another. There is no lost update and no write skew.

A transaction that has not read anything yet has nothing to lose. When it gets its turn to write, it moves on to the newest commit instead of failing. This covers every single statement outside a transaction, and all transactions that begin with a change.

**Cost.** Two writers cannot work at the same time, even on different tables. For an embedded database, where a write takes less than a millisecond, that is a good trade. For a server it is the main limit: with 16 clients that all write, PostgreSQL does [four times as much](../performance.md).
