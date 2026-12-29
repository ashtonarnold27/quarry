//! `CREATE`, `ALTER` and `DROP`.

use std::sync::Arc;

use crate::catalog::{self, Catalog, Index, Table, View};
use crate::change::{Changes, bind_checks, build_index, parent_columns};
use crate::codec::{key_rowid, rowid_key};
use crate::error::{Result, err, fail};
use crate::exec::eval::NoEnv;
use crate::plan::bind::Binder;
use crate::sql::ast::*;
use crate::storage::btree::BTree;
use crate::storage::txn::Txn;
use crate::value::{Row, Value};

/// Runs a statement that changes the catalog. Gives the new catalog and what
/// was done.
pub fn change(
    txn: &mut Txn,
    catalog: &Catalog,
    statement: &Statement,
) -> Result<(Catalog, String)> {
    let mut catalog = catalog.clone();
    if txn.meta.catalog == 0 {
        txn.meta.catalog = BTree::create(txn)?.root;
    }
    let done = match statement {
        Statement::CreateTable(definition) => create_table(txn, &mut catalog, definition)?,
        Statement::CreateIndex(definition) => create_index(txn, &mut catalog, definition)?,
        Statement::CreateView(definition) => {
            catalog.check_free(&definition.name)?;
            let bound = Binder::new(&catalog, &[]).query(&definition.query)?;
            if !definition.columns.is_empty() && definition.columns.len() != bound.outputs.len() {
                let count = bound.outputs.len();
                return Err(err!(Name, "the view has {count} columns; name all or none of them")
                    .at(definition.name.span));
            }
            let view = View::from_definition(definition);
            catalog::save_view(txn, &view)?;
            let done = format!("Created view {}", view.name);
            catalog.views.insert(view.name.clone(), Arc::new(view));
            done
        }
        Statement::CreateTrigger(definition) => {
            if definition.if_not_exists && catalog.trigger(&definition.name.name).is_some() {
                return Ok((catalog, format!("Trigger {} exists already", definition.name)));
            }
            catalog.check_free(&definition.name)?;
            definition.check(&catalog)?;
            let trigger = CreateTrigger { if_not_exists: false, ..definition.clone() };
            catalog::save_trigger(txn, &trigger)?;
            let triggers = &mut catalog.table_mut(&trigger.table)?.triggers;
            let place = triggers.partition_point(|other| other.name.name < trigger.name.name);
            let done = format!("Created trigger {}", trigger.name);
            triggers.insert(place, Arc::new(trigger));
            done
        }
        Statement::Drop { kind, name, if_exists } => {
            drop_object(txn, &mut catalog, *kind, name, *if_exists)?
        }
        Statement::AlterTable { table, change } => alter(txn, &mut catalog, table, change)?,
        other => unreachable!("{other} does not change the catalog"),
    };
    Ok((catalog, done))
}

fn create_table(txn: &mut Txn, catalog: &mut Catalog, definition: &CreateTable) -> Result<String> {
    let name = &definition.name;
    if definition.if_not_exists && catalog.tables.contains_key(&name.name) {
        return Ok(format!("Table {name} exists already"));
    }
    catalog.check_free(name)?;
    if name.name.starts_with("quarry_") {
        return Err(err!(Name, "names that begin with quarry_ are reserved").at(name.span));
    }
    let mut definition = definition.clone();
    definition.if_not_exists = false;
    let mut table = Table::from_definition(&definition, 0)?;
    table.root = BTree::create(txn)?.root;

    for key in table.unique_keys()? {
        let ending = if key == table.primary_key {
            "pkey".into()
        } else {
            format!(
                "{}_key",
                key.iter().map(|&i| &*table.columns[i].name).collect::<Vec<_>>().join("_")
            )
        };
        let base = format!("{}_{ending}", table.name);
        let taken = |name: &str| {
            catalog.index(name).is_some()
                || catalog.tables.contains_key(name)
                || table.indexes.iter().any(|i| i.name == name)
        };
        let mut index_name = base.clone();
        let mut number = 1;
        while taken(&index_name) {
            number += 1;
            index_name = format!("{base}{number}");
        }
        let index = Index {
            name: index_name,
            table: table.name.clone(),
            root: BTree::create(txn)?.root,
            falls: vec![false; key.len()],
            columns: key,
            filter: None,
            unique: true,
            automatic: true,
            imagined: None,
        };
        table.indexes.push(Arc::new(index));
    }
    let table = Arc::new(table);
    bind_checks(catalog, &table)?;
    catalog.tables.insert(table.name.clone(), table.clone());
    check_foreign_keys(catalog, &table)?;
    catalog::save_table(txn, &table)?;
    for index in &table.indexes {
        catalog::save_index(txn, &table, index)?;
    }
    Ok(format!("Created table {}", table.name))
}

