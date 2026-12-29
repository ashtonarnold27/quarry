//! Changing rows, and keeping every promise that the tables make.
//!
//! Constraints hold at the end of each statement, not after each row, so
//! `UPDATE t SET id = id + 1` works although ids clash on the way. Old index
//! entries therefore all go before new ones come, and foreign keys are checked
//! last.

use std::sync::Arc;

use crate::catalog::{COMPUTED, Catalog, ForeignKey, Index, Table};
use crate::codec::{key_rowid, rowid_key};
use crate::error::{Result, err, fail};
use crate::exec::eval::{Env, NoEnv};
use crate::plan::Scalar;
use crate::plan::bind::{Binder, Goal};
use crate::sql::ast::{CreateTrigger, OnDelete};
use crate::storage::txn::Txn;
use crate::trigger::Change;
use crate::util::{FastMap, FastSet};
use crate::value::{Row, Value};

/// A `CHECK` with its text, for the error.
type Check = (Scalar, String);

pub struct Changes<'a> {
    pub txn: &'a mut Txn,
    catalog: Arc<Catalog>,
    env: &'a dyn Env,
    checks: FastMap<String, Arc<Vec<Check>>>,
    next_rowid: FastMap<String, i64>,
    /// Foreign keys that must find a parent: child table, which key, values.
    wanted: FastSet<(String, usize, Vec<Value>)>,
    /// Rows that are gone or have another key now, which others may refer to.
    /// The flag says that the row was deleted.
    gone: Vec<(Arc<Table>, Row, bool)>,
    /// What triggers want to know about.
    pub changes: Vec<Change>,
}

pub struct Updated {
    pub rowid: i64,
    pub old: Row,
    pub new: Row,
}

fn index_key(table: &Table, index: &Index, row: &[Value], rowid: i64) -> Result<Vec<u8>> {
    let mut key = Vec::new();
    for (place, &column) in index.columns.iter().enumerate() {
        index.encode(&mut key, place, &*table.value(row, column)?);
    }
    key.extend_from_slice(&rowid_key(rowid));
    Ok(key)
}

impl<'a> Changes<'a> {
    pub fn new(txn: &'a mut Txn, catalog: Arc<Catalog>, env: &'a dyn Env) -> Self {
        Self {
            txn,
            catalog,
            env,
            checks: FastMap::default(),
            next_rowid: FastMap::default(),
            wanted: FastSet::default(),
            gone: Vec::new(),
            changes: Vec::new(),
        }
    }

    /// Adds a row. Gives its row id.
    pub fn insert(&mut self, table: &Arc<Table>, row: &mut Row) -> Result<i64> {
        let rowid = match table.rowid_column.map(|column| &row[column]) {
            Some(Value::Integer(id)) => *id,
            _ => self.new_rowid(table)?,
        };
        if let Some(column) = table.rowid_column {
            row[column] = Value::Integer(rowid);
        }
        let highest = self.next_rowid.get_mut(&table.name);
        if let Some(next) = highest {
            *next = (*next).max(rowid);
        }
        table.fill(row)?;
        self.check_row(table, row)?;
        self.put(table, rowid, row, None)?;
        self.note(table, None, Some(row), &[]);
        Ok(rowid)
    }

    /// Keeps a change if a trigger is for it.
    fn note(&mut self, table: &Arc<Table>, old: Option<&Row>, new: Option<&Row>, set: &[usize]) {
        let is_for = |t: &Arc<CreateTrigger>| t.is_for(table, old.is_some(), new.is_some(), set);
        if table.triggers.iter().any(is_for) {
            let (old, new) = (old.cloned(), new.cloned());
            self.changes.push(Change { table: table.clone(), old, new, set: set.to_vec() });
        }
    }

    /// One more than the highest row id so far.
    fn new_rowid(&mut self, table: &Arc<Table>) -> Result<i64> {
        let highest = match self.next_rowid.get(&table.name) {
            Some(id) => *id,
            None => {
                let mut cursor = table.tree().cursor();
                cursor.last(self.txn)?;
                cursor.entry().map_or(Ok(0), |entry| key_rowid(entry.key))?
            }
        };
        let id = highest.max(0).checked_add(1);
        let id = id.ok_or_else(|| err!(Runtime, "table {} has no row ids left", table.name))?;
        self.next_rowid.insert(table.name.clone(), id);
        Ok(id)
    }

