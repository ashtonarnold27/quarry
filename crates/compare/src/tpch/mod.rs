//! TPC-H, the usual benchmark for questions about a business: 8 tables and 22
//! queries. The tables come from `tpchgen`, which makes the same rows as the
//! official generator. Money is a `REAL` here, and a `DECIMAL` there.

use std::fmt::Display;

use tpchgen::generators::{
    CustomerGenerator, LineItemGenerator, NationGenerator, OrderGenerator, PartGenerator,
    PartSuppGenerator, RegionGenerator, SupplierGenerator,
};

const SCHEMA: &str = include_str!("schema.sql");
const INDEXES: &str = include_str!("indexes.sql");
const QUERIES: &str = include_str!("queries.sql");

/// Everything that fills a database, in order. At scale 1 the largest table has
/// six million rows.
pub fn statements(scale: f64) -> Vec<String> {
    let mut out = vec!["BEGIN".to_string(), SCHEMA.to_string()];
    insert(&mut out, "region", RegionGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "nation", NationGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "part", PartGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "supplier", SupplierGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "partsupp", PartSuppGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "customer", CustomerGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "orders", OrderGenerator::new(scale, 1, 1).iter());
    insert(&mut out, "lineitem", LineItemGenerator::new(scale, 1, 1).iter());
    out.push(INDEXES.to_string());
    out.push("COMMIT".to_string());
    out
}

/// The generator writes a row as `1|a text|2.50|`.
fn insert(out: &mut Vec<String>, table: &str, rows: impl Iterator<Item = impl Display>) {
    let mut rows = rows.peekable();
    while rows.peek().is_some() {
        let batch: Vec<String> = rows
            .by_ref()
            .take(500)
            .map(|row| {
                let line = row.to_string();
                let fields = line.trim_end_matches('|').split('|').map(|field| {
                    let number = field.parse::<f64>().is_ok();
                    if number {
                        field.to_string()
                    } else {
                        format!("'{}'", field.replace('\'', "''"))
                    }
                });
                format!("({})", fields.collect::<Vec<_>>().join(", "))
            })
            .collect();
        out.push(format!("INSERT INTO {table} VALUES {}", batch.join(", ")));
    }
}

pub struct Query {
    pub number: usize,
    pub name: &'static str,
    pub sql: String,
}

impl Query {
    /// SQLite keeps dates as text.
    pub fn for_sqlite(&self) -> String {
        let mut sql = self.sql.clone();
        for date in ["l_shipdate", "o_orderdate"] {
            let text = format!("CAST(substr({date}, 1, 4) AS INTEGER)");
            sql = sql.replace(&format!("year({date})"), &text);
        }
        sql
    }
}

pub fn queries(scale: f64) -> Vec<Query> {
    let parts = QUERIES.split("-- ").skip(1).enumerate();
    parts
        .map(|(i, part)| {
            let (name, sql) = part.split_once('\n').expect("a name comes first");
            let sql = sql.trim().trim_end_matches(';');
            // The benchmark says that this share shrinks as the data grows.
            let sql = sql.replace("{fraction}", &format!("{:.10}", 0.0001 / scale));
            Query { number: i + 1, name, sql }
        })
        .collect()
}