/// Each foreign key must point at columns that are unique, and of the same
/// types.
fn check_foreign_keys(catalog: &Catalog, table: &Table) -> Result<()> {
    for key in &table.foreign_keys {
        let Some(parent) = catalog.tables.get(&key.parent) else {
            return Err(catalog.table(&Ident::new(&key.parent)).expect_err("it is missing"));
        };
        let columns = parent_columns(parent, key)?;
        let shown = parent.column_names(&columns);
        let same = |other: &[usize]| {
            other.len() == columns.len() && other.iter().all(|c| columns.contains(c))
        };
        let unique = same(&parent.primary_key)
            || parent.indexes.iter().any(|i| i.is_key() && same(&i.columns));
        if columns.is_empty() || !unique {
            let what = if shown.is_empty() {
                "no primary key".into()
            } else {
                format!("no unique key on ({shown})")
            };
            fail!(Constraint, "a foreign key cannot refer to {}, which has {what}", parent.name);
        }
        if columns.len() != key.columns.len() {
            fail!(Constraint, "the foreign key to {} needs {} columns", parent.name, columns.len());
        }
        for (&own, &other) in key.columns.iter().zip(&columns) {
            let (own, other) = (&table.columns[own], &parent.columns[other]);
            if own.ty != other.ty {
                fail!(
                    Type,
                    "{}.{} is {} but refers to {}.{}, which is {}",
                    table.name,
                    own.name,
                    own.ty,
                    parent.name,
                    other.name,
                    other.ty
                );
            }
        }
    }
    Ok(())
}

fn create_index(txn: &mut Txn, catalog: &mut Catalog, definition: &CreateIndex) -> Result<String> {
    let name = &definition.name;
    if definition.if_not_exists && catalog.index(&name.name).is_some() {
        return Ok(format!("Index {name} exists already"));
    }
    catalog.check_free(name)?;
    let table = catalog.table_mut(&definition.table)?;
    let columns = table.index_columns(&definition.columns, definition.filter.is_some())?;
    let filter = Index::filter(table, definition.filter.as_ref())?;
    let index = Index {
        name: name.name.clone(),
        table: table.name.clone(),
        root: BTree::create(txn)?.root,
        columns,
        falls: definition.falls.clone(),
        filter,
        unique: definition.unique,
        automatic: false,
        imagined: None,
    };
    build_index(txn, table, &index)?;
    catalog::save_index(txn, table, &index)?;
    table.indexes.push(Arc::new(index));
    Ok(format!("Created index {}", name.name))
}

fn drop_object(
    txn: &mut Txn,
    catalog: &mut Catalog,
    kind: ObjectKind,
    name: &Ident,
    if_exists: bool,
) -> Result<String> {
    let key = &name.name;
    let exists = match kind {
        ObjectKind::Table => catalog.tables.contains_key(key),
        ObjectKind::Index => catalog.index(key).is_some(),
        ObjectKind::View => catalog.views.contains_key(key),
        ObjectKind::Trigger => catalog.trigger(key).is_some(),
    };
    if !exists {
        if if_exists {
            return Ok(format!("There was no {} {name}", kind.name()));
        }
        return Err(err!(Name, "there is no {} {name}", kind.name()).at(name.span));
    }
    match kind {
        ObjectKind::Table => {
            let users = catalog.children(key);
            if let Some((child, _)) = users.iter().find(|(child, _)| child.name != *key) {
                let error = err!(Constraint, "{} has a foreign key to {name}", child.name);
                return Err(error.at(name.span).hint(format!("drop {} first", child.name)));
            }
            let table = catalog.tables.remove(key).expect("it exists");
            for index in &table.indexes {
                index.tree().destroy(txn)?;
                catalog::remove(txn, "index", &index.name)?;
            }
            for trigger in &table.triggers {
                catalog::remove(txn, "trigger", &trigger.name.name)?;
            }
            table.tree().destroy(txn)?;
            catalog::remove(txn, "stats", key)?;
        }
        ObjectKind::Index => {
            let index = catalog.index(key).expect("it exists").clone();
            if index.automatic {
                let error = err!(Constraint, "a constraint of {} needs index {name}", index.table);
                return Err(error.at(name.span));
            }
            index.tree().destroy(txn)?;
            let table = catalog.table_mut(&Ident::new(&index.table))?;
            table.indexes.retain(|i| i.name != index.name);
            for (child, _) in catalog.children(&index.table) {
                check_foreign_keys(catalog, &child).map_err(|_| {
                    err!(Constraint, "a foreign key of {} needs index {name}", child.name)
                        .at(name.span)
                })?;
            }
        }
        ObjectKind::View => drop(catalog.views.remove(key)),
        ObjectKind::Trigger => {
            let table = catalog.trigger(key).expect("it exists").table.clone();
            catalog.table_mut(&table)?.triggers.retain(|trigger| trigger.name != *name);
        }
    }
    catalog::remove(txn, kind.name(), key)?;
    Ok(format!("Dropped {} {name}", kind.name()))
}