    /// Changes rows together, so that values can move from one to another.
    /// `set` are the columns that were asked to change.
    pub fn update(
        &mut self,
        table: &Arc<Table>,
        rows: &mut [Updated],
        set: &[usize],
    ) -> Result<()> {
        for change in rows.iter_mut() {
            if let Some(column) = table.rowid_column
                && change.new[column].is_null()
            {
                fail!(Constraint, "{}.{} cannot be NULL", table.name, table.columns[column].name);
            }
            table.fill(&mut change.new)?;
            self.check_row(table, &change.new)?;
            for index in &table.indexes {
                let same = self.new_id(table, change) == change.rowid
                    && table.same_values(index, &change.old, &change.new)?;
                if index.holds(&change.old)? && !(same && index.holds(&change.new)?) {
                    let key = index_key(table, index, &change.old, change.rowid)?;
                    index.tree().delete(self.txn, &key)?;
                }
            }
            if self.new_id(table, change) != change.rowid {
                table.tree().delete(self.txn, &rowid_key(change.rowid))?;
            }
        }
        let is_parent = self.is_parent(table);
        for change in rows.iter_mut() {
            let rowid = self.new_id(table, change);
            let moved = rowid != change.rowid;
            self.put(table, rowid, &change.new, (!moved).then_some(&change.old))?;
            if is_parent {
                self.gone.push((table.clone(), change.old.clone(), false));
            }
            self.note(table, Some(&change.old), Some(&change.new), set);
            change.rowid = rowid;
        }
        // The highest id may have moved.
        self.next_rowid.remove(&table.name);
        Ok(())
    }

    fn new_id(&self, table: &Table, change: &Updated) -> i64 {
        match table.rowid_column.map(|column| &change.new[column]) {
            Some(Value::Integer(id)) => *id,
            _ => change.rowid,
        }
    }

    pub fn delete(&mut self, table: &Arc<Table>, rowid: i64, row: Row) -> Result<()> {
        table.tree().delete(self.txn, &rowid_key(rowid))?;
        for index in &table.indexes {
            if index.holds(&row)? {
                index.tree().delete(self.txn, &index_key(table, index, &row, rowid)?)?;
            }
        }
        self.note(table, Some(&row), None, &[]);
        if self.is_parent(table) {
            self.gone.push((table.clone(), row, true));
        }
        Ok(())
    }

    fn is_parent(&self, table: &Table) -> bool {
        self.catalog.tables.values().any(|t| t.foreign_keys.iter().any(|k| k.parent == table.name))
    }

    /// Writes a row and its index entries. `old` is the row that it replaces
    /// under the same row id.
    fn put(&mut self, table: &Arc<Table>, rowid: i64, row: &Row, old: Option<&Row>) -> Result<()> {
        let (key, record) = (rowid_key(rowid), table.encode_row(row));
        let is_new = old.is_none();
        if table.tree().insert_near(self.txn, &key, &record, !is_new)? && is_new {
            let column = table.rowid_column.map_or("rowid", |c| &table.columns[c].name);
            fail!(Constraint, "{}.{column} must be unique, and {rowid} exists", table.name);
        }
        for index in &table.indexes {
            if !index.holds(row)? {
                continue;
            }
            if let Some(old) = old
                && table.same_values(index, old, row)?
                && index.holds(old)?
            {
                continue;
            }
            if index.unique && self.find_unique(table, index, row)?.is_some() {
                let shown = |&column: &usize| Ok(table.value(row, column)?.to_sql());
                let values: Vec<_> = index.columns.iter().map(shown).collect::<Result<_>>()?;
                let columns = table.column_names(&index.columns);
                let verb = if values.len() == 1 { "exists" } else { "exist" };
                fail!(
                    Constraint,
                    "{}.{columns} must be unique, and {} {verb}",
                    table.name,
                    values.join(", ")
                );
            }
            index.tree().insert(self.txn, &index_key(table, index, row, rowid)?, &[])?;
        }
        self.want_parents(table, row, old);
        Ok(())
    }

    /// Notes which other rows must exist for this one.
    fn want_parents(&mut self, table: &Table, row: &Row, old: Option<&Row>) {
        for (i, foreign) in table.foreign_keys.iter().enumerate() {
            if old.is_some_and(|old| foreign.columns.iter().all(|&c| old[c] == row[c])) {
                continue;
            }
            let values: Vec<_> = foreign.columns.iter().map(|&c| row[c].clone()).collect();
            if !values.iter().any(Value::is_null) {
                self.wanted.insert((table.name.clone(), i, values));
            }
        }
    }

