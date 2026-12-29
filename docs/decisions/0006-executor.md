# 6. Rows one at a time

**Options.**

- *Volcano*: each operator has a `next` that gives one row.
- *Vectors*: `next` gives about a thousand values of each column. Far less overhead per row, and the reason why DuckDB is fast at analysis.
- *Compile* each query to machine code. Fastest of all, and impossible inside a browser's sandbox without compiling to WebAssembly again.

**Decision.** Volcano. It fits storage by rows, stops early for a `LIMIT` without extra care, and has one more virtue here: "this operator passed on this row" is a thing that can be shown. The replay in the playground is a recording of real calls, not a drawing.

**What keeps it reasonable.** Names are resolved to positions before the first row, so running an expression never looks anything up. Rows decode only the columns that the plan needs. Sorts and hash tables compare encoded bytes.

**Cost.** Each row passes through several virtual calls. On scans this is most of the distance to SQLite, whose bytecode machine avoids making rows at all until the end. Vectors would be the next step.
