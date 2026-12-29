//! Statements that run when the rows of a table change.
//!
//! A trigger runs once for each row, after the whole statement is done and its
//! constraints hold. It sees the row before and after as `OLD` and `NEW`. To
//! the statements in a trigger these are parameters, one for each column, so
//! their plans are made once and serve for every row.

use std::sync::Arc;

use crate::catalog::{Catalog, Table};
use crate::db::{bind_conflict, insert_targets};
use crate::error::{Result, err};
use crate::plan::bind::{Binder, RowNames};
use crate::sql::ast::{CreateTrigger, Statement, TriggerEvent};
use crate::value::{Row, Value};

/// How often triggers may set each other off.
pub const MOST_NESTED: usize = 32;

/// A row that changed, in a table that has triggers for it.
pub struct Change {
    pub table: Arc<Table>,
    /// The row is new if there is no old one, and gone if there is no new one.
    pub old: Option<Row>,
    pub new: Option<Row>,
    /// The columns that an `UPDATE` names.
    pub set: Vec<usize>,
}

impl Change {
    /// The values that stand for the columns of `OLD` and then of `NEW`.
    pub fn params(&self) -> Vec<Value> {
        let width = self.table.columns.len();
        let row = |row: &Option<Row>| row.clone().unwrap_or_else(|| vec![Value::Null; width]);
        [row(&self.old), row(&self.new)].concat()
    }
}

impl CreateTrigger {
    pub fn names<'a>(&self, table: &'a Table) -> RowNames<'a> {
        let any = |test: fn(&TriggerEvent) -> bool| self.events.iter().any(test);
        RowNames {
            table,
            old: any(|event| *event != TriggerEvent::Insert),
            new: any(|event| *event != TriggerEvent::Delete),
        }
    }

    /// Whether this kind of change sets it off.
    pub fn is_for(&self, table: &Table, old: bool, new: bool, set: &[usize]) -> bool {
        self.events.iter().any(|event| match event {
            TriggerEvent::Insert => !old,
            TriggerEvent::Delete => !new,
            TriggerEvent::Update(names) => {
                let named = |name| table.column(name).is_ok_and(|column| set.contains(&column));
                old && new && (names.is_empty() || names.iter().any(named))
            }
        })
    }

    /// Looks up every name and checks every type.
    pub fn check(&self, catalog: &Catalog) -> Result<()> {
        let table = catalog.table(&self.table)?;
        for event in &self.events {
            if let TriggerEvent::Update(names) = event {
                names.iter().try_for_each(|name| table.column(name).map(drop))?;
            }
        }
        let binder = || {
            let mut binder = Binder::new(catalog, &[]);
            binder.reusable = true;
            binder.row = Some(self.names(table));
            binder
        };
        if let Some(when) = &self.when {
            binder().row_condition(when)?;
        }
        for statement in &self.body {
            let mut binder = binder();
            match statement {
                Statement::Query(query) => drop(binder.query(query)?),
                Statement::Insert(insert) => {
                    let into = catalog.table(&insert.table)?;
                    let targets = insert_targets(into, &insert.columns)?;
                    if let Some(conflict) = &insert.on_conflict {
                        bind_conflict(&mut binder, into, conflict)?;
                    }
                    binder.insert_source(into, &targets, &insert.source)?;
                }
                Statement::Update(update) => {
                    drop(binder.change(catalog.table(&update.table)?, update)?);
                }
                Statement::Delete(delete) => {
                    drop(binder.removal(catalog.table(&delete.table)?, delete)?);
                }
                _ => {
                    return Err(err!(Unsupported, "a trigger can only ask and change rows"));
                }
            }
        }
        Ok(())
    }
}