    /// The row that has the same values in a unique index. `NULL` is never the
    /// same as anything.
    fn find_unique(&self, table: &Table, index: &Index, row: &[Value]) -> Result<Option<i64>> {
        let mut prefix = Vec::new();
        for (place, &column) in index.columns.iter().enumerate() {
            let value = table.value(row, column)?;
            if value.is_null() {
                return Ok(None);
            }
            index.encode(&mut prefix, place, &value);
        }
        let mut cursor = index.tree().cursor();
        cursor.seek(self.txn, &prefix)?;
        let found = cursor.entry().filter(|entry| entry.key.starts_with(&prefix));
        found.map(|entry| key_rowid(&entry.key[prefix.len()..])).transpose()
    }

    /// The row that keeps a new one out, if there is one. `columns` limits the
    /// search to one key.
    pub fn find_clash(
        &self,
        table: &Table,
        row: &[Value],
        columns: Option<&[usize]>,
    ) -> Result<Option<(i64, Row)>> {
        let same = |key: &[usize]| {
            columns.is_none_or(|c| c.len() == key.len() && c.iter().all(|c| key.contains(c)))
        };
        let mut found = None;
        if let Some(column) = table.rowid_column.filter(|c| same(&[*c]))
            && let Value::Integer(id) = row[column]
            && table.tree().get(self.txn, &rowid_key(id))?.is_some()
        {
            found = Some(id);
        }
        for index in table.indexes.iter().filter(|i| i.unique && same(&i.columns)) {
            // Part of a table can clash, but is no key that one could name.
            if columns.is_some() && !index.is_key() {
                continue;
            }
            if found.is_none() && index.holds(row)? {
                found = self.find_unique(table, index, row)?;
            }
        }
        let Some(id) = found else { return Ok(None) };
        let record = table.tree().get(self.txn, &rowid_key(id))?;
        let record = record.ok_or_else(|| err!(Corrupt, "an index points at a missing row"))?;
        Ok(Some((id, table.decode_row(id, &record)?)))
    }

    fn check_row(&mut self, table: &Arc<Table>, row: &[Value]) -> Result<()> {
        for (column, value) in table.columns.iter().zip(row) {
            if column.not_null && value.is_null() {
                fail!(Constraint, "{}.{} cannot be NULL", table.name, column.name);
            }
        }
        if table.checks.is_empty() {
            return Ok(());
        }
        let checks = match self.checks.get(&table.name) {
            Some(checks) => checks.clone(),
            None => {
                let checks = Arc::new(bind_checks(&self.catalog, table)?);
                self.checks.insert(table.name.clone(), checks.clone());
                checks
            }
        };
        for (check, text) in checks.iter() {
            // Unknown passes, as the SQL standard says.
            if check.eval(row, self.env)? == Value::Boolean(false) {
                fail!(Constraint, "a row of {} does not satisfy CHECK ({text})", table.name);
            }
        }
        Ok(())
    }

    /// Checks all rows of a table that has got new rules.
    pub fn recheck(&mut self, table: &Arc<Table>) -> Result<()> {
        let mut cursor = table.tree().cursor();
        cursor.first(self.txn)?;
        while let Some(entry) = cursor.entry() {
            let row = table.decode_row(key_rowid(entry.key)?, &entry.value(self.txn)?)?;
            self.check_row(table, &row)?;
            self.want_parents(table, &row, None);
            cursor.next(self.txn)?;
        }
        self.finish()
    }

    /// Checks foreign keys and follows `ON DELETE`. Call it once per statement.
    pub fn finish(&mut self) -> Result<()> {
        while let Some((parent, row, deleted)) = self.gone.pop() {
            for (child, key) in self.catalog.clone().children(&parent.name) {
                self.follow(&parent, &row, deleted, &child, &key)?;
            }
        }
        for (table, i, values) in std::mem::take(&mut self.wanted) {
            let child = self.catalog.tables[&table].clone();
            let key = &child.foreign_keys[i];
            let parent = self.parent(key)?;
            let columns = parent_columns(&parent, key)?;
            // The child itself may be gone again by now.
            if self.find_rows(&parent, &columns, &values)?.is_empty()
                && !self.find_rows(&child, &key.columns, &values)?.is_empty()
            {
                let shown: Vec<_> = values.iter().map(Value::to_sql).collect();
                fail!(
                    Constraint,
                    "{}.{} refers to {}, which is not in {}.{}",
                    child.name,
                    child.column_names(&key.columns),
                    shown.join(", "),
                    parent.name,
                    parent.column_names(&columns)
                );
            }
        }
        Ok(())
    }

    fn parent(&self, key: &ForeignKey) -> Result<Arc<Table>> {
        let parent = self.catalog.tables.get(&key.parent);
        parent.cloned().ok_or_else(|| err!(Corrupt, "the parent table {} is missing", key.parent))
    }