fn alter(
    txn: &mut Txn,
    catalog: &mut Catalog,
    name: &Ident,
    change: &TableChange,
) -> Result<String> {
    let table = catalog.table(name)?.clone();
    match change {
        TableChange::AddColumn(column) => add_column(txn, catalog, &table, column),
        TableChange::RenameTo(new) => {
            catalog.check_free(new)?;
            let swap = |table: &mut Option<Ident>, _: &mut Ident| {
                table.iter_mut().for_each(|t| *t = Ident::new(&new.name));
            };
            rename(txn, catalog, name, &swap, |definition| {
                if definition.name == *name {
                    definition.name = Ident::new(&new.name);
                }
                each_reference(definition, |references| {
                    if references.table == *name {
                        references.table = Ident::new(&new.name);
                    }
                });
            })?;
            Ok(format!("Renamed table {name} to {new}"))
        }
        TableChange::RenameColumn { from, to } => {
            table.column(from)?;
            if table.columns.iter().any(|c| *c.name == to.name) {
                return Err(err!(Name, "{name} already has a column {to}").at(to.span));
            }
            let swap = |ident: &mut Ident| {
                if ident == from {
                    *ident = Ident::new(&to.name);
                }
            };
            let in_expr = |_: &mut Option<Ident>, column: &mut Ident| swap(column);
            rename(txn, catalog, name, &in_expr, |definition| {
                if definition.name == *name {
                    definition.columns.iter_mut().for_each(|column| swap(&mut column.name));
                    for constraint in &mut definition.constraints {
                        match constraint {
                            TableConstraint::PrimaryKey(names)
                            | TableConstraint::Unique(names)
                            | TableConstraint::ForeignKey { columns: names, .. } => {
                                names.iter_mut().for_each(swap);
                            }
                            TableConstraint::Check(_) => {}
                        }
                    }
                }
                each_reference(definition, |references| {
                    if references.table == *name {
                        references.columns.iter_mut().for_each(swap);
                    }
                });
            })?;
            Ok(format!("Renamed column {from} to {to}"))
        }
        TableChange::DropColumn(column) => drop_column(txn, catalog, &table, column),
        TableChange::SetNotNull { column, not_null } => {
            let at = table.column(column)?;
            if !not_null && table.primary_key.contains(&at) {
                let error = err!(Constraint, "{column} belongs to the primary key of {name}");
                return Err(error.at(column.span));
            }
            constrain(txn, catalog, &table, |table| table.columns[at].not_null = *not_null)?;
            let may = if *not_null { "can no longer" } else { "can now" };
            Ok(format!("{column} {may} be NULL"))
        }
        TableChange::SetDefault { column, default } => {
            let at = table.column(column)?;
            if table.columns[at].generated.is_some() {
                let error = err!(Constraint, "{column} is computed, so it has no default");
                return Err(error.at(column.span));
            }
            // A row from before the column was added relies on the old default.
            rewrite(txn, &table, &table, |_| Ok(()))?;
            constrain(txn, catalog, &table, |table| table.columns[at].default.clone_from(default))?;
            let done = if default.is_some() { "has another" } else { "no longer has a" };
            Ok(format!("{column} {done} default"))
        }
        TableChange::AddConstraint(constraint) => {
            if let TableConstraint::PrimaryKey(_) | TableConstraint::Unique(_) = constraint {
                let error = err!(Unsupported, "a table gets its keys when it is made");
                return Err(error.at(name.span).hint("CREATE UNIQUE INDEX does the same"));
            }
            constrain(txn, catalog, &table, |table| table.constraints.push(constraint.clone()))?;
            Ok(format!("Added a constraint to {name}"))
        }
    }
}

