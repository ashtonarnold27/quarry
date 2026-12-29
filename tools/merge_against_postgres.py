"""Runs random MERGE statements in PostgreSQL and in Quarry and compares what they leave.

Needs the Python package psycopg, and two servers in which the tables `target` and
`source` may be replaced:

    quarry serve /tmp/empty.quarry --port 5433
    python3 tools/merge_against_postgres.py --postgres 5432 --quarry 5433 --count 5000
"""

import argparse
import random

import psycopg

pick = random.choice
SOURCE = ["s.id", "s.k", "s.n", "s.g"]
BOTH = SOURCE + ["t.id", "t.k", "t.n", "t.g"]


def value(columns):
    return pick([*columns, str(random.randrange(6)), "NULL::integer"])


def sum_of(columns):
    first = value(columns)
    return pick([first, first, f"{first} + {value(columns)}"])


def condition(columns):
    comparison = f"{value(columns)} {pick(['=', '<', '>=', '<>'])} {value(columns)}"
    return pick([comparison, f"NOT {comparison}", f"{value(columns)} IS NULL"])


def fill(name):
    ids = random.sample(range(12), random.randint(1, 8))
    rows = ", ".join(f"({i}, {value([])}, {value([])})" for i in ids)
    generated = "g INTEGER GENERATED ALWAYS AS (k * 2 + n) STORED"
    return [
        f"DROP TABLE IF EXISTS {name}",
        f"CREATE TABLE {name} (id INTEGER PRIMARY KEY, k INTEGER DEFAULT 3, n INTEGER, {generated})",
        f"INSERT INTO {name} VALUES {rows}",
    ]


def case():
    matched = random.random() < 0.65
    when = "WHEN MATCHED" if matched else "WHEN NOT MATCHED"
    if random.random() < 0.6:
        when += f" AND {condition(BOTH if matched else SOURCE)}"
    if matched:
        then = pick([
            "DO NOTHING",
            "DELETE",
            f"UPDATE SET k = {sum_of(BOTH)}, n = {sum_of(BOTH)}",
            "UPDATE SET k = DEFAULT",
            "UPDATE SET id = t.id + 100",
        ])
    else:
        then = pick([
            "DO NOTHING",
            f"INSERT VALUES (s.id + {pick([0, 20, 40])}, {sum_of(SOURCE)}, {sum_of(SOURCE)})",
            f"INSERT (id, n) VALUES (s.id + 40, {sum_of(SOURCE)})",
            "INSERT (id, k) VALUES (s.id + 40, DEFAULT)",
        ])
    return f"{when} THEN {then}"


def merge():
    on = pick(["t.id = s.id", "t.id = s.k", f"t.id = s.id AND {condition(BOTH)}", "t.k = s.id", "t.id = s.g"])
    cases = " ".join(case() for _ in range(random.randint(1, 3)))
    return f"MERGE INTO target AS t USING source AS s ON {on} {cases}"


def outcome(server, setup, statement):
    for sql in setup:
        server.execute(sql)
    try:
        changed = server.execute(statement).rowcount
    except psycopg.Error:
        changed = "error"
    return changed, server.execute("SELECT * FROM target ORDER BY id").fetchall()


def main():
    options = argparse.ArgumentParser(description=__doc__)
    options.add_argument("--postgres", type=int, default=5432)
    options.add_argument("--quarry", type=int, default=5433)
    options.add_argument("--count", type=int, default=5000)
    options.add_argument("--seed", type=int, default=1)
    options = options.parse_args()
    random.seed(options.seed)
    ports = [options.postgres, options.quarry]
    servers = [psycopg.connect(host="127.0.0.1", port=port, user="postgres", autocommit=True) for port in ports]
    differ = errors = 0
    for _ in range(options.count):
        setup = fill("target") + fill("source")
        statement = merge()
        theirs, ours = (outcome(server, setup, statement) for server in servers)
        errors += theirs[0] == "error"
        if theirs != ours:
            differ += 1
            print(*setup, statement, f"PostgreSQL: {theirs}", f"Quarry:     {ours}", "", sep="\n")
    print(f"{options.count - differ} agree, of which {errors} are errors, and {differ} differ")
    raise SystemExit(bool(differ))


if __name__ == "__main__":
    main()