    fn follow(
        &mut self,
        parent: &Arc<Table>,
        row: &Row,
        deleted: bool,
        child: &Arc<Table>,
        key: &ForeignKey,
    ) -> Result<()> {
        let columns = parent_columns(parent, key)?;
        let values: Vec<_> = columns.iter().map(|&c| row[c].clone()).collect();
        if values.iter().any(Value::is_null)
            || !self.find_rows(parent, &columns, &values)?.is_empty()
        {
            return Ok(());
        }
        let orphans = self.find_rows(child, &key.columns, &values)?;
        if orphans.is_empty() {
            return Ok(());
        }
        match key.on_delete {
            OnDelete::Cascade if deleted => {
                for (rowid, row) in orphans {
                    self.delete(child, rowid, row)?;
                }
                Ok(())
            }
            OnDelete::SetNull if deleted => {
                let mut rows: Vec<_> = orphans
                    .into_iter()
                    .map(|(rowid, old)| {
                        let mut new = old.clone();
                        key.columns.iter().for_each(|&c| new[c] = Value::Null);
                        Updated { rowid, old, new }
                    })
                    .collect();
                self.update(child, &mut rows, &key.columns)
            }
            _ => {
                let count = orphans.len();
                let s = if count == 1 { " still refers" } else { "s still refer" };
                let shown: Vec<_> = values.iter().map(Value::to_sql).collect();
                fail!(
                    Constraint,
                    "{count} row{s} to {} in {} through {}.{}",
                    shown.join(", "),
                    parent.name,
                    child.name,
                    child.column_names(&key.columns)
                )
            }
        }
    }

    /// The rows with these values, by an index if there is one.
    fn find_rows(
        &self,
        table: &Table,
        columns: &[usize],
        values: &[Value],
    ) -> Result<Vec<(i64, Row)>> {
        let fetch = |id: i64| -> Result<Option<(i64, Row)>> {
            match table.tree().get(self.txn, &rowid_key(id))? {
                Some(record) => Ok(Some((id, table.decode_row(id, &record)?))),
                None => Ok(None),
            }
        };
        if let ([column], [Value::Integer(id)]) = (columns, values)
            && table.rowid_column == Some(*column)
        {
            return Ok(fetch(*id)?.into_iter().collect());
        }
        let value_of =
            |column: &usize| columns.iter().position(|c| c == column).map(|i| &values[i]);
        let index = table.indexes.iter().find(|index| {
            index.filter.is_none()
                && index.columns.len() >= columns.len()
                && index.columns[..columns.len()].iter().all(|c| columns.contains(c))
        });
        let mut found = Vec::new();
        if let Some(index) = index {
            let mut prefix = Vec::new();
            for (place, column) in index.columns[..columns.len()].iter().enumerate() {
                let value = value_of(column).expect("the index was chosen for it");
                index.encode(&mut prefix, place, value);
            }
            let mut cursor = index.tree().cursor();
            cursor.seek(self.txn, &prefix)?;
            while let Some(entry) = cursor.entry().filter(|e| e.key.starts_with(&prefix)) {
                found.extend(fetch(key_rowid(&entry.key[entry.key.len() - 8..])?)?);
                cursor.next(self.txn)?;
            }
            return Ok(found);
        }
        let mut cursor = table.tree().cursor();
        cursor.first(self.txn)?;
        while let Some(entry) = cursor.entry() {
            let rowid = key_rowid(entry.key)?;
            let row = table.decode_row(rowid, &entry.value(self.txn)?)?;
            if columns.iter().zip(values).all(|(&c, value)| row[c] == *value) {
                found.push((rowid, row));
            }
            cursor.next(self.txn)?;
        }
        Ok(found)
    }
}

pub fn bind_checks(catalog: &Catalog, table: &Arc<Table>) -> Result<Vec<Check>> {
    let exprs: Vec<_> = table.checks.iter().map(|e| (e, Goal::Condition)).collect();
    let bound = Binder::new(catalog, &[]).row_exprs(table, None, &exprs, "CHECK")?;
    Ok(bound.into_iter().zip(table.checks.iter().map(|c| c.to_string())).collect())
}

/// The columns that a foreign key points at.
pub fn parent_columns(parent: &Table, key: &ForeignKey) -> Result<Vec<usize>> {
    if key.parent_columns.is_empty() {
        return Ok(parent.primary_key.clone());
    }
    let place = |name: &String| parent.columns.iter().position(|c| *c.name == *name);
    let found: Option<Vec<_>> = key.parent_columns.iter().map(place).collect();
    found.ok_or_else(|| err!(Name, "table {} lacks a column of the foreign key", parent.name))
}

