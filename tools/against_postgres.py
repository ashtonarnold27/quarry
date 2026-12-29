"""Compares calculations with decimal numbers, times and intervals with PostgreSQL,
or, with --patterns, regular expressions.

Needs psql and a PostgreSQL server that may be written to by nobody else:

    quarry serve /tmp/empty.quarry --port 5433
    python3 tools/against_postgres.py --postgres 5432 --quarry 5433 --count 20000
"""

import argparse
import random
import re
import subprocess

UNITS = ["year", "month", "day", "hour", "minute", "second"]
FIELDS = ["year", "quarter", "month", "week", "day", "dow", "isodow", "doy", "hour", "minute", "second", "epoch"]
PATTERNS = [
    "YYYY-MM-DD HH24:MI:SS.US", "FMDay, FMDD FMMonth YYYY", "Day|Month|Dy|Mon", "HH12:MI AM", "HH:MI pm",
    "DAY MONTH DY MON", "day month dy mon", 'IW "week" Q DDD', "YY-FMMM-FMDD FMHH24", "MS",
]


def decimal():
    digits = random.choice([1, 2, 3, 5, 8, 12])
    places = min(random.choice([0, 1, 2, 2, 2, 3, 4, 6]), digits)
    text = str(random.randrange(10**digits)).zfill(places + 1)
    if places:
        text = f"{text[:-places]}.{text[-places:]}"
    return f"'{random.choice(['', '', '-'])}{text}'::numeric"


def number(depth):
    if depth == 0 or random.random() < 0.2:
        return decimal()
    kind = random.random()
    if kind < 0.6:
        return f"({number(depth - 1)} {random.choice('+-*/%')} {number(depth - 1)})"
    if kind < 0.7:
        return f"round({number(depth - 1)}, {random.randint(-3, 6)})"
    return f"{random.choice(['abs', 'ceil', 'floor', 'trunc', 'round', '-'])}({number(depth - 1)})"


def day():
    return f"{random.randint(1900, 2100)}-{random.randint(1, 12):02}-{random.randint(1, 28):02}"


def time():
    if random.random() < 0.15:
        return f"'{day()}'::date"
    if random.random() < 0.2:
        return f"'{random.choice(['2023-12-31', '2024-02-29', '2024-01-31', '2000-10-31'])} 23:59:59.5'::timestamp"
    seconds = f"{random.randint(0, 59):02}{random.choice(['', '.5', '.123456'])}"
    return f"'{day()} {random.randint(0, 23):02}:{random.randint(0, 59):02}:{seconds}'::timestamp"


def plain_interval():
    parts = []
    for unit in random.sample(UNITS, random.randint(1, 3)):
        count = random.choice([1, 2, 5, 11, 40, 1.5, 0.25]) * random.choice([1, 1, -1])
        parts.append(f"{count} {unit}{random.choice(['', 's'])}")
    # PostgreSQL refuses to hear about the hours twice.
    if random.random() < 0.3 and not re.search("hour|minute|second", " ".join(parts)):
        parts.append(f"{random.choice(['', '-'])}{random.randint(0, 30):02}:{random.randint(0, 59):02}")
    return f"'{' '.join(parts)}'::interval"


def interval(depth):
    kind = random.random()
    if depth == 0 or kind < 0.4:
        return plain_interval()
    if kind < 0.6:
        return f"({interval(depth - 1)} {random.choice('+-')} {interval(depth - 1)})"
    if kind < 0.8:
        factor = random.choice(["2", "3", "0.5", "1.5", "7", "0.1", "-1.25"])
        return f"({interval(depth - 1)} {random.choice('*/')} {factor})"
    return f"({moment(depth - 1)}::timestamp - {moment(depth - 1)}::timestamp)"


def moment(depth):
    if depth == 0 or random.random() < 0.4:
        return time()
    return f"({moment(depth - 1)} {random.choice('+-')} {interval(depth - 1)})"


