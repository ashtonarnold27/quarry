//! Reading tables and indexes.

use std::sync::Arc;

use super::{Ctx, Operator};
use crate::catalog::{Index, Table};
use crate::codec::{decode_columns, decode_key, encode_key, key_rowid, prefix_end, rowid_key};
use crate::error::{Result, err};
use crate::plan::Scalar;
use crate::plan::physical::KeyRange;
use crate::storage::btree::{BTree, Cursor};
use crate::value::{Row, Value};

/// From a key up to but not including another, or to the end.
type Bounds = (Vec<u8>, Option<Vec<u8>>);

/// Reads the rows of a table that lie in some ranges of a tree.
pub struct Reader {
    pub table: Arc<Table>,
    pub index: Option<Arc<Index>>,
    pub ranges: Option<Vec<KeyRange>>,
    pub covering: bool,
    pub reverse: bool,
    /// The columns to read, in the order of the table.
    pub wanted: Vec<usize>,
    pub with_rowid: bool,
    /// Bounds that are still to be read, the next one last.
    open: Vec<Bounds>,
    current: Option<(Cursor, Bounds)>,
}

impl Reader {
    pub fn new(access: &crate::plan::physical::Access, ranges: Option<Vec<KeyRange>>) -> Self {
        Self {
            table: access.table.clone(),
            index: access.index.clone(),
            ranges,
            covering: access.covering,
            reverse: access.reverse,
            wanted: access.columns.iter().map(|(ordinal, _)| *ordinal).collect(),
            with_rowid: access.rowid.is_some(),
            open: Vec::new(),
            current: None,
        }
    }

    fn tree(&self) -> BTree {
        self.index.as_ref().map_or_else(|| self.table.tree(), |index| index.tree())
    }

    /// Works out what to read. `row` supplies values for the limits.
    pub fn start(&mut self, ctx: &Ctx, row: &[Value]) -> Result<()> {
        self.current = None;
        self.open.clear();
        match &self.ranges {
            None => self.open.push((Vec::new(), None)),
            Some(ranges) => {
                for range in ranges {
                    let bounds = match self.index {
                        Some(_) => index_bounds(range, ctx, row)?,
                        None => rowid_bounds(range, ctx, row)?,
                    };
                    self.open.extend(bounds);
                }
            }
        }
        // An IN list may repeat a value, but its rows must come only once.
        self.open.sort_unstable();
        self.open.dedup();
        if !self.reverse {
            self.open.reverse();
        }
        Ok(())
    }

    /// Appends the columns of the next row to `out`.
    pub fn read(&mut self, ctx: &Ctx, out: &mut Row) -> Result<bool> {
        loop {
            let Some((cursor, (start, end))) = &mut self.current else {
                let Some(bounds) = self.open.pop() else { return Ok(false) };
                let mut cursor = self.tree().cursor();
                match (&bounds, self.reverse) {
                    ((start, _), false) => cursor.seek(ctx.txn, start)?,
                    ((_, Some(end)), true) => cursor.seek_before(ctx.txn, end)?,
                    ((_, None), true) => cursor.last(ctx.txn)?,
                }
                self.current = Some((cursor, bounds));
                continue;
            };
            let inside = cursor.entry().is_some_and(|entry| {
                if self.reverse {
                    entry.key >= &start[..]
                } else {
                    end.as_ref().is_none_or(|end| entry.key < &end[..])
                }
            });
            if !inside {
                self.current = None;
                continue;
            }
            ctx.step()?;
            let entry = cursor.entry().expect("just seen");
            let key = entry.key;
            match &self.index {
                None => {
                    let rowid = key_rowid(key)?;
                    decode(&self.table, &self.wanted, rowid, &entry.value(ctx.txn)?, out)?;
                    out.extend(self.with_rowid.then_some(Value::Integer(rowid)));
                }
                Some(index) => {
                    let split = key.len().checked_sub(8);
                    let split = split.ok_or_else(|| err!(Corrupt, "an index key is too short"))?;
                    let rowid = key_rowid(&key[split..])?;
                    if self.covering {
                        from_key(&self.table, index, &self.wanted, key, rowid, out)?;
                    } else {
                        let record = self.table.tree().get(ctx.txn, &key[split..])?;
                        let record = record.ok_or_else(|| {
                            err!(Corrupt, "index {} points at a missing row", index.name)
                        })?;
                        decode(&self.table, &self.wanted, rowid, &record, out)?;
                    }
                    out.extend(self.with_rowid.then_some(Value::Integer(rowid)));
                }
            }
            if self.reverse {
                cursor.prev(ctx.txn)?
            } else {
                cursor.next(ctx.txn)?
            }
            return Ok(true);
        }
    }

    pub fn stop(&mut self) {
        self.open.clear();
        self.current = None;
    }
}

