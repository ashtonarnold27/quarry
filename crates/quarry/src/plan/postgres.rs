//! The tables and functions of PostgreSQL that describe a database.
//!
//! `psql` answers `\d` with queries to `pg_catalog`, and so do other clients.
//! What they read is made up here from the catalog, as far as there is something
//! to say. A column that would always be empty in a database like this one is
//! there too, because a query fails without it.

use std::sync::Arc;

use super::bind::Tables;
use crate::array::{Array, Element};
use crate::catalog::{COMPUTED, Catalog, Index, Table};
use crate::error::Result;
use crate::sql::ast::{Call, Expr, ExprKind, OnDelete, Statement};
use crate::sql::parser::parse_expr;
use crate::value::Type::{self, Boolean, Integer, Real, Text};
use crate::value::Value;

/// The columns of a view.
pub type ViewColumns = Vec<(Arc<str>, Option<Type>)>;

const PUBLIC: i64 = 2200;
const OWNER: i64 = 10;
const HEAP: i64 = 2;
const BTREE: i64 = 403;

const TYPES: [(Type, i64, i64, &str, &str, &str); 16] = [
    (Type::Integer, 20, 8, "int8", "bigint", "N"),
    (Type::Real, 701, 8, "float8", "double precision", "N"),
    (Type::Decimal, 1700, -1, "numeric", "numeric", "N"),
    (Type::Text, 25, -1, "text", "text", "S"),
    (Type::Boolean, 16, 1, "bool", "boolean", "B"),
    (Type::Date, 1082, 4, "date", "date", "D"),
    (Type::Timestamp, 1114, 8, "timestamp", "timestamp without time zone", "D"),
    (Type::Interval, 1186, 16, "interval", "interval", "T"),
    (Type::Array(Element::Integer), 1016, -1, "_int8", "bigint[]", "A"),
    (Type::Array(Element::Real), 1022, -1, "_float8", "double precision[]", "A"),
    (Type::Array(Element::Decimal), 1231, -1, "_numeric", "numeric[]", "A"),
    (Type::Array(Element::Text), 1009, -1, "_text", "text[]", "A"),
    (Type::Array(Element::Boolean), 1000, -1, "_bool", "boolean[]", "A"),
    (Type::Array(Element::Date), 1182, -1, "_date", "date[]", "A"),
    (Type::Array(Element::Timestamp), 1115, -1, "_timestamp", "timestamp without time zone[]", "A"),
    (Type::Array(Element::Interval), 1187, -1, "_interval", "interval[]", "A"),
];

fn type_row(
    ty: Option<Type>,
) -> &'static (Type, i64, i64, &'static str, &'static str, &'static str) {
    let ty = ty.unwrap_or(Type::Text);
    TYPES.iter().find(|row| row.0 == ty).expect("every type is there")
}

/// How PostgreSQL packs the size of a `NUMERIC(8, 2)` into a number.
fn modifier(size: Option<(i64, i64)>) -> i64 {
    size.map_or(-1, |(digits, scale)| digits * 65_536 + scale + 4)
}

/// A number for a thing, which stays the same as long as its name does.
fn number(kind: &str, name: &str) -> i64 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in kind.bytes().chain([0]).chain(name.bytes()) {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    i64::from(hash % 2_000_000_000) + 16_384
}

/// Tables, views and indexes share one kind of number, as they share their names.
fn relation(name: &str) -> i64 {
    number("relation", name)
}

fn quoted(name: &str) -> String {
    crate::sql::ast::Ident::new(name).to_string()
}

/// An index, or the primary key that needs none because it is the row id.
struct IndexView<'a> {
    name: String,
    table: &'a Table,
    columns: Vec<usize>,
    index: Option<&'a Index>,
    unique: bool,
    primary: bool,
    /// Made by a constraint.
    automatic: bool,
}