/// Changes the rules for the rows of a table, and checks those that exist.
fn constrain(
    txn: &mut Txn,
    catalog: &mut Catalog,
    table: &Table,
    change: impl FnOnce(&mut CreateTable),
) -> Result<()> {
    let mut definition = table.definition.clone();
    change(&mut definition);
    let mut new = Table::from_definition(&definition, table.root)?;
    new.indexes.clone_from(&table.indexes);
    new.computed.clone_from(&table.computed);
    new.triggers.clone_from(&table.triggers);
    new.stats.clone_from(&table.stats);
    let new = Arc::new(new);
    bind_checks(catalog, &new)?;
    catalog::save_table(txn, &new)?;
    catalog.tables.insert(new.name.clone(), new.clone());
    check_foreign_keys(catalog, &new)?;
    Changes::new(txn, Arc::new(catalog.clone()), &NoEnv).recheck(&new)
}

fn add_column(
    txn: &mut Txn,
    catalog: &mut Catalog,
    table: &Arc<Table>,
    column: &ColumnDef,
) -> Result<String> {
    let name = &column.name;
    if column.primary_key || column.unique {
        let error = err!(Unsupported, "a new column cannot be unique from the start");
        return Err(error.at(name.span).hint("add the column, then CREATE UNIQUE INDEX"));
    }
    let mut definition = table.definition.clone();
    definition.columns.push(column.clone());
    // Old rows are not rewritten. They are read with the default value.
    let mut new = Table::from_definition(&definition, table.root)?;
    new.indexes.clone_from(&table.indexes);
    new.computed.clone_from(&table.computed);
    new.triggers.clone_from(&table.triggers);
    let default = &new.columns[new.columns.len() - 1].default;
    let is_empty = {
        let mut cursor = table.tree().cursor();
        cursor.first(txn)?;
        cursor.entry().is_none()
    };
    if new.columns[new.columns.len() - 1].computed_default.is_some() && !is_empty {
        let error = err!(Unsupported, "existing rows need a value that is the same for all");
        return Err(error.at(name.span).hint("add the column without a DEFAULT, then UPDATE it"));
    }
    if column.not_null && default.is_null() && column.generated.is_none() && !is_empty {
        let error = err!(Constraint, "{name} cannot be NULL, but existing rows have no value");
        return Err(error.at(name.span).hint("give the column a DEFAULT"));
    }
    if column.references.is_some() && !default.is_null() && !is_empty {
        let error = err!(Unsupported, "a new foreign key must start as NULL in existing rows");
        return Err(error.at(name.span));
    }
    let new = Arc::new(new);
    if column.generated.is_some() {
        rewrite(txn, table, &new, |row| {
            row.push(Value::Null);
            new.fill(row)
        })?;
    }
    if column.check.is_some() || (column.not_null && column.generated.is_some()) {
        let checks = bind_checks(catalog, &new)?;
        let mut cursor = new.tree().cursor();
        cursor.first(txn)?;
        while let Some(entry) = cursor.entry() {
            let row = new.decode_row(key_rowid(entry.key)?, &entry.value(txn)?)?;
            for (check, text) in &checks {
                if check.eval(&row, &NoEnv)? == Value::Boolean(false) {
                    fail!(Constraint, "existing rows do not satisfy CHECK ({text})");
                }
            }
            cursor.next(txn)?;
        }
    }
    // The old statistics do not know the column.
    catalog::remove(txn, "stats", &table.name)?;
    catalog::save_table(txn, &new)?;
    catalog.tables.insert(new.name.clone(), new.clone());
    check_foreign_keys(catalog, &new)?;
    Ok(format!("Added column {name} to {}", table.name))
}