fn decode(table: &Table, wanted: &[usize], rowid: i64, record: &[u8], out: &mut Row) -> Result<()> {
    decode_columns(record, wanted, |slot, value| {
        let ordinal = wanted[slot];
        out.push(if table.rowid_column == Some(ordinal) {
            Value::Integer(rowid)
        } else {
            // A column added after the row was written has its default.
            value.unwrap_or_else(|| table.columns[ordinal].default.clone())
        });
    })
}

/// Reads columns out of the key of an index.
fn from_key(
    table: &Table,
    index: &Index,
    wanted: &[usize],
    key: &[u8],
    rowid: i64,
    out: &mut Row,
) -> Result<()> {
    let base = out.len();
    out.resize(base + wanted.len(), Value::Null);
    let mut at = 0;
    for &ordinal in &index.columns {
        let value = decode_key(key, &mut at, table.columns[ordinal].ty)?;
        if let Some(slot) = wanted.iter().position(|w| *w == ordinal) {
            out[base + slot] = value;
        }
    }
    if let Some(slot) = table.rowid_column.and_then(|r| wanted.iter().position(|w| *w == r)) {
        out[base + slot] = Value::Integer(rowid);
    }
    Ok(())
}

/// A comparison with `NULL` is never true, so such a range is empty.
fn index_bounds(range: &KeyRange, ctx: &Ctx, row: &[Value]) -> Result<Option<Bounds>> {
    let mut prefix = Vec::new();
    for expr in &range.equal {
        let value = expr.eval(row, ctx)?;
        if value.is_null() {
            return Ok(None);
        }
        encode_key(&mut prefix, &value);
    }
    let with = |expr: &Scalar| -> Result<Option<Vec<u8>>> {
        let value = expr.eval(row, ctx)?;
        let mut key = prefix.clone();
        encode_key(&mut key, &value);
        Ok((!value.is_null()).then_some(key))
    };
    let start = match &range.low {
        Some((expr, inclusive)) => match with(expr)? {
            Some(key) if *inclusive => key,
            Some(key) => match prefix_end(&key) {
                Some(after) => after,
                None => return Ok(None),
            },
            None => return Ok(None),
        },
        // Leave out the rows with NULL, which sort first.
        None if range.high.is_some() => [&prefix[..], &[1]].concat(),
        None => prefix.clone(),
    };
    let end = match &range.high {
        Some((expr, inclusive)) => match with(expr)? {
            Some(key) if *inclusive => prefix_end(&key),
            Some(key) => Some(key),
            None => return Ok(None),
        },
        None => prefix_end(&prefix),
    };
    Ok(Some((start, end)))
}

fn rowid_bounds(range: &KeyRange, ctx: &Ctx, row: &[Value]) -> Result<Option<Bounds>> {
    let number = |expr: &Scalar| -> Result<Option<i64>> {
        Ok(match expr.eval(row, ctx)? {
            Value::Integer(i) => Some(i),
            _ => None,
        })
    };
    let (mut low, mut high) = (i64::MIN, i64::MAX);
    if let Some(expr) = range.equal.first() {
        let Some(id) = number(expr)? else { return Ok(None) };
        (low, high) = (id, id);
    }
    if let Some((expr, inclusive)) = &range.low {
        let Some(id) = number(expr)? else { return Ok(None) };
        let Some(first) = id.checked_add(i64::from(!inclusive)) else { return Ok(None) };
        low = first;
    }
    if let Some((expr, inclusive)) = &range.high {
        let Some(id) = number(expr)? else { return Ok(None) };
        let Some(last) = id.checked_sub(i64::from(!inclusive)) else { return Ok(None) };
        high = last;
    }
    if low > high {
        return Ok(None);
    }
    Ok(Some((rowid_key(low).to_vec(), high.checked_add(1).map(|end| rowid_key(end).to_vec()))))
}

pub struct Scan {
    pub reader: Reader,
    pub filter: Vec<Scalar>,
    pub started: bool,
    pub row: Row,
}

impl Operator for Scan {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        if !std::mem::replace(&mut self.started, true) {
            self.reader.start(ctx, &[])?;
        }
        loop {
            self.row.clear();
            if !self.reader.read(ctx, &mut self.row)? {
                return Ok(None);
            }
            if passes(&self.filter, &self.row, ctx)? {
                let empty = Vec::with_capacity(self.row.len());
                return Ok(Some(std::mem::replace(&mut self.row, empty)));
            }
        }
    }

    fn reset(&mut self) {
        self.started = false;
        self.reader.stop();
    }
}

pub fn passes(conditions: &[Scalar], row: &[Value], ctx: &Ctx) -> Result<bool> {
    for condition in conditions {
        if !condition.is_true(row, ctx)? {
            return Ok(false);
        }
    }
    Ok(true)
}
