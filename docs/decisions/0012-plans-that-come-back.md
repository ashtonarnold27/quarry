# 12. Plans that come back

**Problem.** To plan a small query takes longer than to run it. A lookup by key took 6.9 µs, and 6 of them went into reading and planning. A program that prepares its statements pays that once, but many programs send texts, each with another number in it.

**Decision.** A connection remembers the last 100 statements by their text, with `$1`, `$2` and so on in place of the numbers and texts that something is compared with. When a statement of the same shape comes again, its plan is ready. A lookup by key now takes 1.2 µs, and SQLite, which reads and plans the text again, takes 2.2 µs.

Two questions decide whether that is allowed.

**Does it mean the same?** Not every value can be taken out. In `ORDER BY 1`, `LIMIT 10` or `SELECT a = 1`, which names its column after the text, the value is part of the meaning. So only values after `=`, `<`, `>` and their kin count, and only in a condition. Finding them must be cheap, so it looks at characters and not at a syntax tree, and gives up at anything unusual, such as a comment. The names and the types of the result must also be those of the original.

**Is the plan good for all values?** This is where other databases get into trouble: a plan that was made for a rare value reads half the table for a common one. A plan is kept only if

- it costs no more than the plan for the values at hand, which can use a partial index or the range of a `LIKE`, and
- every index that depends on a value is entered with *equal* values, which are few whatever they are. The statistics know the most common value of each column. If that one has more than 100 rows and more than 2% of the table, the query is planned each time.

A range such as `day > $1` can match one row or all of them, so it is always planned anew if an index is in play.

**Why at the second time.** Most statements never come back. The first time costs only a note of the text. The second time plans twice, once with the values and once without, and compares.

**How it is checked.** [A test](../../crates/quarry/tests/again.rs) sends 7,000 statements out of 16 shapes with random values to two databases, one of which always starts from nothing, while indexes, columns and statistics come and go. Results and error messages must be equal.

**What stays slow.** The first statement of each kind, and joins of several tables whose plan really depends on the value.
