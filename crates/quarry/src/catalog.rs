//! What the database contains: tables, indexes, views and statistics.
//!
//! The catalog is a B+tree like any other. Each entry holds the SQL that
//! created the object, so there is no second format to keep up to date: opening
//! a database parses its own definitions.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::codec::{
    decode_columns, decode_key, decode_part, decode_record, encode_key, encode_part, encode_record,
    skip_part,
};
use crate::error::{Error, Result, err, fail};
use crate::exec::eval::NoEnv;
use crate::plan::Scalar;
use crate::plan::bind::{bind_default, bind_generated};
use crate::plan::stats::TableStats;
use crate::sql::ast::*;
use crate::sql::parser::{nearest, parse_one};
use crate::storage::btree::{BTree, Shape};
use crate::storage::page::PageId;
use crate::storage::txn::Txn;
use crate::value::{Type, Value};

#[derive(Clone, Debug)]
pub struct Column {
    pub name: Arc<str>,
    pub ty: Type,
    /// The digits and decimal places of a `NUMERIC(10, 2)`.
    pub size: Option<(i64, i64)>,
    pub not_null: bool,
    pub default: Value,
    /// A default that is another one for each row, such as `now()`.
    pub computed_default: Option<Arc<Scalar>>,
    /// What it is always computed from, over the places of a row.
    pub generated: Option<Arc<Scalar>>,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub name: String,
    pub root: PageId,
    pub columns: Vec<Column>,
    /// The `INTEGER PRIMARY KEY` column, which is the row id by another name.
    pub rowid_column: Option<usize>,
    pub primary_key: Vec<usize>,
    pub checks: Vec<Expr>,
    pub foreign_keys: Vec<ForeignKey>,
    pub indexes: Vec<Arc<Index>>,
    /// What its indexes hold besides columns.
    pub computed: Vec<Computed>,
    /// Sorted by name, which is the order in which they run.
    pub triggers: Vec<Arc<CreateTrigger>>,
    pub stats: Option<Arc<TableStats>>,
    pub definition: CreateTable,
}

#[derive(Clone, Debug)]
pub struct ForeignKey {
    pub columns: Vec<usize>,
    pub parent: String,
    /// Names, or empty for the primary key of the parent.
    pub parent_columns: Vec<String>,
    pub on_delete: OnDelete,
}

/// From this number on, columns are not stored but computed from others, for
/// the sake of an index: `CREATE INDEX … ON people (lower(name))`.
pub const COMPUTED: usize = 1 << 24;

#[derive(Clone, Debug)]
pub struct Computed {
    /// Its name is the expression as text.
    pub column: Column,
    pub source: Expr,
    /// The same over the places of a row.
    pub expr: Scalar,
    /// Whether a row of nothing but `NULL` gives `NULL`, as if it was stored.
    pub is_strict: bool,
}

#[derive(Clone, Debug)]
pub struct Index {
    pub name: String,
    pub table: String,
    pub root: PageId,
    /// Places in the table, or from [`COMPUTED`] on in [`Table::computed`].
    pub columns: Vec<usize>,
    /// Which of the columns are in descending order.
    pub falls: Vec<bool>,
    /// A partial index has only the rows that this is true for.
    pub filter: Option<Arc<IndexFilter>>,
    pub unique: bool,
    /// Made by a constraint of the table, so it cannot be dropped by itself.
    pub automatic: bool,
    /// The index does not exist, but would look like this if it did. The
    /// planner is shown such an index to find out what it would be worth.
    pub imagined: Option<Shape>,
}

#[derive(Clone, Debug)]
pub struct IndexFilter {
    pub expr: Expr,
    /// The same, resolved to places in a row. All parts must be true.
    pub parts: Vec<Scalar>,
}

#[derive(Clone, Debug)]
pub struct View {
    pub name: String,
    pub columns: Vec<Ident>,
    pub query: Query,
}

impl Table {
    /// The statement that creates it.
    pub fn to_sql(&self) -> String {
        Statement::CreateTable(Box::new(self.definition.clone())).to_string()
    }

    pub fn tree(&self) -> BTree {
        BTree { root: self.root }
    }