/// Lists the places in a row that some expressions use, in rising order, and
/// changes the expressions so that they fit a row of only those.
pub fn compact<'a>(exprs: impl Iterator<Item = &'a mut Scalar>) -> Vec<usize> {
    let mut exprs: Vec<_> = exprs.collect();
    let mut wanted = Vec::new();
    let mut each_slot = |f: &mut dyn FnMut(&mut usize)| {
        for expr in &mut exprs {
            expr.visit_mut(&mut |part| {
                if let Scalar::Slot(slot) = part {
                    f(slot);
                }
            });
        }
    };
    each_slot(&mut |slot| wanted.push(*slot));
    wanted.sort_unstable();
    wanted.dedup();
    each_slot(&mut |slot| *slot = wanted.partition_point(|w| w < slot));
    wanted
}

/// Fills a new index from the rows of its table. Sorting first writes each page
/// once, and full.
pub fn build_index(txn: &mut Txn, table: &Table, index: &Index) -> Result<()> {
    // Only the columns that matter are read, so all places move.
    let mut parts = index.filter.as_ref().map_or_else(Vec::new, |f| f.parts.clone());
    let mut values: Vec<Scalar> = Vec::new();
    for &column in &index.columns {
        values.push(match column.checked_sub(COMPUTED) {
            Some(i) => table.computed[i].expr.clone(),
            None => Scalar::Slot(column),
        });
    }
    let wanted = compact(parts.iter_mut().chain(&mut values));
    let mut keys = Vec::new();
    let mut row = Vec::new();
    let mut cursor = table.tree().cursor();
    cursor.first(txn)?;
    while let Some(entry) = cursor.entry() {
        let rowid = key_rowid(entry.key)?;
        row.clear();
        table.decode_some(rowid, &entry.value(txn)?, &wanted, &mut row)?;
        let mut holds = true;
        for part in &parts {
            holds = holds && part.is_true(&row, &NoEnv)?;
        }
        if !holds {
            cursor.next(txn)?;
            continue;
        }
        let mut key = Vec::with_capacity(9 * values.len() + 8);
        for (place, value) in values.iter().enumerate() {
            match value {
                Scalar::Slot(slot) => index.encode(&mut key, place, &row[*slot]),
                other => index.encode(&mut key, place, &other.eval(&row, &NoEnv)?),
            }
        }
        key.extend_from_slice(&rowid_key(rowid));
        keys.push(key);
        cursor.next(txn)?;
    }
    keys.sort_unstable();
    let twins = |pair: &&[Vec<u8>]| {
        let values = |key: &Vec<u8>| key.len() - 8;
        pair[0][..values(&pair[0])] == pair[1][..values(&pair[1])]
    };
    if index.unique {
        for pair in keys.windows(2).filter(twins) {
            // NULL is never the same as anything.
            let (mut at, mut open) = (0, false);
            for place in 0..index.columns.len() {
                open |= index.decode(table, &pair[0], &mut at, place)?.is_null();
            }
            if !open {
                fail!(
                    Constraint,
                    "{}.{} has a value more than once, so it cannot be unique",
                    table.name,
                    table.column_names(&index.columns)
                );
            }
        }
    }
    index.tree().fill(txn, &keys)
}

/// Checks that every index has exactly the entries that its table asks for.
pub fn check_table(txn: &Txn, table: &Table) -> Result<u64> {
    let rows = table.tree().check(txn)?;
    let mut wanted = vec![0; table.indexes.len()];
    let mut cursor = table.tree().cursor();
    cursor.first(txn)?;
    while let Some(entry) = cursor.entry() {
        let rowid = key_rowid(entry.key)?;
        let row = table.decode_row(rowid, &entry.value(txn)?)?;
        for (index, wanted) in table.indexes.iter().zip(&mut wanted) {
            if index.holds(&row)? {
                *wanted += 1;
                if index.tree().get(txn, &index_key(table, index, &row, rowid)?)?.is_none() {
                    fail!(Corrupt, "index {} lacks row {rowid}", index.name);
                }
            }
        }
        cursor.next(txn)?;
    }
    for (index, wanted) in table.indexes.iter().zip(wanted) {
        let entries = index.tree().check(txn)?;
        if entries != wanted {
            fail!(Corrupt, "index {} has {entries} entries for {wanted} rows", index.name);
        }
    }
    Ok(rows)
}
