//! Quarry: a SQL database engine written from scratch.
//!
//! ```
//! use quarry::{Database, Value};
//!
//! let database = Database::in_memory();
//! let mut connection = database.connect();
//! connection.execute(
//!     "CREATE TABLE pets (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
//!      INSERT INTO pets (name) VALUES ('Ink'), ('Moss');",
//! )?;
//! let rows = connection.query("SELECT name FROM pets ORDER BY id")?;
//! assert_eq!(rows[1][0], Value::from("Moss"));
//! # Ok::<(), quarry::Error>(())
//! ```

mod again;
pub mod array;
pub mod catalog;
mod change;
pub mod codec;
pub mod date;
pub mod db;
pub mod decimal;
mod describe;
pub mod error;
pub mod exec;
pub mod explain;
pub mod plan;
mod regex;
mod schema;
pub mod sql;
pub mod storage;
pub mod time;
mod trigger;
pub mod util;
mod vacuum;
pub mod value;

pub use db::{Connection, Database, Field, Outcome, Prepared};
pub use describe::Description;
pub use error::{Error, ErrorKind, Result};
pub use value::{Row, Type, Value};