    pub fn column(&self, name: &Ident) -> Result<usize> {
        self.columns.iter().position(|c| *c.name == name.name).ok_or_else(|| {
            let names: Vec<_> = self.columns.iter().map(|c| &*c.name).collect();
            let error = err!(Name, "table {} has no column {}", self.name, name.name).at(name.span);
            suggest(error, &name.name, &names)
        })
    }

    /// Computes the columns that are generated from others.
    pub fn fill(&self, row: &mut [Value]) -> Result<()> {
        for (i, column) in self.columns.iter().enumerate() {
            if let Some(expr) = &column.generated {
                row[i] = expr.eval(row, &NoEnv)?;
            }
        }
        Ok(())
    }

    pub fn columns(&self, names: &[Ident]) -> Result<Vec<usize>> {
        let mut found = Vec::new();
        for name in names {
            let column = self.column(name)?;
            if found.contains(&column) {
                return Err(err!(Name, "column {name} is named twice").at(name.span));
            }
            found.push(column);
        }
        Ok(found)
    }

    /// Checks a definition and works out what it means.
    pub fn from_definition(definition: &CreateTable, root: PageId) -> Result<Self> {
        let mut table = Self {
            name: definition.name.name.clone(),
            root,
            columns: Vec::new(),
            rowid_column: None,
            primary_key: Vec::new(),
            checks: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            computed: Vec::new(),
            triggers: Vec::new(),
            stats: None,
            definition: definition.clone(),
        };
        if definition.columns.is_empty() {
            return Err(err!(Syntax, "a table needs a column").at(definition.name.span));
        }
        for column in &definition.columns {
            if table.columns.iter().any(|c| *c.name == column.name.name) {
                let name = &column.name;
                return Err(err!(Name, "there are two columns named {name}").at(name.span));
            }
            let mut made = Column {
                name: column.name.name.as_str().into(),
                ty: column.ty,
                size: column.size,
                not_null: column.not_null,
                default: Value::Null,
                computed_default: None,
                generated: None,
            };
            if let Some(expr) = &column.default {
                let scalar = bind_default(expr, &made)?;
                if scalar.is_pure() {
                    made.default = scalar.eval(&[], &NoEnv).map_err(|e| e.at(expr.span))?;
                } else {
                    made.computed_default = Some(Arc::new(scalar));
                }
            }
            table.columns.push(made);
            table.checks.extend(column.check.clone());
        }
        let generated = definition.columns.iter().enumerate();
        for (i, expr) in generated.filter_map(|(i, c)| Some((i, c.generated.as_ref()?))) {
            let scalar = Arc::new(bind_generated(&table, i, expr)?);
            table.columns[i].generated = Some(scalar);
        }
        let mut keys = Vec::new();
        for (i, column) in definition.columns.iter().enumerate() {
            if column.primary_key {
                keys.push(vec![i]);
            }
            if let Some(references) = &column.references {
                table.add_foreign_key(vec![i], references)?;
            }
        }
        for constraint in &definition.constraints {
            match constraint {
                TableConstraint::PrimaryKey(names) => keys.push(table.columns(names)?),
                TableConstraint::Unique(names) => drop(table.columns(names)?),
                TableConstraint::Check(expr) => table.checks.push(expr.clone()),
                TableConstraint::ForeignKey { columns, references } => {
                    let columns = table.columns(columns)?;
                    table.add_foreign_key(columns, references)?;
                }
            }
        }
        if keys.len() > 1 {
            let name = &definition.name;
            return Err(err!(Syntax, "table {name} has more than one primary key").at(name.span));
        }
        table.primary_key = keys.pop().unwrap_or_default();
        for &i in &table.primary_key {
            table.columns[i].not_null = true;
        }
        if let [only] = table.primary_key[..]
            && table.columns[only].ty == Type::Integer
        {
            table.rowid_column = Some(only);
        }
        Ok(table)
    }

    fn add_foreign_key(&mut self, columns: Vec<usize>, references: &References) -> Result<()> {
        if !references.columns.is_empty() && references.columns.len() != columns.len() {
            let span = references.table.span;
            return Err(err!(Syntax, "a foreign key needs as many columns on both sides").at(span));
        }
        self.foreign_keys.push(ForeignKey {
            columns,
            parent: references.table.name.clone(),
            parent_columns: references.columns.iter().map(|c| c.name.clone()).collect(),
            on_delete: references.on_delete,
        });
        Ok(())
    }

