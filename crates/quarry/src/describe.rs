//! What a statement needs and gives, found out without running it.

use std::sync::Arc;

use crate::db::{Connection, Field, Prepared, bind_conflict, insert_targets, suggest_fields};
use crate::error::Result;
use crate::plan::bind::Binder;
use crate::plan::{Columns, Scalar};
use crate::sql::ast::Statement;
use crate::value::Type;

#[derive(Clone, Debug, PartialEq)]
pub struct Description {
    /// The type that each parameter should have. None if any will do.
    pub params: Vec<Option<Type>>,
    /// The columns of the result, if the statement gives rows.
    pub fields: Option<Vec<Field>>,
}

impl Connection {
    /// Looks at a statement whose parameters have no values yet. A driver uses
    /// this to turn what it was given into values of the right types.
    pub fn describe(&self, prepared: &Prepared) -> Result<Description> {
        self.describe_for(prepared, &[])
    }

    /// The same, for a driver that named some of the types itself. What comes
    /// of `$1 + INTERVAL '1 day'` depends on that.
    pub fn describe_for(&self, prepared: &Prepared, named: &[Option<Type>]) -> Result<Description> {
        let timed = |ty: &Type| matches!(ty, Type::Timestamp | Type::Interval);
        // All other types bend to what the statement wants.
        let sent = named;
        let named: Vec<_> = named.iter().map(|ty| ty.filter(timed)).collect();
        let found = self.look_at(prepared, &named, sent)?;
        let wanted: Vec<_> = found.params.iter().map(|ty| ty.filter(timed)).collect();
        // One place can tell what a parameter is in all the others.
        if wanted.iter().any(Option::is_some) && wanted != named {
            return self.look_at(prepared, &wanted, sent);
        }
        Ok(found)
    }

    /// `named` decides what types mean, and `sent` is asked last, as in
    /// `SELECT $1`.
    fn look_at(
        &self,
        prepared: &Prepared,
        named: &[Option<Type>],
        sent: &[Option<Type>],
    ) -> Result<Description> {
        let catalog = self.catalog()?;
        let mut binder = Binder::new(&catalog, &[]);
        let named = named.iter().enumerate();
        let named = named.map(|(i, ty)| binder.columns.add(format!("${}", i + 1), *ty));
        let named: Vec<_> = named.collect();
        let params = named.clone();
        binder.open = Some(named);
        let fields = match prepared.statement() {
            Statement::Query(query) => {
                let outputs = binder.query(query)?.outputs;
                let field = |(name, id): (Arc<str>, _)| {
                    let ty = binder.columns.get(id).ty.or_else(|| binder.columns.wanted(id));
                    let ty =
                        ty.or_else(|| *sent.get(params.iter().position(|param| *param == id)?)?);
                    Field { name: name.to_string(), ty }
                };
                Some(outputs.into_iter().map(field).collect())
            }
            Statement::Insert(insert) => {
                let table = catalog.table(&insert.table)?;
                let targets = insert_targets(table, &insert.columns)?;
                if let Some(conflict) = &insert.on_conflict {
                    bind_conflict(&mut binder, table, conflict)?;
                }
                binder.insert_source(table, &targets, &insert.source)?;
                returned(binder.returning(table, None, &insert.returning)?, table, &binder.columns)
            }
            Statement::Update(update) => {
                let table = catalog.table(&update.table)?;
                binder.change(table, update)?;
                let returning =
                    binder.returning(table, update.alias.as_ref(), &update.returning)?;
                returned(returning, table, &binder.columns)
            }
            Statement::Delete(delete) => {
                let table = catalog.table(&delete.table)?;
                binder.removal(table, delete)?;
                let returning =
                    binder.returning(table, delete.alias.as_ref(), &delete.returning)?;
                returned(returning, table, &binder.columns)
            }
            Statement::Merge(merge) => {
                let table = catalog.table(&merge.table)?;
                binder.merge(table, merge)?;
                let returning = binder.returning(table, merge.alias.as_ref(), &merge.returning)?;
                returned(returning, table, &binder.columns)
            }
            Statement::CreateTableAs { query, .. } => {
                binder.query(query)?;
                None
            }
            Statement::Suggest(_) => Some(suggest_fields()),
            Statement::Explain { .. } => {
                Some(vec![Field { name: "plan".into(), ty: Some(Type::Text) }])
            }
            _ => None,
        };
        let params = binder.open.take().unwrap_or_default();
        let params = params
            .into_iter()
            .map(|id| binder.columns.get(id).ty.or_else(|| binder.columns.wanted(id)));
        let params = params.collect();
        Ok(Description { params, fields })
    }
}

/// The columns of a `RETURNING`, whose expressions are over the places of a row.
fn returned(
    exprs: Vec<(Arc<str>, Scalar)>,
    table: &crate::catalog::Table,
    columns: &Columns,
) -> Option<Vec<Field>> {
    if exprs.is_empty() {
        return None;
    }
    let fields = exprs.into_iter().map(|(name, expr)| {
        let ty = match &expr {
            Scalar::Slot(slot) => Some(table.columns[*slot].ty),
            other => other.ty(columns),
        };
        Field { name: name.to_string(), ty }
    });
    Some(fields.collect())
}