fn drop_column(
    txn: &mut Txn,
    catalog: &mut Catalog,
    table: &Arc<Table>,
    column: &Ident,
) -> Result<String> {
    let at = table.column(column)?;
    let refuse = |user: String| Err(err!(Constraint, "{user} uses {column}").at(column.span));
    let used_by_index = |index: &Index| {
        let hint = format!("DROP INDEX {} first", index.name);
        refuse(format!("index {}", index.name)).map_err(|e| e.hint(hint))
    };
    if table.columns.len() == 1 {
        let error = err!(Constraint, "{column} is the only column of {}", table.name);
        return Err(error.at(column.span).hint("DROP TABLE removes all of it"));
    }
    if table.primary_key.contains(&at) {
        return refuse(format!("the primary key of {}", table.name));
    }
    if let Some(index) = table.indexes.iter().find(|i| i.columns.contains(&at)) {
        if index.automatic {
            return refuse(format!("a UNIQUE constraint of {}", table.name));
        }
        return used_by_index(index);
    }
    // A foreign key of this column alone goes with it.
    if table.foreign_keys.iter().any(|k| k.columns.len() > 1 && k.columns.contains(&at)) {
        return refuse(format!("a foreign key of {}", table.name));
    }

    let mut definition = table.definition.clone();
    definition.columns.remove(at);
    definition.constraints.retain(|constraint| match constraint {
        TableConstraint::ForeignKey { columns, .. } => columns[..] != [column.clone()],
        _ => true,
    });
    let mut new = match Table::from_definition(&definition, table.root) {
        Err(_) if definition.columns.iter().any(|c| c.generated.is_some()) => {
            return refuse(format!("a generated column of {}", table.name));
        }
        new => new?,
    };
    for index in &table.indexes {
        let mut index = (**index).clone();
        // Finds the places anew, or that the column is missing.
        let filter = Index::filter(&new, index.filter.as_ref().map(|f| &f.expr));
        let exprs: Vec<_> = index.columns.iter().map(|&c| table.source(c)).collect();
        (index.filter, index.columns) = match (filter, new.index_columns(&exprs, false)) {
            (Ok(filter), Ok(columns)) => (filter, columns),
            _ => return used_by_index(&index),
        };
        new.indexes.push(Arc::new(index));
    }
    new.triggers.clone_from(&table.triggers);
    let new = Arc::new(new);

    rewrite(txn, table, &new, |row| {
        row.remove(at);
        Ok(())
    })?;

    let working = working(catalog);
    // The old statistics count the column.
    catalog::remove(txn, "stats", &table.name)?;
    catalog::save_table(txn, &new)?;
    catalog.tables.insert(new.name.clone(), new.clone());
    if bind_checks(catalog, &new).is_err() {
        return refuse(format!("a CHECK of {}", table.name));
    }
    still_working(catalog, &working)?;
    Ok(format!("Dropped column {column} of {}", table.name))
}

/// Writes every row again as a row of another table, some at a time.
fn rewrite(
    txn: &mut Txn,
    old: &Table,
    new: &Table,
    change: impl Fn(&mut Row) -> Result<()>,
) -> Result<()> {
    let mut last = None;
    loop {
        let mut rows = Vec::new();
        let mut cursor = old.tree().cursor();
        match last {
            None => cursor.first(txn)?,
            Some(rowid) => {
                cursor.seek(txn, &rowid_key(rowid))?;
                cursor.next(txn)?;
            }
        }
        while let Some(entry) = cursor.entry().filter(|_| rows.len() < 1000) {
            let rowid = key_rowid(entry.key)?;
            let mut row = old.decode_row(rowid, &entry.value(txn)?)?;
            change(&mut row)?;
            rows.push((rowid, row));
            cursor.next(txn)?;
        }
        let Some((rowid, _)) = rows.last() else { return Ok(()) };
        last = Some(*rowid);
        for (rowid, row) in rows {
            old.tree().insert(txn, &rowid_key(rowid), &new.encode_row(&row))?;
        }
    }
}

fn each_reference(definition: &mut CreateTable, mut f: impl FnMut(&mut References)) {
    definition.columns.iter_mut().filter_map(|c| c.references.as_mut()).for_each(&mut f);
    for constraint in &mut definition.constraints {
        if let TableConstraint::ForeignKey { references, .. } = constraint {
            f(references);
        }
    }
}