    /// The columns that must be unique and so need an index, except a primary
    /// key that is the row id.
    pub fn unique_keys(&self) -> Result<Vec<Vec<usize>>> {
        let mut keys = Vec::new();
        if self.rowid_column.is_none() && !self.primary_key.is_empty() {
            keys.push(self.primary_key.clone());
        }
        for (i, column) in self.definition.columns.iter().enumerate() {
            if column.unique {
                keys.push(vec![i]);
            }
        }
        for constraint in &self.definition.constraints {
            if let TableConstraint::Unique(names) = constraint {
                keys.push(self.columns(names)?);
            }
        }
        let mut distinct: Vec<Vec<usize>> = Vec::new();
        for key in keys {
            if !distinct.contains(&key) && self.rowid_column.is_none_or(|r| key != [r]) {
                distinct.push(key);
            }
        }
        Ok(distinct)
    }

    /// A row as it is stored. The row id is the key, so a column that shares
    /// its value is left out.
    pub fn encode_row(&self, row: &[Value]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(64);
        match self.rowid_column {
            Some(column) => {
                let mut stored = row.to_vec();
                stored[column] = Value::Null;
                encode_record(&mut bytes, &stored);
            }
            None => encode_record(&mut bytes, row),
        }
        bytes
    }

    pub fn decode_row(&self, rowid: i64, bytes: &[u8]) -> Result<Vec<Value>> {
        let mut row = decode_record(bytes)?;
        // Columns that were added after the row was written.
        row.extend(self.columns.iter().skip(row.len()).map(|c| c.default.clone()));
        if let Some(column) = self.rowid_column {
            row[column] = Value::Integer(rowid);
        }
        Ok(row)
    }

    /// Appends some columns of a row to `out`. They must be in rising order.
    pub fn decode_some(
        &self,
        rowid: i64,
        bytes: &[u8],
        wanted: &[usize],
        out: &mut Vec<Value>,
    ) -> Result<()> {
        decode_columns(bytes, wanted, |slot, value| {
            let ordinal = wanted[slot];
            out.push(if self.rowid_column == Some(ordinal) {
                Value::Integer(rowid)
            } else {
                // A column added after the row was written has its default.
                value.unwrap_or_else(|| self.columns[ordinal].default.clone())
            });
        })
    }

    pub fn column_names(&self, columns: &[usize]) -> String {
        let names: Vec<_> = columns.iter().map(|&i| &*self.at(i).name).collect();
        names.join(", ")
    }

    /// A column that is stored or computed.
    pub fn at(&self, ordinal: usize) -> &Column {
        match ordinal.checked_sub(COMPUTED) {
            Some(i) => &self.computed[i].column,
            None => &self.columns[ordinal],
        }
    }

    /// What to write in `CREATE INDEX` for a column.
    pub fn source(&self, ordinal: usize) -> Expr {
        match ordinal.checked_sub(COMPUTED) {
            Some(i) => self.computed[i].source.clone(),
            None => {
                let name = Ident::new(&*self.columns[ordinal].name);
                let span = name.span;
                Expr { kind: ExprKind::Column { table: None, name }, span }
            }
        }
    }

