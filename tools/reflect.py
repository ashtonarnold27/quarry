"""Lets SQLAlchemy make tables and then find out how they are made.

    quarry serve /tmp/empty.quarry
    python3 tools/reflect.py --port 5433
"""

import argparse

import sqlalchemy as sa
from sqlalchemy.dialects.postgresql import ARRAY


def tables():
    metadata = sa.MetaData()
    sa.Table(
        "authors",
        metadata,
        sa.Column("id", sa.BigInteger, primary_key=True, autoincrement=False),
        sa.Column("name", sa.Text, nullable=False, server_default="nobody"),
        sa.Column("born", sa.Date),
        sa.Column("rating", sa.Numeric(4, 2)),
        sa.Column("tags", ARRAY(sa.Text)),
        sa.UniqueConstraint("name", "born"),
    )
    sa.Table(
        "books",
        metadata,
        sa.Column("author", sa.BigInteger, sa.ForeignKey("authors.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("title", sa.Text, primary_key=True),
        sa.Column("sold", sa.TIMESTAMP),
        sa.Index("books_sold", sa.desc("sold"), "title"),
        sa.Index("books_lower", sa.text("lower(title)")),
    )
    return metadata


def shape(metadata):
    """What matters of some tables, without the names that a database makes up."""
    found = {}
    for table in metadata.sorted_tables:
        indexes = [
            [i.unique, [str(e).split(".")[-1].split(" ")[0] for e in i.expressions]]
            for i in sorted(table.indexes, key=lambda i: i.name)
        ]
        found[table.name] = {
            "columns": [(c.name, str(c.type), c.nullable, c.server_default is not None) for c in table.columns],
            "key": [c.name for c in table.primary_key],
            "references": [(k.parent.name, k.target_fullname, k.ondelete) for k in table.foreign_keys],
            "indexes": indexes,
            "unique": [
                [c.name for c in u.columns] for u in table.constraints if isinstance(u, sa.UniqueConstraint)
            ],
        }
    return found


def main():
    options = argparse.ArgumentParser(description=__doc__)
    options.add_argument("--port", type=int, default=5433)
    port = options.parse_args().port
    engine = sa.create_engine(f"postgresql+psycopg://postgres@127.0.0.1:{port}/postgres")
    ours = tables()
    ours.drop_all(engine)
    ours.create_all(engine)
    with engine.begin() as connection:
        authors = ours.tables["authors"]
        connection.execute(authors.insert(), [{"id": 1, "tags": ["a", None]}, {"id": 2, "name": "Ada", "tags": []}])
        found = connection.execute(sa.select(authors.c.tags).where(authors.c.id == sa.any_([2, 1]))).all()
        assert sorted(found) == [([],), (["a", None],)], found
    theirs = sa.MetaData()
    theirs.reflect(engine, only=["authors", "books"])
    wanted, got = shape(ours), shape(theirs)
    for name in wanted:
        for what in wanted[name]:
            assert wanted[name][what] == got[name][what], f"{name}: {wanted[name][what]} became {got[name][what]}"
    ours.drop_all(engine)
    print("SQLAlchemy finds the tables as it made them")


main()
