//! Clients ask PostgreSQL about itself, often without being told to. A few of
//! those questions have an answer here too.

pub enum Courtesy {
    /// Nothing happens, and this is reported.
    Ignore(&'static str),
    /// Another statement gives the answer.
    Instead(String),
}

pub fn courtesy(sql: &str) -> Option<Courtesy> {
    let instead = |sql: &str| Some(Courtesy::Instead(sql.into()));
    let text = sql.trim().trim_end_matches(';');
    let words: Vec<String> = text.split_whitespace().take(5).map(str::to_lowercase).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match &words[..] {
        // There are no such settings, and nothing is kept between statements.
        ["set" | "reset", ..] => Some(Courtesy::Ignore("SET")),
        ["discard", ..] => Some(Courtesy::Ignore("DISCARD ALL")),
        ["deallocate", ..] => Some(Courtesy::Ignore("DEALLOCATE")),
        ["show", "transaction", "isolation", "level"] | ["show", "transaction_isolation"] => {
            instead("SELECT 'serializable' AS transaction_isolation")
        }
        ["show", "standard_conforming_strings"] => {
            instead("SELECT 'on' AS standard_conforming_strings")
        }
        ["show", "server_version"] => instead("SELECT '16.0' AS server_version"),
        ["select", "version()" | "pg_catalog.version()"] => Some(Courtesy::Instead(format!(
            "SELECT 'PostgreSQL 16.0, played by Quarry {}' AS version",
            env!("CARGO_PKG_VERSION")
        ))),
        ["select", "current_schema()" | "current_schema"] => {
            instead("SELECT 'public' AS current_schema")
        }
        _ if text.contains("pg_") => catalog(text).map(Courtesy::Instead),
        _ => None,
    }
}

/// Changes questions to the catalog of PostgreSQL that need arrays or partitions,
/// which are not there. The others find [tables](quarry) that look the same.
fn catalog(sql: &str) -> Option<String> {
    // Parts of \d in psql about things that a database here never has.
    let foreign = [
        "FROM pg_catalog.pg_policy",
        "FROM pg_catalog.pg_statistic_ext",
        "FROM pg_catalog.pg_publication",
    ];
    if foreign.iter().any(|table| sql.contains(table)) {
        return Some("SELECT NULL AS nothing WHERE FALSE".into());
    }
    if let Some((before, rest)) = sql.split_once("CASE WHEN t.tgparentid != 0 THEN")
        && let Some((_, after)) = rest.split_once("END AS parent")
    {
        return Some(format!("{before} NULL AS parent {after}"));
    }
    if let Some((before, rest)) =
        sql.split_once("pg_catalog.array_to_string(c.reloptions || array(")
        && let Some((_, after)) = rest.split_once("), ', ')")
    {
        return Some(format!("{before} NULL {after}"));
    }
    if sql.contains("to_regtype(") {
        // psycopg looks for types from extensions, and there are none.
        return Some("SELECT name, 0 AS oid FROM quarry_tables WHERE FALSE".into());
    }
    None
}
