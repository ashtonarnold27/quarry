# 8. The same engine in the browser

**Problem.** People should be able to try the database without installing anything, and running a server costs money and care.

**Decision.** Compile the engine to WebAssembly. There is one code base, and the page runs exactly what the tests test. This is where the lack of dependencies pays off: nothing in the engine assumes an operating system. Files, the clock and threads are all behind small seams.

**In a worker.** The engine runs in a Web Worker and is spoken to in messages. The page stays smooth during a slow query. A query that never ends can be stopped: the page ends the worker, starts a new one, and opens a copy of the file and the log that it took after the last change. That is the ordinary crash recovery, put to daily use.

**Limits.** A tab that runs out of memory cannot be saved from within. So operators keep count of the rows they hold, and a query ends with an error at 512 MB or after looking at 50 million rows. In the native library both limits are off unless they are set.

**JSON in between.** Each call gives one JSON document. Bindings for every struct would be faster, but results are small, the shape is easy to read in one [TypeScript file](../../web/src/engine/types.ts), and `JSON.parse` is very fast.

**Seeing without disturbing.** The engine never knows that it is watched. Plans, measurements and events are recorded only if asked for, through the same interface that `EXPLAIN ANALYZE` uses.

**Cost.** The browser's database lives in memory. It is saved by downloading the file, which the command line shell can then open.
