"""Compares calculations with arrays with PostgreSQL.

Needs psql and a PostgreSQL server that may be written to by nobody else:

    quarry serve /tmp/empty.quarry
    python3 tools/arrays_against_postgres.py --postgres 5432 --quarry 5433
"""

import argparse
import random
import re

from against_postgres import answers

ITEMS = {
    "bigint": ["0", "1", "2", "3", "-1", "NULL"],
    "text": ["'a'", "'b'", "'a b'", "''", "'NULL'", "'{x}'", "'\"'", "'\\'", "'1'", "NULL"],
    "numeric": ["0.5", "1.0", "2.25", "-3.1", "NULL"],
    "boolean": ["true", "false", "NULL"],
    "date": ["'2024-02-29'", "'1999-12-31'", "NULL"],
    "timestamp": ["'2024-02-29 10:00:00'", "'1999-12-31 23:59:59.5'", "NULL"],
}
# The columns of the table that each type has.
COLUMNS = {"bigint": ["n", "m"], "text": ["t", "u"]}


def pick(options):
    return random.choice(options)


def item(ty, depth=0):
    if depth and ty == "bigint" and random.random() < 0.5:
        return pick([
            f"cardinality({array(pick(list(ITEMS)), depth - 1)})",
            f"array_position({array(ty, depth - 1)}, {item(ty, depth - 1)})",
            f"array_length({array(ty, depth - 1)}, {pick(['1', '1', '1', '2'])})",
        ])
    if depth and random.random() < 0.3:
        return f"({array(ty, depth - 1)})[{random.randint(-1, 4)}]"
    return f"{pick(ITEMS[ty])}::{ty}"


def literal(ty):
    items = [pick(ITEMS[ty]) for _ in range(random.randrange(4))]
    if random.random() < 0.5:
        return f"ARRAY[{', '.join(items)}]::{ty}[]"
    quoted = [i if i == "NULL" else '"' + i.strip("'").replace("\\", "\\\\").replace('"', '\\"') + '"' for i in items]
    blank = pick(["", " "])
    return "'{" + f"{blank},{blank}".join(quoted) + "}'::" + f"{ty}[]"


def array(ty, depth):
    if depth == 0 or random.random() < 0.3:
        return pick(COLUMNS.get(ty, [literal(ty)]) + [literal(ty)] * 2)
    one, other = array(ty, depth - 1), array(ty, depth - 1)
    single = item(ty, depth - 1)
    options = [
        f"({one} || {other})",
        f"({one} || {single})",
        f"({single} || {one})",
        f"array_append({one}, {single})",
        f"array_prepend({single}, {one})",
        f"array_remove({one}, {single})",
        f"({one})[{random.randint(-1, 3)}:{random.randint(-1, 4)}]",
        f"ARRAY(SELECT x FROM unnest({one}) AS s (x) ORDER BY x NULLS FIRST)",
        f"(SELECT array_agg(x ORDER BY i DESC) FROM unnest({one}) WITH ORDINALITY AS s (x, i))::{ty}[]",
        f"coalesce({one}, {other})",
    ]
    if ty == "text":
        options += [
            f"string_to_array({item('text')}, {pick([chr(39) * 2, repr(' '), repr('a'), 'NULL'])}, {item('text')})",
            f"{array('bigint', depth - 1)}::text[]",
        ]
    return pick(options)


def condition(ty):
    one, other, single = array(ty, 1), array(ty, 1), item(ty, 1)
    op = pick(["=", "<>", "<", "<=", ">", ">="])
    return pick([
        f"{one} {op} {other}",
        f"{one} {pick(['@>', '<@', '&&'])} {other}",
        f"{single} = ANY ({one})",
        f"{single} <> ALL ({one})",
        f"{single} {op} {pick(['ANY', 'ALL'])} ({literal(ty)})",
        f"{single} IN (SELECT unnest({one}))",
        f"{single} {op} {pick(['ANY', 'ALL'])} (SELECT unnest({one}))",
    ])


def query():
    ty = pick(list(ITEMS))
    kind = random.random()
    if kind < 0.35:
        return f"SELECT id, {array(ty, 2)} FROM lists ORDER BY id"
    if kind < 0.45:
        return f"SELECT id, {item(ty, 2)} FROM lists ORDER BY id"
    if kind < 0.7:
        return f"SELECT id, {condition(ty)} FROM lists ORDER BY id"
    if kind < 0.8:
        return f"SELECT id FROM lists WHERE {'NOT ' * random.randrange(2)}({condition(ty)}) ORDER BY id"
    if kind < 0.87:
        return f"SELECT id, unnest({array(ty, 1)}) AS x, unnest({array('bigint', 1)}) AS y FROM lists ORDER BY 1, 2 NULLS FIRST, 3 NULLS FIRST"
    if kind < 0.93:
        separator = pick(["','", "''", "' '"])
        return f"SELECT array_to_string({array(pick(['bigint', 'text', 'numeric']), 1)}, {separator}{pick(['', ', ' + repr('*')])}) FROM lists ORDER BY id"
    group = pick(["n", "t"])
    return (
        f"SELECT {group}, array_agg({'DISTINCT ' * random.randrange(2)}m ORDER BY m NULLS FIRST), "
        f"array_agg({item(ty, 1)} ORDER BY id) FILTER (WHERE id > 5) FROM lists GROUP BY 1 ORDER BY 1 NULLS FIRST"
    )


def fill():
    rows = []
    for i in range(12):
        values = [literal(ty) if random.random() < 0.85 else "NULL" for ty in ("bigint", "bigint", "text", "text")]
        rows.append(f"({i}, {', '.join(values)})")
    table = "CREATE TABLE lists (id INTEGER PRIMARY KEY, n BIGINT[], m BIGINT[], t TEXT[], u TEXT[])"
    index = pick(["CREATE INDEX lists_n ON lists (n)", "CREATE INDEX lists_t ON lists (t DESC, m)", "SELECT 1"])
    return f"DROP TABLE IF EXISTS lists; {table}; INSERT INTO lists VALUES {', '.join(rows)}; {index}"


def main():
    options = argparse.ArgumentParser(description=__doc__)
    options.add_argument("--postgres", type=int, default=5432)
    options.add_argument("--quarry", type=int, default=5433)
    options.add_argument("--count", type=int, default=10000)
    options.add_argument("--seed", type=int, default=1)
    options = options.parse_args()
    random.seed(options.seed)
    queries = [fill() if n % 100 == 0 else query() for n in range(options.count)]
    agree = errors = 0
    differ = []
    for sql, theirs, ours in zip(queries, answers(options.postgres, queries), answers(options.quarry, queries)):
        theirs = re.sub(r"^NOTICE.*\n?", "", theirs)
        if theirs == ours:
            agree += 1
        elif "ERROR" in theirs and "ERROR" in ours:
            errors += 1
        else:
            differ.append(f"{sql}\n  PostgreSQL: {theirs}\n  Quarry:     {ours}")
    print(*sorted(differ, key=len)[:8], sep="\n")
    print(f"{agree} agree, {errors} are errors in both, {len(differ)} differ")
    raise SystemExit(bool(differ))


if __name__ == "__main__":
    main()