impl IndexView<'_> {
    fn column(&self, i: usize) -> String {
        let at = self.columns[i];
        let name = &self.table.at(at).name;
        if at >= COMPUTED { name.to_string() } else { quoted(name) }
    }

    fn keys(&self) -> String {
        let keys = (0..self.columns.len()).map(|i| {
            let falls = self.index.is_some_and(|index| index.falls[i]);
            format!("{}{}", self.column(i), if falls { " DESC" } else { "" })
        });
        keys.collect::<Vec<_>>().join(", ")
    }

    fn sql(&self) -> String {
        let unique = if self.unique { "UNIQUE " } else { "" };
        let (name, table) = (quoted(&self.name), quoted(&self.table.name));
        let filter = self.index.and_then(|index| index.filter.as_ref());
        let filter = filter.map_or(String::new(), |filter| format!(" WHERE ({})", filter.expr));
        format!(
            "CREATE {unique}INDEX {name} ON public.{table} USING btree ({}){filter}",
            self.keys()
        )
    }
}

fn indexes(table: &Table) -> Vec<IndexView<'_>> {
    let row_id = table.rowid_column.map(|column| IndexView {
        name: format!("{}_pkey", table.name),
        table,
        columns: vec![column],
        index: None,
        unique: true,
        primary: true,
        automatic: true,
    });
    let others =
        table.indexes.iter().filter(|index| index.imagined.is_none()).map(|index| IndexView {
            name: index.name.clone(),
            table,
            columns: index.columns.clone(),
            index: Some(index),
            unique: index.unique,
            primary: index.automatic
                && table.rowid_column.is_none()
                && index.columns == table.primary_key,
            automatic: index.automatic,
        });
    row_id.into_iter().chain(others).collect()
}

struct Constraint {
    name: String,
    kind: &'static str,
    sql: String,
    index: i64,
    parent: i64,
    columns: Vec<usize>,
}

fn constraints(table: &Table, catalog: &Catalog) -> Vec<Constraint> {
    let names = |columns: &[usize]| {
        let names = columns.iter().map(|at| quoted(&table.columns[*at].name));
        names.collect::<Vec<_>>().join(", ")
    };
    let mut found = Vec::new();
    for index in indexes(table).into_iter().filter(|index| index.automatic) {
        let (kind, words) = if index.primary { ("p", "PRIMARY KEY") } else { ("u", "UNIQUE") };
        found.push(Constraint {
            sql: format!("{words} ({})", names(&index.columns)),
            index: relation(&index.name),
            name: index.name,
            kind,
            parent: 0,
            columns: index.columns,
        });
    }
    for (i, check) in table.checks.iter().enumerate() {
        let number = if i == 0 { String::new() } else { i.to_string() };
        found.push(Constraint {
            name: format!("{}_check{number}", table.name),
            kind: "c",
            sql: format!("CHECK ({check})"),
            index: 0,
            parent: 0,
            columns: Vec::new(),
        });
    }
    for key in &table.foreign_keys {
        let first = key.columns.iter().map(|at| &*table.columns[*at].name).collect::<Vec<_>>();
        let parent_columns = match (&key.parent_columns[..], catalog.tables.get(&key.parent)) {
            ([], Some(parent)) => {
                parent.primary_key.iter().map(|at| parent.columns[*at].name.to_string()).collect()
            }
            (names, _) => names.to_vec(),
        };
        let parent_columns: Vec<_> = parent_columns.iter().map(|name| quoted(name)).collect();
        let action = match key.on_delete {
            OnDelete::Restrict => "",
            OnDelete::Cascade => " ON DELETE CASCADE",
            OnDelete::SetNull => " ON DELETE SET NULL",
        };
        found.push(Constraint {
            name: format!("{}_{}_fkey", table.name, first.join("_")),
            kind: "f",
            sql: format!(
                "FOREIGN KEY ({}) REFERENCES {}({}){action}",
                names(&key.columns),
                quoted(&key.parent),
                parent_columns.join(", ")
            ),
            index: 0,
            parent: relation(&key.parent),
            columns: key.columns.clone(),
        });
    }
    found
}

/// Whether a table needs the types of the columns of each view.
pub fn wants_views(name: &str) -> bool {
    matches!(name, "pg_attribute" | "information_schema.columns")
}