/// Changes every column in an expression, given as its table and its name.
fn rename_in(expr: &mut Expr, change: &dyn Fn(&mut Option<Ident>, &mut Ident)) {
    let inside = |expr: &mut Expr| rename_in(expr, change);
    match &mut expr.kind {
        ExprKind::Column { table, name } => change(table, name),
        ExprKind::Literal(_)
        | ExprKind::Default
        | ExprKind::Param(_)
        | ExprKind::Exists(_)
        | ExprKind::Subquery(_) => {}
        ExprKind::Unary { expr, .. }
        | ExprKind::IsNull { expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::InQuery { expr, .. }
        | ExprKind::Quantified { expr, .. } => inside(expr),
        ExprKind::Binary { left, right, .. }
        | ExprKind::InArray { expr: left, array: right, .. } => {
            inside(left);
            inside(right);
        }
        ExprKind::Like { expr, pattern, .. } => {
            inside(expr);
            inside(pattern);
        }
        ExprKind::Between { expr, low, high, .. } => {
            inside(expr);
            inside(low);
            inside(high);
        }
        ExprKind::InList { expr, list, .. } => {
            inside(expr);
            list.iter_mut().for_each(&inside);
        }
        ExprKind::Case { operand, branches, otherwise } => {
            operand.iter_mut().chain(otherwise).for_each(|e| inside(e));
            for (when, then) in branches {
                inside(when);
                inside(then);
            }
        }
        ExprKind::Call(call) => call.args.iter_mut().for_each(&inside),
        ExprKind::Row(values) => values.iter_mut().for_each(&inside),
    }
}

/// Rewrites every table definition, and the catalog with them. `in_expr`
/// changes the expressions that belong to one table.
fn rename(
    txn: &mut Txn,
    catalog: &mut Catalog,
    name: &Ident,
    in_expr: &dyn Fn(&mut Option<Ident>, &mut Ident),
    mut change: impl FnMut(&mut CreateTable),
) -> Result<()> {
    let working = working(catalog);
    let old = std::mem::take(&mut catalog.tables);
    for table in old.values() {
        let mut definition = table.definition.clone();
        let own = definition.name == *name;
        if own {
            for column in &mut definition.columns {
                let exprs = column.check.iter_mut().chain(&mut column.generated);
                exprs.for_each(|expr| rename_in(expr, in_expr));
            }
            for constraint in &mut definition.constraints {
                if let TableConstraint::Check(check) = constraint {
                    rename_in(check, in_expr);
                }
            }
        }
        change(&mut definition);
        if definition == table.definition {
            catalog.tables.insert(table.name.clone(), table.clone());
            continue;
        }
        let mut new = Table::from_definition(&definition, table.root)?;
        new.stats.clone_from(&table.stats);
        if new.name != table.name {
            catalog::remove(txn, "table", &table.name)?;
            catalog::remove(txn, "stats", &table.name)?;
            if let Some(stats) = &table.stats {
                catalog::save_stats(txn, &new.name, stats)?;
            }
        }
        catalog::save_table(txn, &new)?;
        for index in &table.indexes {
            let mut index = Index { table: new.name.clone(), ..(**index).clone() };
            let mut exprs: Vec<_> = index.columns.iter().map(|&c| table.source(c)).collect();
            if own {
                exprs.iter_mut().for_each(|expr| rename_in(expr, in_expr));
            }
            index.columns = new.index_columns(&exprs, false)?;
            if own && let Some(filter) = &index.filter {
                let mut expr = filter.expr.clone();
                rename_in(&mut expr, in_expr);
                index.filter = Index::filter(&new, Some(&expr))?;
            }
            catalog::save_index(txn, &new, &index)?;
            new.indexes.push(Arc::new(index));
        }
        for trigger in &table.triggers {
            let table = Ident::new(&new.name);
            let trigger = CreateTrigger { table, ..(**trigger).clone() };
            catalog::save_trigger(txn, &trigger)?;
            new.triggers.push(Arc::new(trigger));
        }
        catalog.tables.insert(new.name.clone(), Arc::new(new));
    }
    still_working(catalog, &working)
}

fn try_view(catalog: &Catalog, view: &View) -> Result<()> {
    Binder::new(catalog, &[]).query(&view.query).map(drop)
}

/// The names of all views and triggers that can be used.
fn working(catalog: &Catalog) -> Vec<(ObjectKind, String)> {
    let views = catalog.views.values().filter(|v| try_view(catalog, v).is_ok());
    let views = views.map(|view| (ObjectKind::View, view.name.clone()));
    let triggers = catalog.tables.values().flat_map(|table| &table.triggers);
    let triggers = triggers.filter(|trigger| trigger.check(catalog).is_ok());
    views.chain(triggers.map(|t| (ObjectKind::Trigger, t.name.name.clone()))).collect()
}

/// Refuses a change that breaks a view or a trigger.
fn still_working(catalog: &Catalog, working: &[(ObjectKind, String)]) -> Result<()> {
    for (kind, name) in working {
        let result = match catalog.trigger(name) {
            Some(trigger) => trigger.check(catalog),
            None => try_view(catalog, &catalog.views[name]),
        };
        if let Err(error) = result {
            let kind = kind.name();
            return Err(err!(Name, "{kind} {name} would stop working: {}", error.message())
                .hint(format!("drop {kind} {name} first, and create it again after")));
        }
    }
    Ok(())
}
