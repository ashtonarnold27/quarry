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

/// Recognizes questions to the catalog of PostgreSQL by a phrase in them.
fn catalog(sql: &str) -> Option<String> {
    let list = sql.contains("pg_catalog.pg_class c") && sql.contains(r#"n.nspname as "Schema""#);
    if list && sql.contains("c.relkind IN ('r','p',") {
        // \dt and \d in psql
        let kinds = if sql.contains("'v'") { "'table', 'view'" } else { "'table'" };
        return Some(format!(
            r#"SELECT 'public' AS "Schema", name AS "Name", kind AS "Type", 'quarry' AS "Owner"
               FROM quarry_tables WHERE kind IN ({kinds}) ORDER BY name"#
        ));
    }
    if let Some((_, rest)) = sql.split_once("pg_catalog.pg_class.relname IN (") {
        // SQLAlchemy, before it creates tables
        let (names, _) = rest.split_once(')')?;
        return Some(format!("SELECT name AS relname FROM quarry_tables WHERE name IN ({names})"));
    }
    if sql.contains("to_regtype(") {
        // psycopg looks for types from extensions, and there are none.
        return Some("SELECT name, 0 AS oid FROM quarry_tables WHERE FALSE".into());
    }
    None
}