fn text(value: impl AsRef<str>) -> Value {
    Value::text(value.as_ref())
}

fn list(columns: &[usize]) -> Value {
    // An expression has no number.
    let number = |at: &usize| if *at >= COMPUTED { 0 } else { *at as i64 + 1 };
    integers(columns.iter().map(number))
}

fn integers(numbers: impl Iterator<Item = i64>) -> Value {
    Array::value(Element::Integer, numbers.map(Value::Integer).collect())
}

/// One of the tables.
pub fn table(name: &str, catalog: &Catalog, views: &[(String, ViewColumns)]) -> Option<Tables> {
    let int = |n: i64| Value::Integer(n);
    let count = |n: usize| Value::Integer(n as i64);
    let yes_no = |yes: bool| text(if yes { "YES" } else { "NO" });
    let (no, null) = (Value::Boolean(false), Value::Null);
    let tables = || catalog.tables.values();
    let default = |table: &Table, at: usize| {
        let column = &table.definition.columns[at];
        column.generated.as_ref().or(column.default.as_ref()).map(ToString::to_string)
    };
    Some(match name {
        "pg_namespace" => (
            &[("oid", Integer), ("nspname", Text), ("nspowner", Integer), ("nspacl", Text)],
            [(11, "pg_catalog"), (PUBLIC, "public"), (13_000, "information_schema")]
                .map(|(oid, name)| vec![int(oid), text(name), int(OWNER), Value::Null])
                .into(),
        ),
        "pg_class" => {
            let row = |name: &str, kind: &str, columns: usize, table: Option<&Table>| {
                let is_table = kind == "r";
                let refers = table.is_some_and(|t| {
                    let refer =
                        |other: &Arc<Table>| other.foreign_keys.iter().any(|k| k.parent == t.name);
                    !t.triggers.is_empty() || !t.foreign_keys.is_empty() || tables().any(refer)
                });
                let rows =
                    table.and_then(|t| t.stats.as_ref()).map_or(-1, |stats| stats.rows as i64);
                let access = match kind {
                    "r" => HEAP,
                    "i" => BTREE,
                    _ => 0,
                };
                vec![
                    int(relation(name)),
                    text(name),
                    int(PUBLIC),
                    int(0),
                    int(0),
                    int(OWNER),
                    int(access),
                    int(relation(name)),
                    int(0),
                    int(0),
                    int(rows),
                    int(0),
                    int(0),
                    (is_table && table.is_some_and(|t| !indexes(t).is_empty())).into(),
                    no.clone(),
                    text("p"),
                    text(kind),
                    count(columns),
                    count(table.map_or(0, |t| t.checks.len())),
                    (kind == "v").into(),
                    refers.into(),
                    no.clone(),
                    no.clone(),
                    no.clone(),
                    Value::Boolean(true),
                    text("d"),
                    no.clone(),
                    null.clone(),
                    null.clone(),
                    null.clone(),
                ]
            };
            let mut rows = Vec::new();
            for table in tables() {
                rows.push(row(&table.name, "r", table.columns.len(), Some(table)));
                for index in indexes(table) {
                    rows.push(row(&index.name, "i", index.columns.len(), None));
                }
            }
            rows.extend(catalog.views.values().map(|v| row(&v.name, "v", v.columns.len(), None)));
            (
                &[
                    ("oid", Integer),
                    ("relname", Text),
                    ("relnamespace", Integer),
                    ("reltype", Integer),
                    ("reloftype", Integer),
                    ("relowner", Integer),
                    ("relam", Integer),
                    ("relfilenode", Integer),
                    ("reltablespace", Integer),
                    ("relpages", Integer),
                    ("reltuples", Integer),
                    ("relallvisible", Integer),
                    ("reltoastrelid", Integer),
                    ("relhasindex", Boolean),
                    ("relisshared", Boolean),
                    ("relpersistence", Text),
                    ("relkind", Text),
                    ("relnatts", Integer),
                    ("relchecks", Integer),
                    ("relhasrules", Boolean),
                    ("relhastriggers", Boolean),
                    ("relhassubclass", Boolean),
                    ("relrowsecurity", Boolean),
                    ("relforcerowsecurity", Boolean),
                    ("relispopulated", Boolean),
                    ("relreplident", Text),
                    ("relispartition", Boolean),
                    ("reloptions", Type::Array(Element::Text)),
                    ("relacl", Text),
                    ("relpartbound", Text),
                ],
                rows,
            )
        }
        "pg_attribute" => {
            let row = |of: &str,
                       name: &str,
                       at: usize,
                       ty: Option<Type>,
                       more: (i64, bool, bool, bool)| {
                let (_, oid, length, ..) = type_row(ty);
                let (size, not_null, has_default, generated) = more;
                vec![
                    int(relation(of)),
                    text(name),
                    int(*oid),
                    int(-1),
                    int(*length),
                    count(at + 1),
                    int(0),
                    int(size),
                    text(if *length > 0 { "p" } else { "x" }),
                    text(""),
                    not_null.into(),
                    has_default.into(),
                    text(""),
                    text(if generated { "s" } else { "" }),
                    no.clone(),
                    Value::Boolean(true),
                    int(0),
                    int(0),
                    null.clone(),
                ]
            };
            let mut rows = Vec::new();
            for table in tables() {
                for (i, c) in table.columns.iter().enumerate() {
                    let more = (
                        modifier(c.size),
                        c.not_null || table.primary_key.contains(&i),
                        default(table, i).is_some(),
                        c.generated.is_some(),
                    );
                    rows.push(row(&table.name, &c.name, i, Some(c.ty), more));
                }
                for index in indexes(table) {
                    for (i, at) in index.columns.iter().enumerate() {
                        let c = table.at(*at);
                        let more = (modifier(c.size), false, false, false);
                        rows.push(row(&index.name, &c.name, i, Some(c.ty), more));
                    }
                }
            }
            for (view, columns) in views {
                for (i, (name, ty)) in columns.iter().enumerate() {
                    rows.push(row(view, name, i, *ty, (-1, false, false, false)));
                }
            }
            (
                &[
                    ("attrelid", Integer),
                    ("attname", Text),
                    ("atttypid", Integer),
                    ("attstattarget", Integer),
                    ("attlen", Integer),
                    ("attnum", Integer),
                    ("attndims", Integer),
                    ("atttypmod", Integer),
                    ("attstorage", Text),
                    ("attcompression", Text),
                    ("attnotnull", Boolean),
                    ("atthasdef", Boolean),
                    ("attidentity", Text),
                    ("attgenerated", Text),
                    ("attisdropped", Boolean),
                    ("attislocal", Boolean),
                    ("attinhcount", Integer),
                    ("attcollation", Integer),
                    ("attoptions", Text),
                ],
                rows,
            )
        }
        "pg_attrdef" => {
            let mut rows = Vec::new();
            for table in tables() {
                for at in 0..table.columns.len() {
                    if let Some(sql) = default(table, at) {
                        let of = relation(&table.name);
                        let oid = number("default", &format!("{}.{at}", table.name));
                        rows.push(vec![int(oid), int(of), count(at + 1), text(sql)]);
                    }
                }
            }
            (&[("oid", Integer), ("adrelid", Integer), ("adnum", Integer), ("adbin", Text)], rows)
        }
        "pg_index" => {
            let mut rows = Vec::new();
            for table in tables() {
                for index in indexes(table) {
                    let filter = index.index.and_then(|index| index.filter.as_ref());
                    // 1 if it falls, and 2 if NULL comes first. PostgreSQL has a type
                    // of its own for this, which looks like a text.
                    let falls = |i: usize| index.index.is_some_and(|index| index.falls[i]);
                    let orders: Vec<_> = (0..index.columns.len())
                        .map(|i| if falls(i) { "1" } else { "2" })
                        .collect();
                    rows.push(vec![
                        int(relation(&index.name)),
                        int(relation(&table.name)),
                        count(index.columns.len()),
                        count(index.columns.len()),
                        index.unique.into(),
                        index.primary.into(),
                        no.clone(),
                        Value::Boolean(true),
                        no.clone(),
                        Value::Boolean(true),
                        Value::Boolean(true),
                        no.clone(),
                        no.clone(),
                        list(&index.columns),
                        text(orders.join(" ")),
                        integers(index.columns.iter().map(|_| 0)),
                        null.clone(),
                        filter.map_or(Value::Null, |filter| text(filter.expr.to_string())),
                    ]);
                }
            }
            (
                &[
                    ("indexrelid", Integer),
                    ("indrelid", Integer),
                    ("indnatts", Integer),
                    ("indnkeyatts", Integer),
                    ("indisunique", Boolean),
                    ("indisprimary", Boolean),
                    ("indisexclusion", Boolean),
                    ("indimmediate", Boolean),
                    ("indisclustered", Boolean),
                    ("indisvalid", Boolean),
                    ("indisready", Boolean),
                    ("indisreplident", Boolean),
                    ("indnullsnotdistinct", Boolean),
                    ("indkey", Type::Array(Element::Integer)),
                    ("indoption", Text),
                    ("indclass", Type::Array(Element::Integer)),
                    ("indexprs", Text),
                    ("indpred", Text),
                ],
                rows,
            )
        }
        "pg_constraint" => {
            let mut rows = Vec::new();
            for table in tables() {
                for c in constraints(table, catalog) {
                    rows.push(vec![
                        int(number("constraint", &c.name)),
                        text(&c.name),
                        int(PUBLIC),
                        text(c.kind),
                        no.clone(),
                        no.clone(),
                        Value::Boolean(true),
                        int(relation(&table.name)),
                        int(0),
                        int(c.index),
                        int(0),
                        int(c.parent),
                        list(&c.columns),
                    ]);
                }
            }
            (
                &[
                    ("oid", Integer),
                    ("conname", Text),
                    ("connamespace", Integer),
                    ("contype", Text),
                    ("condeferrable", Boolean),
                    ("condeferred", Boolean),
                    ("convalidated", Boolean),
                    ("conrelid", Integer),
                    ("contypid", Integer),
                    ("conindid", Integer),
                    ("conparentid", Integer),
                    ("confrelid", Integer),
                    ("conkey", Type::Array(Element::Integer)),
                ],
                rows,
            )
        }
        "pg_trigger" => {
            let mut rows = Vec::new();
            for table in tables() {
                for trigger in &table.triggers {
                    let name = &trigger.name.name;
                    rows.push(vec![
                        int(number("trigger", name)),
                        int(relation(&table.name)),
                        int(0),
                        text(name),
                        text("O"),
                        no.clone(),
                    ]);
                }
            }
            (
                &[
                    ("oid", Integer),
                    ("tgrelid", Integer),
                    ("tgparentid", Integer),
                    ("tgname", Text),
                    ("tgenabled", Text),
                    ("tgisinternal", Boolean),
                ],
                rows,
            )
        }
        "pg_type" => (
            &[
                ("oid", Integer),
                ("typname", Text),
                ("typnamespace", Integer),
                ("typowner", Integer),
                ("typlen", Integer),
                ("typtype", Text),
                ("typcategory", Text),
                ("typrelid", Integer),
                ("typelem", Integer),
                ("typarray", Integer),
                ("typnotnull", Boolean),
                ("typbasetype", Integer),
                ("typtypmod", Integer),
                ("typcollation", Integer),
                ("typdefault", Text),
            ],
            TYPES
                .iter()
                .map(|(_, oid, length, name, _, category)| {
                    vec![
                        int(*oid),
                        text(name),
                        int(11),
                        int(OWNER),
                        int(*length),
                        text("b"),
                        text(category),
                        int(0),
                        int(0),
                        int(0),
                        no.clone(),
                        int(0),
                        int(-1),
                        int(0),
                        null.clone(),
                    ]
                })
                .collect(),
        ),
        "pg_am" => (
            &[("oid", Integer), ("amname", Text), ("amtype", Text)],
            vec![
                vec![int(HEAP), text("heap"), text("t")],
                vec![int(BTREE), text("btree"), text("i")],
            ],
        ),
        "pg_database" => (
            &[
                ("oid", Integer),
                ("datname", Text),
                ("datdba", Integer),
                ("encoding", Integer),
                ("datlocprovider", Text),
                ("datistemplate", Boolean),
                ("datallowconn", Boolean),
                ("datcollate", Text),
                ("datctype", Text),
                ("daticulocale", Text),
                ("daticurules", Text),
                ("datacl", Text),
            ],
            vec![vec![
                int(1),
                text("quarry"),
                int(OWNER),
                int(6),
                text("c"),
                no.clone(),
                Value::Boolean(true),
                text("C.UTF-8"),
                text("C.UTF-8"),
                null.clone(),
                null.clone(),
                null.clone(),
            ]],
        ),
        "pg_tables" => (
            &[
                ("schemaname", Text),
                ("tablename", Text),
                ("tableowner", Text),
                ("hasindexes", Boolean),
            ],
            tables()
                .map(|t| {
                    vec![
                        text("public"),
                        text(&t.name),
                        text("quarry"),
                        (!indexes(t).is_empty()).into(),
                    ]
                })
                .collect(),
        ),
        "pg_views" => (
            &[("schemaname", Text), ("viewname", Text), ("viewowner", Text), ("definition", Text)],
            catalog
                .views
                .values()
                .map(|v| {
                    vec![text("public"), text(&v.name), text("quarry"), text(v.query.to_string())]
                })
                .collect(),
        ),
        "pg_indexes" => (
            &[("schemaname", Text), ("tablename", Text), ("indexname", Text), ("indexdef", Text)],
            tables()
                .flat_map(|t| indexes(t))
                .map(|i| vec![text("public"), text(&i.table.name), text(&i.name), text(i.sql())])
                .collect(),
        ),
        // Nothing of this kind exists here.
        "pg_tablespace" => (&[("oid", Integer), ("spcname", Text), ("spcowner", Integer)], vec![]),
        "pg_collation" => {
            (&[("oid", Integer), ("collname", Text), ("collnamespace", Integer)], vec![])
        }
        "pg_description" => (
            &[
                ("objoid", Integer),
                ("classoid", Integer),
                ("objsubid", Integer),
                ("description", Text),
            ],
            vec![],
        ),
        "pg_inherits" => (
            &[
                ("inhrelid", Integer),
                ("inhparent", Integer),
                ("inhseqno", Integer),
                ("inhdetachpending", Boolean),
            ],
            vec![],
        ),
        "pg_sequence" => (
            &[
                ("seqrelid", Integer),
                ("seqtypid", Integer),
                ("seqstart", Integer),
                ("seqincrement", Integer),
                ("seqmax", Integer),
                ("seqmin", Integer),
                ("seqcache", Integer),
                ("seqcycle", Boolean),
            ],
            vec![],
        ),
        "pg_opclass" => (&[("oid", Integer), ("opcname", Text), ("opcdefault", Boolean)], vec![]),
        "pg_enum" => (
            &[
                ("oid", Integer),
                ("enumtypid", Integer),
                ("enumsortorder", Real),
                ("enumlabel", Text),
            ],
            vec![],
        ),
        "pg_rewrite" => (&[("oid", Integer), ("rulename", Text), ("ev_class", Integer)], vec![]),
        "pg_proc" => (
            &[("oid", Integer), ("proname", Text), ("pronamespace", Integer), ("prokind", Text)],
            vec![],
        ),
        "information_schema.tables" => {
            let row =
                |name: &str, kind| vec![text("quarry"), text("public"), text(name), text(kind)];
            let views = catalog.views.values().map(|v| row(&v.name, "VIEW"));
            (
                &[
                    ("table_catalog", Text),
                    ("table_schema", Text),
                    ("table_name", Text),
                    ("table_type", Text),
                ],
                tables().map(|t| row(&t.name, "BASE TABLE")).chain(views).collect(),
            )
        }
        "information_schema.columns" => {
            let row = |of: &str, at: usize, name: &str, ty, size: Option<(i64, i64)>| {
                let part = |n: Option<i64>| n.map_or(Value::Null, Value::Integer);
                let ty = text(type_row(ty).4);
                let (digits, scale) = (part(size.map(|s| s.0)), part(size.map(|s| s.1)));
                let mut row =
                    vec![text("quarry"), text("public"), text(of), text(name), count(at + 1)];
                row.extend([
                    Value::Null,
                    yes_no(true),
                    ty,
                    digits,
                    scale,
                    text("NEVER"),
                    Value::Null,
                ]);
                row
            };
            let mut rows = Vec::new();
            for table in tables() {
                for (at, c) in table.columns.iter().enumerate() {
                    let mut row = row(&table.name, at, &c.name, Some(c.ty), c.size);
                    row[6] = yes_no(!c.not_null && !table.primary_key.contains(&at));
                    let value = default(table, at).map_or(Value::Null, text);
                    if c.generated.is_some() {
                        (row[10], row[11]) = (text("ALWAYS"), value);
                    } else {
                        row[5] = value;
                    }
                    rows.push(row);
                }
            }
            for (view, columns) in views {
                for (at, (name, ty)) in columns.iter().enumerate() {
                    rows.push(row(view, at, name, *ty, None));
                }
            }
            (
                &[
                    ("table_catalog", Text),
                    ("table_schema", Text),
                    ("table_name", Text),
                    ("column_name", Text),
                    ("ordinal_position", Integer),
                    ("column_default", Text),
                    ("is_nullable", Text),
                    ("data_type", Text),
                    ("numeric_precision", Integer),
                    ("numeric_scale", Integer),
                    ("is_generated", Text),
                    ("generation_expression", Text),
                ],
                rows,
            )
        }
        "information_schema.table_constraints" => {
            let mut rows = Vec::new();
            for table in tables() {
                for c in constraints(table, catalog) {
                    let kind = match c.kind {
                        "p" => "PRIMARY KEY",
                        "u" => "UNIQUE",
                        "c" => "CHECK",
                        _ => "FOREIGN KEY",
                    };
                    rows.push(
                        [
                            text("public"),
                            text(c.name),
                            text("public"),
                            text(&table.name),
                            text(kind),
                        ]
                        .into(),
                    );
                }
            }
            (
                &[
                    ("constraint_schema", Text),
                    ("constraint_name", Text),
                    ("table_schema", Text),
                    ("table_name", Text),
                    ("constraint_type", Text),
                ],
                rows,
            )
        }
        "information_schema.key_column_usage" => {
            let mut rows = Vec::new();
            for table in tables() {
                for c in constraints(table, catalog) {
                    for (i, at) in c.columns.iter().enumerate() {
                        rows.push(vec![
                            text("public"),
                            text(&c.name),
                            text("public"),
                            text(&table.name),
                            text(&table.columns[*at].name),
                            count(i + 1),
                        ]);
                    }
                }
            }
            (
                &[
                    ("constraint_schema", Text),
                    ("constraint_name", Text),
                    ("table_schema", Text),
                    ("table_name", Text),
                    ("column_name", Text),
                    ("ordinal_position", Integer),
                ],
                rows,
            )
        }
        // The functions below look things up here. A column of an index is a
        // part of it.
        "quarry_objects" => {
            let mut rows = Vec::new();
            let mut add = |oid: i64, part: usize, name: &str, sql: String| {
                rows.push(vec![int(oid), count(part), text(name), text(sql)]);
            };
            for table in tables() {
                add(relation(&table.name), 0, &table.name, table.to_sql());
                for index in indexes(table) {
                    let oid = relation(&index.name);
                    add(oid, 0, &index.name, index.sql());
                    for i in 0..index.columns.len() {
                        add(oid, i + 1, "", index.column(i));
                    }
                }
                for c in constraints(table, catalog) {
                    add(number("constraint", &c.name), 0, &c.name, c.sql);
                }
                for trigger in &table.triggers {
                    let name = &trigger.name.name;
                    let sql = Statement::CreateTrigger((**trigger).clone()).to_string();
                    add(number("trigger", name), 0, name, sql);
                }
            }
            for view in catalog.views.values() {
                add(relation(&view.name), 0, &view.name, format!(" {};", view.query));
            }
            (
                &[
                    ("object_id", Integer),
                    ("object_part", Integer),
                    ("object_name", Text),
                    ("object_sql", Text),
                ],
                rows,
            )
        }
        _ => return None,
    })
}

