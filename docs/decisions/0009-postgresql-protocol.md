# 9. Speaking PostgreSQL's protocol

**Problem.** A database that only Rust programs and one shell can use is hard to try out and hard to compare.

**Options.**

- *A C library*, as SQLite has. Every language can load one, but each needs its own binding, and it means `unsafe` code.
- *HTTP with JSON.* A few hours of work, and then nothing that exists can talk to it.
- *The protocol of PostgreSQL.* It is documented, stable since 2003, and every language has a driver for it.

**Decision.** `quarry serve` speaks version 3 of PostgreSQL's protocol. `psql`, psycopg, SQLAlchemy, asyncpg, node-postgres and `pgbench` work without knowing what they talk to. The server is a crate of its own, so the engine stays free of it. It uses threads and blocking reads, one thread for each client. That is enough for some hundred clients and can be read from top to bottom.

**What the engine had to learn.** A driver asks which types the parameters of a statement have before it sends their values. So the binder can now work without values and note what each parameter is compared with or stored in. The other new part is a switch that stops a running statement from another thread.

**Drivers ask PostgreSQL about itself.** SQLAlchemy looks in `pg_class` before it creates a table, and psycopg looks for types from extensions. A full copy of PostgreSQL's catalog would be far more work than the server itself. The server recognizes the few questions that common tools always ask and answers those. Anything else about the catalog is an error with a hint at `quarry_tables`.

**What differs from PostgreSQL.** An error ends only the statement and not the whole transaction, as in SQLite. Every transaction is serializable, so weaker levels are accepted and get more than they asked for. A program must be ready for error `40001`, which means "run it again", as it must be with PostgreSQL at that level.

**Cost.** There are no passwords and no encryption. The shell therefore only listens on addresses of the same machine.
