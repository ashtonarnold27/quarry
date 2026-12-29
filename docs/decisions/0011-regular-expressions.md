# 11. Regular expressions that never get slow

**Problem.** Most regular expression libraries try one way to match after another. For some patterns the number of ways doubles with each character: `(a*)*b` on thirty letters `a` takes minutes. In a database, anyone who can send a query could stop it that way.

**Decision.** Turn a pattern into an automaton, and never go back in the text. [`crates/quarry/src/regex`](../../crates/quarry/src/regex) does it in three steps:

1. **A program.** The pattern becomes a small program after [Thompson](https://dl.acm.org/doi/10.1145/363347.363387), which can be in many places at once. `x{2,4}` is written out as copies.
2. **A table that is built on the way.** A set of places that came up before is a state with a number. Once the step from a state with a character is known, it is one look into a table. Characters that the pattern does not tell apart share a column. If the table gets too large, it starts again from nothing, so memory has a limit too.
3. **The other direction.** To find *where* matches are, the same pattern runs backwards once over the text and marks every place where a match can begin. Going forwards from there gives the end.

**The groups.** PostgreSQL follows POSIX and not Perl: the match is as long as possible, and `(a|ab)(c|bcd)` splits `abcd` after `ab`, though `a` comes first in the pattern. A part that begins earlier has the say. This is worked out only when somebody asks for a group, from the outside in: the rest of the pattern runs backwards to see where a part may end, and the part takes the longest of these, or the shortest if it was written with `*?`.

**The planner knows them.** `name ~ '^Smi'` begins with plain letters, so an index on `name` is read from `Smi` to `Smj`. To guess how many rows match, the pattern is tried on the values that `ANALYZE` kept.

**How it is checked.** [Against PostgreSQL](../testing.md#random-work-against-postgresql), with 80,000 random patterns. That turned up rules that are written nowhere, such as what a group holds when it matched nothing in the last round. [A test](../../crates/quarry/tests/regex.rs) also runs the patterns that are known to stop other libraries on 200,000 characters.

**Speed.** 300,000 texts of 50 characters, in milliseconds on one core:

| | Quarry | PostgreSQL 16 |
| --- | ---: | ---: |
| `t ~ 'user\d+7@mail(1\|2)5\.'` | 110 | 346 |
| `t ~* 'MAIL42.*-05-'` | 88 | 237 |
| `t ~ '(foo\|bar)+$'` | 142 | 124 |
| `regexp_replace(t, '\d', '', 'g')` | 187 | 1184 |
| `regexp_replace` with three groups | 358 | 807 |

**Cost.** `\1` inside a pattern cannot be done this way, since what it stands for is not known in advance, and neither is looking ahead or behind there. Finding every match, or its groups, can take time that grows with the square of the text in the worst case. Only the question whether there is a match has the strict limit.