def query():
    kind = random.random()
    if kind < 0.3:
        return f"select {number(2)}"
    if kind < 0.34:
        return f"select {number(1)}::bigint"
    if kind < 0.4:
        return f"select {decimal()}::numeric(12, 3)"
    if kind < 0.5:
        make = random.choice([decimal, plain_interval])
        values = ", ".join(f"({make()})" for _ in range(random.randint(1, 7)))
        return f"select {random.choice(['sum', 'avg', 'min', 'max'])}(x) from (values {values}) as t (x)"
    if kind < 0.65:
        return f"select {moment(2)}::timestamp"
    if kind < 0.75:
        return f"select {interval(2)}"
    if kind < 0.8:
        return f"select {interval(1)} {random.choice(['<', '=', '>='])} {interval(1)}"
    if kind < 0.9:
        return f"select extract({random.choice(FIELDS)} from {moment(1)})"
    if kind < 0.95:
        unit = random.choice(["second", "minute", "hour", "day", "week", "month", "quarter", "year"])
        return f"select date_trunc('{unit}', {moment(1)}::timestamp)"
    return f"select to_char({moment(1)}::timestamp, '{random.choice(PATTERNS)}')"


SETS = ["[ab]", "[^a]", "[a-z]", "[[:alpha:]1]", "[]a]", "[^]-]", "[a-]", "[\\w-]", "[A-b]", ".", "\\d", "\\w", "\\s", "\\D", "\\W"]
PLACES = ["^", "$", "\\m", "\\M", "\\y", "\\Y", "\\A", "\\Z"]


def pattern(depth, lazy):
    def atom():
        kind = random.random()
        if depth and kind < 0.3:
            return f"{random.choice(['(', '(', '(?:'])}{pattern(depth - 1, lazy)})"
        return random.choice(random.choice(["aabbAB1_ -", "aabbAB1_ -", SETS]))

    def branch():
        text = ""
        for _ in range(random.randint(0, 4)):
            if random.random() < 0.05:
                text += random.choice(PLACES)
                continue
            text += atom()
            if random.random() < 0.35:
                text += random.choice(["*", "+", "?", "{2}", "{1,2}", "{0,2}", "{2,}", "{0}"])
                text += random.choice(["", "?"]) if lazy else ""
        return text

    return "|".join(branch() for _ in range(random.choice([1, 1, 1, 2, 3])))


def match():
    text = "".join(random.choice("ababAB1_ -\n") for _ in range(random.randrange(12))).replace("\n", "' || chr(10) || '")
    regex = pattern(2, random.random() < 0.3)
    options = random.choice(["", "", "", "i", "n", "p", "w"])
    replaced = f"regexp_replace(t, p, '<\\1,\\2,\\&>', '{options}g')"
    found = f"coalesce(regexp_substr(t, p, 1, 2, '{options}', 1), 'NULL')"
    values = f"(values (cast('{text}' as text), cast('{regex}' as text))) as v (t, p)"
    return f"select replace({replaced} || {found} || regexp_count(t, p, 2, '{options}'), chr(10), '/') from {values}"


def answers(port, queries):
    script = "".join(f"\\echo ==\n{query};\n" for query in queries)
    command = ["psql", "-h", "127.0.0.1", "-p", str(port), "-U", "postgres", "-XAtq"]
    done = subprocess.run(command, input=script, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    return [answer.strip("\n") for answer in done.stdout.split("==\n")[1:]]


def main():
    options = argparse.ArgumentParser(description=__doc__)
    options.add_argument("--postgres", type=int, default=5432)
    options.add_argument("--quarry", type=int, default=5433)
    options.add_argument("--count", type=int, default=20000)
    options.add_argument("--seed", type=int, default=1)
    options.add_argument("--patterns", action="store_true")
    options = options.parse_args()
    random.seed(options.seed)
    queries = [match() if options.patterns else query() for _ in range(options.count)]
    agree = refused = long = 0
    differ = []
    for query_, theirs, ours in zip(queries, answers(options.postgres, queries), answers(options.quarry, queries)):
        if theirs == ours:
            agree += 1
        elif "ERROR" in theirs and "ERROR" in ours:
            refused += 1
        elif re.fullmatch(r"-?\d+\.?\d*", theirs) and is_longer(theirs):
            # Quarry keeps 28 digits, and PostgreSQL all of them.
            long += 1
        else:
            differ.append(f"{query_}\n  PostgreSQL: {theirs}\n  Quarry:     {ours}")
    print(*differ[:15], sep="\n")
    print(f"{agree} agree, {refused} are errors in both, {long} have more than 28 digits, {len(differ)} differ")
    raise SystemExit(bool(differ))


def is_longer(number):
    whole, _, places = number.lstrip("-").partition(".")
    return len(places) > 28 or len(whole.lstrip("0") + places) > 27


if __name__ == "__main__":
    main()
