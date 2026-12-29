# 3. One tree for everything

**Problem.** Tables, indexes and the catalog all need to be stored, searched and scanned in order.

**Decision.** One B+tree implementation that maps bytes to bytes and knows nothing of types.

- A table maps row ids to records. An `INTEGER PRIMARY KEY` *is* the row id, so it needs no index.
- An index maps its columns followed by the row id to nothing. The row id makes every key unique, so duplicates need no special case.
- The catalog maps names to the SQL that made each object. Opening a database parses its own definitions, so there is no second format that could disagree.

**Keys that sort as bytes.** The [key encoding](../../crates/quarry/src/codec.rs) turns values into bytes whose plain comparison gives the SQL order: integers get their sign bit flipped, reals are adjusted for negative numbers, texts end in a marker that sorts below any character. Sorting in the executor uses the same encoding, so it compares bytes too.

**The root never moves.** When a root splits, its content moves into new pages and the root stays where it is. The catalog can then refer to a tree by page number for good.

**Other options.** A heap file with indexes that point into it makes changes to large rows cheaper, but needs its own map of free space, and each lookup by key takes an extra step. A log-structured merge tree writes faster and reads slower, and needs compaction in the background, which does not suit a browser tab.

**Cost.** A lookup through an index searches two trees: the index, then the table. An index that holds all needed columns avoids the second one, and the planner knows that.