/// What a call to one of PostgreSQL's own functions stands for.
pub fn call(call: &Call) -> Option<Result<Expr>> {
    let arg = |i: usize| call.args.get(i).map_or("NULL".to_owned(), ToString::to_string);
    let find = |what: &str, id: &str, part: &str| {
        format!(
            "(SELECT {what} FROM quarry_objects WHERE object_id = {id} AND object_part = {part})"
        )
    };
    let first = arg(0);
    let sql = match call.name.name.as_str() {
        "pg_get_userbyid" => "'quarry'".into(),
        "pg_table_is_visible"
        | "pg_type_is_visible"
        | "pg_function_is_visible"
        | "pg_collation_is_visible" => "TRUE".into(),
        "pg_relation_is_publishable" => "FALSE".into(),
        "pg_encoding_to_char" => "'UTF8'".into(),
        "obj_description"
        | "col_description"
        | "shobj_description"
        | "pg_table_size"
        | "pg_relation_size"
        | "pg_total_relation_size"
        | "pg_get_function_result"
        | "pg_get_function_arguments"
        | "pg_get_ruledef"
        | "pg_get_serial_sequence"
        // Only for parts of tables that do not exist here.
        | "json_build_object" => "NULL".into(),
        "pg_size_pretty" => format!("CAST({first} AS TEXT)"),
        "pg_get_expr" => first,
        "current_setting" => {
            format!("CASE {first} WHEN 'default_table_access_method' THEN 'heap' ELSE '' END")
        }
        "pg_partition_ancestors" => format!("CAST({first} AS INTEGER)"),
        "pg_get_constraintdef" | "pg_get_triggerdef" | "pg_get_viewdef" => {
            find("object_sql", &first, "0")
        }
        "pg_get_indexdef" => {
            let part = if call.args.len() > 1 { arg(1) } else { "0".into() };
            find("object_sql", &first, &part)
        }
        "current_schema" => "'public'".into(),
        "current_database" => "'quarry'".into(),
        "version" => format!("'PostgreSQL 16.0, played by Quarry {}'", env!("CARGO_PKG_VERSION")),
        "regnamespace" => format!("(SELECT nspname FROM pg_namespace WHERE oid = {first})"),
        "regclass" => match call.args.first().map(|arg| &arg.kind) {
            // A name becomes a number, and a number a name.
            Some(ExprKind::Literal(Value::Text(name))) => match name.parse::<i64>() {
                Ok(oid) => oid.to_string(),
                Err(_) => {
                    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
                    relation(name).to_string()
                }
            },
            Some(ExprKind::Param(_)) => {
                format!(
                    "(SELECT object_id FROM quarry_objects WHERE object_name = {first} LIMIT 1)"
                )
            }
            _ => find("object_name", &first, "0"),
        },
        "format_type" => {
            let cases = TYPES.map(|(_, oid, _, _, name, _)| format!("WHEN {oid} THEN '{name}'"));
            let size = arg(1);
            format!(
                "CASE {first} {} ELSE '???' END || CASE WHEN {first} = 1700 AND {size} > 0 \
                 THEN '(' || ({size} - 4) / 65536 || ',' || ({size} - 4) % 65536 || ')' ELSE '' END",
                cases.join(" ")
            )
        }
        _ => return None,
    };
    let span = call.name.span;
    Some(parse_expr(&sql).map(|expr| Expr { span, ..expr }).map_err(|error| error.at(span)))
}
