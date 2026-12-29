"""Sends random data through COPY to PostgreSQL and to Quarry and compares what arrives.

Needs the Python package psycopg, and two servers in which the tables `texts` and
`things` may be replaced:

    quarry serve /tmp/empty.quarry
    python3 tools/copy_against_postgres.py --postgres 5432 --quarry 5433 --count 5000
"""

import argparse
import random
import re

import psycopg

pick = random.choice


def literal(text):
    return "'" + text.replace("'", "''") + "'"


def options():
    """Options for both directions, and the marks that data for them should contain."""
    kind = pick(["text", "csv", "csv"])
    chosen, marks = [f"FORMAT {kind}"], ["\\"] if kind == "text" else ['"', '"', "\\"]
    delimiter = pick([None, None, ",", ";", "|", "\t"])
    if delimiter:
        chosen.append(f"DELIMITER {literal(delimiter)}")
    marks += [delimiter or ("\t" if kind == "text" else ",")] * 3
    if random.random() < 0.3:
        null = pick(["", "NULL", "\\N", "-", "a"])
        chosen.append(f"NULL {literal(null)}")
        marks.append(null)
    if kind == "csv" and random.random() < 0.3:
        chosen.append(f"QUOTE {literal(pick(['~', chr(39), '^']))}")
        marks += ["~", "'", "^"]
    if kind == "csv" and random.random() < 0.3:
        chosen.append(f"ESCAPE {literal(pick(['\\', '^', '!']))}")
        marks += ["\\", "^", "!"]
    if random.random() < 0.3:
        chosen.append(f"HEADER {pick(['', 'true', 'false'])}".strip())
    return f"({', '.join(chosen)})", marks


def garbage(marks):
    letters = [*marks, "a", "b", "é", "1", "7", "n", "t", "x", " ", "N", "."]
    end = pick(["\n", "\n", "\r\n"])
    lines = []
    for _ in range(random.randrange(5)):
        cells = ["".join(pick(letters) for _ in range(random.randrange(5))) for _ in range(2)]
        lines.append(marks[-1 if len(marks[-1]) == 1 else 0].join(cells) if random.random() < 0.1 else cells)
    separator = next(m for m in marks if m in ",;|\t" and m)
    text = end.join(line if isinstance(line, str) else separator.join(line) for line in lines)
    return text + pick(["", end])


def send(connection, sql, data, cuts):
    try:
        with connection.cursor() as cursor:
            with cursor.copy(sql) as copy:
                for start, stop in zip([0, *cuts], [*cuts, len(data)]):
                    copy.write(data[start:stop])
            return f"{cursor.rowcount} rows"
    except psycopg.Error:
        return "an error"


def fetch(connection, sql):
    with connection.cursor() as cursor, cursor.copy(sql) as copy:
        return b"".join(bytes(part) for part in copy)


VALUES = {
    "i INTEGER": ["0", "-5", "123456789012"],
    "r REAL": ["0.5", "-1e300", "3"],
    "d NUMERIC": ["0.10", "-12345.678", "0"],
    "b BOOLEAN": ["true", "false"],
    "day DATE": ["'2024-02-29'", "'1969-07-20'"],
    "at TIMESTAMP": ["'2024-02-29 12:34:56.789'", "'1999-12-31 00:00:00'"],
    "s TEXT": ["''", "'a,b'", "'x\ny'", "'\"q\"'", "'\\N'", "'tab\there'", "'\\'", "'\\.'", "'é'"],
}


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
    columns = ", ".join(VALUES).replace("i INTEGER", "i BIGINT").replace("r REAL", "r DOUBLE PRECISION")
    for server in servers:
        for name, content in [("texts", "a TEXT, b TEXT"), ("things", columns)]:
            server.execute(f"DROP TABLE IF EXISTS {name}")
            server.execute(f"CREATE TABLE {name} ({content})")

    different = 0
    refused = 0

    def compare(what, answers):
        nonlocal different
        if answers[0] != answers[1]:
            different += 1
            if different <= 10:
                print(what, "PostgreSQL:", answers[0], "Quarry:", answers[1], sep="\n  ")

    for n in range(args.count):
        chosen, marks = options()
        data = garbage(marks)
        if "FORMAT text" in chosen:
            # PostgreSQL refuses an end mark inside a line and mixed ends of lines.
            data = re.sub(r"\\+(?=[.\r]|$)", "", data)
        data = data.encode()
        cuts = sorted(random.randrange(len(data) + 1) for _ in range(random.randrange(3)))
        copy = f"COPY texts FROM STDIN {chosen}"
        answers = [send(server, copy, data, cuts) for server in servers]
        refused += answers[0] == "an error"
        rows = [server.execute("SELECT a, b FROM texts").fetchall() for server in servers]
        compare(f"{copy} {data}", list(zip(answers, rows)))
        compare(f"COPY texts TO STDOUT {chosen} after {data}", [fetch(s, f"COPY texts TO STDOUT {chosen}") for s in servers])
        for server in servers:
            server.execute("DELETE FROM texts")

        if n % 10 == 0:
            row = ", ".join(pick([*values, "NULL"]) for values in VALUES.values())
            for server in servers:
                server.execute(f"INSERT INTO things VALUES ({row})")
            whole = [fetch(server, f"COPY things TO STDOUT {chosen}") for server in servers]
            compare(f"COPY things TO STDOUT {chosen}", whole)
            whole = [fetch(server, "COPY things TO STDOUT (FORMAT binary)") for server in servers]
            compare(f"binary copy of ({row})", whole)
            for server in servers:
                server.execute("DELETE FROM things")
                send(server, "COPY things FROM STDIN (FORMAT binary)", whole[0], [len(whole[0]) // 2])
            compare("binary copy back", [fetch(s, "COPY things TO STDOUT") for s in servers])
            for server in servers:
                server.execute("DELETE FROM things")
    print(f"{different} of {args.count} rounds differ. PostgreSQL refused the data of {refused}.")
    raise SystemExit(bool(different))


main()
