"""Asks PostgreSQL and Quarry for random window frames, percentiles and modes and compares them.

Needs the Python package psycopg, and two servers in which the table `points` may be
replaced:

    quarry serve /tmp/empty.quarry
    python3 tools/windows_against_postgres.py --postgres 5432 --quarry 5433 --count 5000
"""

import argparse
import random

import psycopg

pick = random.choice
COLUMNS = {
    "n": "INTEGER",
    "x": "DOUBLE PRECISION",
    "price": "NUMERIC",
    "day": "DATE",
    "at": "TIMESTAMP",
    "gap": "INTERVAL",
}
DISTANCES = {
    "n": ["0", "1", "3"],
    "x": ["0", "0.5", "2"],
    "price": ["0", "0.25", "2"],
    "day": ["INTERVAL '3 days'", "INTERVAL '1 month'", "INTERVAL '0 days'", "INTERVAL '36 hours'"],
    "at": ["INTERVAL '90 minutes'", "INTERVAL '1 day'", "INTERVAL '1 month'"],
    "gap": ["INTERVAL '1 day'", "INTERVAL '2 hours'"],
}
VALUES = {
    "n": lambda: str(random.randrange(8)),
    "x": lambda: pick(["0.5", "1.0", "2.25", "-3"]),
    "price": lambda: pick(["0.10", "0.35", "1.5", "7"]),
    "day": lambda: f"'2024-0{random.randint(1, 3)}-{random.randint(26, 29)}'",
    "at": lambda: f"'2024-02-{random.randint(28, 29)} {random.randrange(24)}:30'",
    "gap": lambda: pick(["'1 day'", "'24 hours'", "'30 hours'", "'-2 days'"]),
}


def fill():
    rows = []
    for i in range(random.randint(1, 14)):
        values = [value() if random.random() < 0.85 else "NULL" for value in VALUES.values()]
        rows.append(f"({i}, {random.randrange(3)}, {', '.join(values)})")
    return "INSERT INTO points VALUES " + ", ".join(rows)


def frame(column):
    unit = pick(["ROWS", "RANGE", "GROUPS"])

    def bound(place):
        if place in (0, 4):
            return "UNBOUNDED " + ("PRECEDING" if place == 0 else "FOLLOWING")
        if place == 2:
            return "CURRENT ROW"
        distance = pick(DISTANCES[column]) if unit == "RANGE" else str(random.randrange(4))
        return distance + (" PRECEDING" if place == 1 else " FOLLOWING")

    start = random.randrange(4)
    end = random.randint(max(start, 1), 4)
    without = pick(["", "", "", " EXCLUDE CURRENT ROW", " EXCLUDE GROUP", " EXCLUDE TIES"])
    return unit, f"{unit} BETWEEN {bound(start)} AND {bound(end)}{without}"


def window():
    column = pick(list(COLUMNS))
    unit, text = frame(column)
    order = f"{column}{pick(['', ' DESC'])}{pick([' NULLS FIRST', ' NULLS LAST'])}"
    # Rows that are equal in order come in any order, unless the id decides.
    if unit == "ROWS":
        order += ", id"
        calls = ["sum(id)", "count(n)", "first_value(id)", "last_value(id)", "nth_value(id, 2)"]
    else:
        calls = ["sum(id)", "count(*)", "min(id)", "max(price)", f"first_value({column})", "avg(price)"]
    partition = pick(["", "PARTITION BY team "])
    return f"{pick(calls)} OVER ({partition}ORDER BY {order} {text})"


def ordered():
    column = pick(list(COLUMNS))
    direction = pick(["", " DESC"])
    place = pick(["0", "0.25", "0.5", "0.9", "1", "0.333"])
    kind = pick(["cont", "disc", "mode"])
    if kind == "cont":
        # PostgreSQL computes with intervals of months, days and hours apart.
        column = pick(["n", "x", "price"])
    call = "mode()" if kind == "mode" else f"percentile_{kind}({place})"
    text = f"{call} WITHIN GROUP (ORDER BY {column}{direction})"
    return text + pick(["", "", " FILTER (WHERE n > 2)"])


def answer(server, sql):
    try:
        return [tuple(round(v, 9) if isinstance(v, float) else v for v in row) for row in server.execute(sql)]
    except psycopg.Error:
        return "an error"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--postgres", type=int, default=5432)
    parser.add_argument("--quarry", type=int, default=5433)
    parser.add_argument("--count", type=int, default=5000)
    parser.add_argument("--seed", type=int, default=1)
    args = parser.parse_args()
    random.seed(args.seed)
    ports = (args.postgres, args.quarry)
    servers = [psycopg.connect(host="127.0.0.1", port=port, user="postgres", autocommit=True) for port in ports]
    columns = ", ".join(f"{name} {ty}" for name, ty in COLUMNS.items())
    different = errors = 0
    for n in range(args.count):
        if n % 20 == 0:
            rows = fill()
            for server in servers:
                server.execute("DROP TABLE IF EXISTS points")
                server.execute(f"CREATE TABLE points (id INTEGER PRIMARY KEY, team INTEGER, {columns})")
                server.execute(rows)
        if random.random() < 0.7:
            sql = f"SELECT id, {window()} FROM points ORDER BY id"
        else:
            sql = f"SELECT team, {ordered()} FROM points GROUP BY team ORDER BY team"
        answers = [answer(server, sql) for server in servers]
        errors += answers[0] == "an error"
        if answers[0] != answers[1]:
            different += 1
            if different <= 8:
                print(sql, rows, "PostgreSQL:", answers[0], "Quarry:", answers[1], sep="\n  ")
    print(f"{different} of {args.count} answers differ, and {errors} are errors.")
    raise SystemExit(bool(different))


main()