    /// The value of a column that is stored or computed.
    pub fn value<'a>(&self, row: &'a [Value], ordinal: usize) -> Result<Cow<'a, Value>> {
        Ok(match ordinal.checked_sub(COMPUTED) {
            Some(i) => Cow::Owned(self.computed[i].expr.eval(row, &NoEnv)?),
            None => Cow::Borrowed(&row[ordinal]),
        })
    }

    /// Whether two rows have the same values in an index.
    pub fn same_values(&self, index: &Index, a: &[Value], b: &[Value]) -> Result<bool> {
        for &column in &index.columns {
            if self.value(a, column)? != self.value(b, column)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The computed columns that an index has. Others were left by an index
    /// that is gone, and may fail now.
    pub fn computed_in_use(&self) -> Vec<usize> {
        let mut used: Vec<_> =
            self.indexes.iter().flat_map(|i| i.columns.iter().copied()).collect();
        used.retain(|ordinal| *ordinal >= COMPUTED);
        used.sort_unstable();
        used.dedup();
        used
    }

    /// The columns of a new index. Expressions become computed columns.
    pub fn index_columns(&mut self, exprs: &[Expr], partial: bool) -> Result<Vec<usize>> {
        let mut columns = Vec::new();
        for expr in exprs {
            let ordinal = match &expr.kind {
                ExprKind::Column { table: None, name } => self.column(name)?,
                _ => self.computed_column(expr, partial)?,
            };
            if columns.contains(&ordinal) {
                let name = &self.at(ordinal).name;
                return Err(err!(Name, "column {name} is named twice").at(expr.span));
            }
            columns.push(ordinal);
        }
        Ok(columns)
    }

    fn computed_column(&mut self, source: &Expr, partial: bool) -> Result<usize> {
        let (expr, ty) = crate::plan::bind::index_expr(self, source)?;
        if let Scalar::Slot(slot) = expr {
            return Ok(slot);
        }
        if partial && expr.can_fail() {
            let error = err!(Unsupported, "{source} can fail for a row that is not in the index");
            return Err(error.at(source.span).hint("leave out the WHERE, or index a column"));
        }
        let name = source.to_string();
        if let Some(i) = self.computed.iter().position(|c| c.expr == expr) {
            return Ok(COMPUTED + i);
        }
        let nothing = vec![Value::Null; self.columns.len()];
        let is_strict = expr.eval(&nothing, &NoEnv).is_ok_and(|value| value.is_null());
        let column = Column {
            name: name.into(),
            ty,
            size: None,
            not_null: false,
            default: Value::Null,
            computed_default: None,
            generated: None,
        };
        self.computed.push(Computed { column, source: source.clone(), expr, is_strict });
        Ok(COMPUTED + self.computed.len() - 1)
    }
}

impl Index {
    /// Appends the value of the column at `place` to a key.
    pub fn encode(&self, key: &mut Vec<u8>, place: usize, value: &Value) {
        encode_part(key, value, self.falls[place]);
    }

    /// Takes the value of the column at `place` from a key.
    pub fn decode(&self, table: &Table, key: &[u8], at: &mut usize, place: usize) -> Result<Value> {
        let column = table.at(self.columns[place]);
        let value = decode_part(key, at, column.ty, self.falls[place])?;
        Ok(match (value, column.size) {
            // A key has no zeros at the end.
            (Value::Decimal(number), Some((_, scale))) => {
                Value::Decimal(number.round(scale).unwrap_or(number))
            }
            (value, _) => value,
        })
    }

    /// Passes over that value.
    pub fn skip(&self, table: &Table, key: &[u8], at: &mut usize, place: usize) -> Result<()> {
        skip_part(key, at, table.at(self.columns[place]).ty, self.falls[place])
    }

    /// The columns as they were written, for people.
    pub fn shown_columns(&self, table: &Table) -> String {
        let names = self.columns.iter().zip(&self.falls).map(|(&column, falls)| {
            format!("{}{}", table.at(column).name, if *falls { " DESC" } else { "" })
        });
        names.collect::<Vec<_>>().join(", ")
    }

    /// Reads the `WHERE` of an index.
    pub fn filter(table: &Table, expr: Option<&Expr>) -> Result<Option<Arc<IndexFilter>>> {
        let Some(expr) = expr else { return Ok(None) };
        let parts = crate::plan::bind::index_filter(table, expr)?;
        Ok(Some(Arc::new(IndexFilter { expr: expr.clone(), parts })))
    }

    /// Whether a row belongs in the index.
    pub fn holds(&self, row: &[Value]) -> Result<bool> {
        let Some(filter) = &self.filter else { return Ok(true) };
        for part in &filter.parts {
            if !part.is_true(row, &NoEnv)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether no two rows of the table can have the same values in it.
    pub fn is_key(&self) -> bool {
        self.unique && self.filter.is_none()
    }

    pub fn tree(&self) -> BTree {
        BTree { root: self.root }
    }
}

pub fn suggest(error: Error, name: &str, choices: &[&str]) -> Error {
    match nearest(name, choices) {
        Some(choice) => error.hint(format!("did you mean {choice}?")),
        None => error,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub tables: BTreeMap<String, Arc<Table>>,
    pub views: BTreeMap<String, Arc<View>>,
}

fn entry_key(kind: &str, name: &str) -> Vec<u8> {
    let mut key = Vec::new();
    encode_key(&mut key, &kind.into());
    encode_key(&mut key, &name.into());
    key
}

impl View {
    pub fn from_definition(view: &CreateView) -> Self {
        Self {
            name: view.name.name.clone(),
            columns: view.columns.clone(),
            query: view.query.clone(),
        }
    }

    pub fn definition(&self) -> Statement {
        Statement::CreateView(CreateView {
            name: Ident::new(&self.name),
            columns: self.columns.clone(),
            query: self.query.clone(),
        })
    }
}

impl Catalog {
    pub fn load(txn: &Txn) -> Result<Self> {
        let mut catalog = Self::default();
        if txn.meta.catalog == 0 {
            return Ok(catalog);
        }
        let mut entries = Vec::new();
        let mut cursor = BTree { root: txn.meta.catalog }.cursor();
        cursor.first(txn)?;
        while let Some(entry) = cursor.entry() {
            let mut at = 0;
            let kind = decode_key(entry.key, &mut at, Type::Text)?.to_string();
            let name = decode_key(entry.key, &mut at, Type::Text)?.to_string();
            // Indexes and statistics can only attach to a table that is there.
            let order = usize::from(kind != "table");
            entries.push((order, kind, name, decode_record(&entry.value(txn)?)?));
            cursor.next(txn)?;
        }
        entries.sort_by_key(|(order, ..)| *order);
        for (_, kind, name, row) in entries {
            catalog.add_entry(&kind, &name, &row)?;
        }
        Ok(catalog)
    }

    fn add_entry(&mut self, kind: &str, name: &str, row: &[Value]) -> Result<()> {
        match (kind, row) {
            ("table", [Value::Integer(root), Value::Text(sql)]) => {
                if let Statement::CreateTable(definition) = parse_one(sql)? {
                    let table = Table::from_definition(&definition, *root as PageId)?;
                    self.tables.insert(name.into(), Arc::new(table));
                    return Ok(());
                }
            }
            ("index", [Value::Integer(root), Value::Boolean(automatic), Value::Text(sql)]) => {
                if let Statement::CreateIndex(definition) = parse_one(sql)? {
                    let table = self.table_mut(&definition.table)?;
                    let partial = definition.filter.is_some();
                    let index = Index {
                        name: name.into(),
                        table: table.name.clone(),
                        root: *root as PageId,
                        columns: table.index_columns(&definition.columns, partial)?,
                        falls: definition.falls,
                        filter: Index::filter(table, definition.filter.as_ref())?,
                        unique: definition.unique,
                        automatic: *automatic,
                        imagined: None,
                    };
                    table.indexes.push(Arc::new(index));
                    return Ok(());
                }
            }
            ("trigger", [Value::Text(sql)]) => {
                if let Statement::CreateTrigger(trigger) = parse_one(sql)? {
                    // They come in the order of their names.
                    self.table_mut(&trigger.table)?.triggers.push(Arc::new(trigger));
                    return Ok(());
                }
            }
            ("stats", row) => {
                self.table_mut(&Ident::new(name))?.stats = Some(Arc::new(TableStats::decode(row)?));
                return Ok(());
            }
            ("view", [Value::Text(sql)]) => {
                if let Statement::CreateView(view) = parse_one(sql)? {
                    self.views.insert(name.into(), Arc::new(View::from_definition(&view)));
                    return Ok(());
                }
            }
            _ => {}
        }
        fail!(Corrupt, "the catalog entry for {kind} {name} makes no sense")
    }

    pub fn table(&self, name: &Ident) -> Result<&Arc<Table>> {
        self.tables.get(&name.name).ok_or_else(|| self.no_table(name))
    }

    fn no_table(&self, name: &Ident) -> Error {
        if self.views.contains_key(&name.name) {
            return err!(Name, "{} is a view, not a table", name.name).at(name.span);
        }
        let names: Vec<_> = self.tables.keys().chain(self.views.keys()).map(|n| &**n).collect();
        suggest(err!(Name, "there is no table {}", name.name).at(name.span), &name.name, &names)
    }

    pub fn table_mut(&mut self, name: &Ident) -> Result<&mut Table> {
        if !self.tables.contains_key(&name.name) {
            return Err(self.no_table(name));
        }
        Ok(Arc::make_mut(self.tables.get_mut(&name.name).expect("it was just found")))
    }

    pub fn index(&self, name: &str) -> Option<&Arc<Index>> {
        self.tables.values().flat_map(|t| &t.indexes).find(|i| i.name == name)
    }

    pub fn trigger(&self, name: &str) -> Option<&Arc<CreateTrigger>> {
        self.tables.values().flat_map(|t| &t.triggers).find(|t| t.name.name == name)
    }

    /// Tables, indexes, views and triggers share one set of names.
    pub fn check_free(&self, name: &Ident) -> Result<()> {
        let kind = if self.tables.contains_key(&name.name) {
            "table"
        } else if self.views.contains_key(&name.name) {
            "view"
        } else if self.index(&name.name).is_some() {
            "index"
        } else if self.trigger(&name.name).is_some() {
            "trigger"
        } else {
            return Ok(());
        };
        Err(err!(Name, "there is already a {kind} named {}", name.name).at(name.span))
    }

    /// The tables with a foreign key to this one, and those keys.
    pub fn children(&self, parent: &str) -> Vec<(Arc<Table>, ForeignKey)> {
        let keys = |t: &Arc<Table>| {
            let keys = t.foreign_keys.iter().filter(|k| k.parent == parent);
            keys.map(|k| (t.clone(), k.clone())).collect::<Vec<_>>()
        };
        self.tables.values().flat_map(keys).collect()
    }
}

/// Writes one entry of the catalog tree.
fn put(txn: &mut Txn, kind: &str, name: &str, row: &[Value]) -> Result<()> {
    let mut value = Vec::new();
    encode_record(&mut value, row);
    BTree { root: txn.meta.catalog }.insert(txn, &entry_key(kind, name), &value)?;
    txn.meta.schema_version = txn.meta.schema_version.wrapping_add(1);
    Ok(())
}

pub fn remove(txn: &mut Txn, kind: &str, name: &str) -> Result<()> {
    BTree { root: txn.meta.catalog }.delete(txn, &entry_key(kind, name))?;
    txn.meta.schema_version = txn.meta.schema_version.wrapping_add(1);
    Ok(())
}

pub fn save_table(txn: &mut Txn, table: &Table) -> Result<()> {
    let row = [Value::Integer(table.root.into()), Value::text(table.to_sql())];
    put(txn, "table", &table.name, &row)
}

pub fn save_index(txn: &mut Txn, table: &Table, index: &Index) -> Result<()> {
    let columns = index.columns.iter().map(|&i| table.source(i));
    let sql = Statement::CreateIndex(CreateIndex {
        name: Ident::new(&index.name),
        table: Ident::new(&table.name),
        columns: columns.collect(),
        falls: index.falls.clone(),
        filter: index.filter.as_ref().map(|f| f.expr.clone()),
        unique: index.unique,
        if_not_exists: false,
    });
    let root = Value::Integer(index.root.into());
    let row = [root, Value::Boolean(index.automatic), Value::text(sql.to_string())];
    put(txn, "index", &index.name, &row)
}

pub fn save_trigger(txn: &mut Txn, trigger: &CreateTrigger) -> Result<()> {
    let sql = Statement::CreateTrigger(trigger.clone()).to_string();
    put(txn, "trigger", &trigger.name.name, &[Value::text(sql)])
}

pub fn save_view(txn: &mut Txn, view: &View) -> Result<()> {
    put(txn, "view", &view.name, &[Value::text(view.definition().to_string())])
}

pub fn save_stats(txn: &mut Txn, table: &str, stats: &TableStats) -> Result<()> {
    put(txn, "stats", table, &stats.encode())
}
