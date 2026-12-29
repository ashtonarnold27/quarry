//! Reading tables and indexes.

use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;

use super::eval::{NoEnv, like_bytes};
use super::sieve::Sieve;
use super::{Ctx, Operator};
use crate::catalog::{COMPUTED, Index, Table};
use crate::change::compact;
use crate::codec::{Raw, check_columns, key_rowid, prefix_end, rowid_key};
use crate::error::{Result, err};
use crate::plan::Scalar;
use crate::plan::physical::{Access, KeyRange};
use crate::sql::ast::BinaryOp;
use crate::storage::btree::Cursor;
use crate::value::{Row, Type, Value};

/// From a key up to but not including another, or to the end.
type Bounds = (Vec<u8>, Option<Vec<u8>>);

/// A condition that can be checked on the bytes of a row, before the row is
/// made. Each belongs to one column.
pub enum Test {
    Compare(BinaryOp, Value),
    /// Keeps the value for a later `CompareKept`.
    Keep(usize),
    /// Compares a value that was kept with this one.
    CompareKept(usize, BinaryOp),
    Like {
        pattern: Arc<str>,
        wanted: bool,
    },
    Among {
        list: Vec<Value>,
        wanted: bool,
    },
    IsNull(bool),
    /// The value must be among the keys of a join.
    Listed(Rc<Sieve>),
}

/// How many values can be kept at a time.
const KEPT: usize = 4;

/// Takes the conditions out of `filter` that can be checked without making a
/// row. `ordinal` leads from slots to columns.
pub fn take_tests(
    filter: &mut Vec<Scalar>,
    ordinal: impl Fn(usize) -> Option<usize>,
) -> Vec<(usize, Test)> {
    let mut tests = Vec::new();
    let mut kept = 0;
    let column = |expr: &Scalar| match expr {
        Scalar::Slot(slot) => ordinal(*slot),
        _ => None,
    };
    filter.retain(|condition| {
        if let Some(test) = test_of(condition, &column) {
            tests.push(test);
            return false;
        }
        if let Scalar::Binary { op, left, right } = condition
            && op.is_comparison()
            && kept < KEPT
            && let (Some(a), Some(b)) = (column(left), column(right))
            && a != b
        {
            // Columns are read in rising order.
            let (first, second, op) = if a < b { (a, b, *op) } else { (b, a, op.flipped()) };
            tests.push((first, Test::Keep(kept)));
            tests.push((second, Test::CompareKept(kept, op)));
            kept += 1;
            return false;
        }
        true
    });
    tests
}

fn test_of(
    condition: &Scalar,
    column: &impl Fn(&Scalar) -> Option<usize>,
) -> Option<(usize, Test)> {
    let (condition, wanted) = match condition {
        Scalar::Not(inner) => (&**inner, false),
        _ => (condition, true),
    };
    match condition {
        Scalar::Binary { op, left, right } if wanted && op.is_comparison() => match &**right {
            Scalar::Const(value) => Some((column(left)?, Test::Compare(*op, value.clone()))),
            _ => None,
        },
        Scalar::Like { expr, pattern, ignore_case: false } => match &**pattern {
            Scalar::Const(Value::Text(pattern)) => {
                Some((column(expr)?, Test::Like { pattern: pattern.clone(), wanted }))
            }
            _ => None,
        },
        Scalar::InList { expr, list } if list.len() <= 16 => {
            let value = |item: &Scalar| match item {
                Scalar::Const(value) if !value.is_null() => Some(value.clone()),
                _ => None,
            };
            let list = list.iter().map(value).collect::<Option<Vec<_>>>()?;
            Some((column(expr)?, Test::Among { list, wanted }))
        }
        Scalar::IsNull(expr) => Some((column(expr)?, Test::IsNull(wanted))),
        _ => None,
    }
}

fn holds(op: BinaryOp, order: Ordering) -> bool {
    match op {
        BinaryOp::Eq => order.is_eq(),
        BinaryOp::NotEq => order.is_ne(),
        BinaryOp::Less => order.is_lt(),
        BinaryOp::LessEq => order.is_le(),
        BinaryOp::Greater => order.is_gt(),
        _ => order.is_ge(),
    }
}

impl Test {
    #[inline]
    fn passes<'a>(&self, raw: Raw<'a>, kept: &mut [Raw<'a>; KEPT]) -> Result<bool> {
        Ok(match self {
            Self::Compare(op, value) => {
                raw.compare(Raw::of(value)).is_some_and(|order| holds(*op, order))
            }
            Self::Keep(at) => {
                kept[*at] = raw;
                true
            }
            Self::CompareKept(at, op) => {
                kept[*at].compare(raw).is_some_and(|order| holds(*op, order))
            }
            Self::Like { pattern, wanted } => match raw {
                Raw::Text(text) => like_bytes(text, pattern)? == *wanted,
                _ => false,
            },
            Self::Among { list, wanted } => {
                let is_equal = |v: &Value| raw.compare(Raw::of(v)) == Some(Ordering::Equal);
                !matches!(raw, Raw::Null) && list.iter().any(is_equal) == *wanted
            }
            Self::IsNull(wanted) => matches!(raw, Raw::Null) == *wanted,
            Self::Listed(sieve) => sieve.passes(raw),
        })
    }
}

/// Finds entries of an index that are like the one before.
struct Repeats {
    /// How many columns of the key count.
    columns: usize,
    /// The bytes of these columns in the last new entry.
    last: Option<Vec<u8>>,
    /// Repeats since then.
    count: u32,
}

impl Repeats {
    /// After so many repeats it is worth going down the tree for the next value.
    /// The way down costs about as much, so this never wastes more than half.
    const PATIENCE: u32 = 16;

    fn of(access: &Access) -> Option<Self> {
        let index = access.index.as_ref().filter(|_| access.once)?;
        let used = |c: &usize| access.columns.iter().any(|(ordinal, _)| ordinal == c);
        let columns = index.columns.iter().rposition(used).map_or(0, |at| at + 1);
        Some(Self { columns, last: None, count: 0 })
    }

    /// Whether `key` repeats the last one. Encoded values say where they end,
    /// so a key that starts with the same bytes starts with the same values.
    fn saw(&mut self, table: &Table, index: &Index, key: &[u8]) -> Result<bool> {
        if self.last.as_ref().is_some_and(|last| key.starts_with(last)) {
            self.count += 1;
            return Ok(true);
        }
        let mut end = 0;
        for place in 0..self.columns {
            index.skip(table, key, &mut end, place)?;
        }
        let last = self.last.get_or_insert_default();
        last.clear();
        last.extend_from_slice(&key[..end]);
        self.count = 0;
        Ok(false)
    }
}

/// Another way to read a table, for when a join turns out to want few keys.
pub struct Jumper {
    pub index: Option<Arc<Index>>,
    pub most: usize,
    pub sieve: Rc<Sieve>,
}

/// Reads the rows of a table that lie in some ranges of a tree.
pub struct Reader {
    pub table: Arc<Table>,
    pub index: Option<Arc<Index>>,
    pub ranges: Option<Vec<KeyRange>>,
    pub covering: bool,
    pub reverse: bool,
    /// The columns to read, in the order of the table. Computed ones are last.
    pub wanted: Vec<usize>,
    /// How to compute those, unless the index has them.
    computed: Option<Compute>,
    pub with_rowid: bool,
    /// Conditions on columns that are looked at before the row is made, in the
    /// order of the table.
    pub tests: Vec<(usize, Test)>,
    pub jumpers: Vec<Jumper>,
    repeats: Option<Repeats>,
    /// Bounds that are still to be read, the next one last.
    open: Vec<Bounds>,
    current: Option<Bounds>,
    /// Stays where it was from one range to the next.
    cursor: Cursor,
    /// Where the last row was that an index pointed at.
    rows: Cursor,
}

/// Columns that are computed from a record.
struct Compute {
    exprs: Vec<Scalar>,
    /// The columns that the expressions need. Their slots lead here.
    from: Vec<usize>,
    scratch: Row,
}

impl Compute {
    fn of(access: &Access) -> Option<Self> {
        let computed = access.columns.iter().filter_map(|(i, _)| i.checked_sub(COMPUTED));
        let mut exprs: Vec<_> = computed.map(|i| access.table.computed[i].expr.clone()).collect();
        if exprs.is_empty() || access.covering {
            return None;
        }
        let from = compact(exprs.iter_mut());
        Some(Self { exprs, from, scratch: Vec::new() })
    }
}

/// Appends the wanted columns of a record to `out`.
fn read_columns(
    table: &Table,
    rowid: i64,
    record: &[u8],
    wanted: &[usize],
    computed: &mut Option<Compute>,
    out: &mut Row,
) -> Result<()> {
    let Some(Compute { exprs, from, scratch }) = computed else {
        return table.decode_some(rowid, record, wanted, out);
    };
    table.decode_some(rowid, record, &wanted[..wanted.len() - exprs.len()], out)?;
    scratch.clear();
    table.decode_some(rowid, record, from, scratch)?;
    for expr in exprs {
        out.push(expr.eval(scratch, &NoEnv)?);
    }
    Ok(())
}

impl Reader {
    pub fn new(access: &Access, ranges: Option<Vec<KeyRange>>) -> Self {
        Self {
            computed: Compute::of(access),
            table: access.table.clone(),
            index: access.index.clone(),
            ranges,
            covering: access.covering,
            reverse: access.reverse,
            wanted: access.columns.iter().map(|(ordinal, _)| *ordinal).collect(),
            with_rowid: access.rowid.is_some(),
            tests: Vec::new(),
            jumpers: Vec::new(),
            repeats: Repeats::of(access),
            open: Vec::new(),
            current: None,
            cursor: access.index.as_ref().map_or(access.table.tree(), |i| i.tree()).cursor(),
            rows: access.table.tree().cursor(),
        }
    }

    /// Works out what to read. `row` supplies values for the limits.
    pub fn start(&mut self, ctx: &Ctx, row: &[Value]) -> Result<()> {
        self.current = None;
        self.open.clear();
        if let Some(repeats) = &mut self.repeats {
            repeats.last = None;
        }
        if !self.jumpers.is_empty() && self.jump(ctx) {
            return Ok(());
        }
        match &self.ranges {
            None => self.open.push((Vec::new(), None)),
            Some(ranges) => {
                for range in ranges {
                    let bounds = match &self.index {
                        Some(index) => index_bounds(index, range, ctx, row)?,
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

    /// Reads only the keys that a join listed, if they are few.
    fn jump(&mut self, ctx: &Ctx) -> bool {
        // Whatever way the last run took, a scan of everything is the default.
        self.index = None;
        self.cursor = self.table.tree().cursor();
        let lists = self.jumpers.iter().map(|j| (j, j.sieve.keys(j.most)));
        let Some((jumper, keys)) =
            lists.filter_map(|(j, keys)| Some((j, keys?))).min_by_key(|(_, keys)| keys.len())
        else {
            return false;
        };
        ctx.jumped(keys.len());
        if let Some(index) = &jumper.index {
            let is_date = self.table.at(index.columns[0]).ty == Type::Date;
            self.open.extend(keys.into_iter().map(|key| {
                let value = if is_date { Value::Date(key as i32) } else { Value::Integer(key) };
                let mut start = Vec::new();
                index.encode(&mut start, 0, &value);
                let end = prefix_end(&start);
                (start, end)
            }));
            self.cursor = index.tree().cursor();
            self.index = Some(index.clone());
        } else {
            let end = |key: i64| key.checked_add(1).map(|end| rowid_key(end).to_vec());
            self.open.extend(keys.into_iter().map(|key| (rowid_key(key).to_vec(), end(key))));
        }
        self.open.sort_unstable_by(|a, b| b.cmp(a));
        true
    }

    /// Appends the columns of the next row to `out`.
    pub fn read(&mut self, ctx: &Ctx, out: &mut Row) -> Result<bool> {
        loop {
            let cursor = &mut self.cursor;
            let Some((start, end)) = &self.current else {
                let Some(bounds) = self.open.pop() else { return Ok(false) };
                match (&bounds, self.reverse) {
                    ((start, _), false) => cursor.seek_near(ctx.txn, start)?,
                    ((_, Some(end)), true) => cursor.seek_before(ctx.txn, end)?,
                    ((_, None), true) => cursor.last(ctx.txn)?,
                }
                self.current = Some(bounds);
                continue;
            };
            let entry = cursor.entry().filter(|entry| {
                if self.reverse {
                    entry.key >= &start[..]
                } else {
                    end.as_ref().is_none_or(|end| entry.key < &end[..])
                }
            });
            let Some(entry) = entry else {
                self.current = None;
                continue;
            };
            ctx.step()?;
            let mut found = true;
            let key = entry.key;
            if let (Some(repeats), Some(index)) = (&mut self.repeats, &self.index)
                && repeats.saw(&self.table, index, key)?
            {
                let last = repeats.last.as_deref().unwrap_or_default();
                match (repeats.count >= Repeats::PATIENCE, self.reverse) {
                    (false, false) => cursor.next(ctx.txn)?,
                    (false, true) => cursor.prev(ctx.txn)?,
                    (true, true) => cursor.seek_before(ctx.txn, last)?,
                    (true, false) => match prefix_end(last) {
                        Some(after) => cursor.seek(ctx.txn, &after)?,
                        None => self.current = None,
                    },
                }
                continue;
            }
            match &self.index {
                None => {
                    let rowid = key_rowid(key)?;
                    let record = entry.value(ctx.txn)?;
                    found = passes_tests(&self.table, &self.tests, rowid, &record)?;
                    if found {
                        let (table, wanted) = (&self.table, &self.wanted);
                        read_columns(table, rowid, &record, wanted, &mut self.computed, out)?;
                        out.extend(self.with_rowid.then_some(Value::Integer(rowid)));
                    }
                }
                Some(index) => {
                    let split = key.len().checked_sub(8);
                    let split = split.ok_or_else(|| err!(Corrupt, "an index key is too short"))?;
                    let rowid = key_rowid(&key[split..])?;
                    if self.covering {
                        let base = out.len();
                        from_key(&self.table, index, &self.wanted, key, rowid, out)?;
                        for (ordinal, test) in &self.tests {
                            let slot = self.wanted.iter().position(|w| w == ordinal);
                            found &= match slot {
                                Some(slot) => {
                                    test.passes(Raw::of(&out[base + slot]), &mut [Raw::Null; KEPT])?
                                }
                                None => true,
                            };
                        }
                        if !found {
                            out.truncate(base);
                        }
                    } else {
                        self.rows.seek_near(ctx.txn, &key[split..])?;
                        let row = self.rows.entry().filter(|row| row.key == &key[split..]);
                        let record = row.ok_or_else(|| {
                            err!(Corrupt, "index {} points at a missing row", index.name)
                        })?;
                        let record = record.value(ctx.txn)?;
                        found = passes_tests(&self.table, &self.tests, rowid, &record)?;
                        if found {
                            let (table, wanted) = (&self.table, &self.wanted);
                            read_columns(table, rowid, &record, wanted, &mut self.computed, out)?;
                        }
                    }
                    if found {
                        out.extend(self.with_rowid.then_some(Value::Integer(rowid)));
                    }
                }
            }
            if self.reverse {
                cursor.prev(ctx.txn)?
            } else {
                cursor.next(ctx.txn)?
            }
            if found {
                return Ok(true);
            }
        }
    }

    pub fn stop(&mut self) {
        self.open.clear();
        self.current = None;
    }
}

fn passes_tests<'a>(
    table: &'a Table,
    tests: &[(usize, Test)],
    rowid: i64,
    record: &'a [u8],
) -> Result<bool> {
    // Without a test there is no need to look.
    if tests.is_empty() {
        return Ok(true);
    }
    let mut kept = [Raw::Null; KEPT];
    check_columns(record, tests, |ordinal, test, raw| {
        let raw = if table.rowid_column == Some(ordinal) {
            Raw::Integer(rowid)
        } else {
            raw.unwrap_or_else(|| Raw::of(&table.columns[ordinal].default))
        };
        test.passes(raw, &mut kept)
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
    for (place, &ordinal) in index.columns.iter().enumerate() {
        let value = index.decode(table, key, &mut at, place)?;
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
fn index_bounds(
    index: &Index,
    range: &KeyRange,
    ctx: &Ctx,
    row: &[Value],
) -> Result<Option<Bounds>> {
    let mut prefix = Vec::new();
    for (place, expr) in range.equal.iter().enumerate() {
        let value = expr.eval(row, ctx)?;
        if value.is_null() {
            return Ok(None);
        }
        index.encode(&mut prefix, place, &value);
    }
    let with = |expr: &Scalar| -> Result<Option<Vec<u8>>> {
        let value = expr.eval(row, ctx)?;
        let mut key = prefix.clone();
        index.encode(&mut key, range.equal.len(), &value);
        Ok((!value.is_null()).then_some(key))
    };
    if range.low.is_none() && range.high.is_none() {
        let end = prefix_end(&prefix);
        return Ok(Some((prefix, end)));
    }
    // In descending order the highest value is where the range starts.
    let falls = index.falls[range.equal.len()];
    let (low, high) = if falls { (&range.high, &range.low) } else { (&range.low, &range.high) };
    let start = match low {
        Some((expr, inclusive)) => match with(expr)? {
            Some(key) if *inclusive => key,
            Some(key) => match prefix_end(&key) {
                Some(after) => after,
                None => return Ok(None),
            },
            None => return Ok(None),
        },
        // Leave out the rows with NULL, which sort first, or last if it falls.
        None if !falls => [&prefix[..], &[1]].concat(),
        None => prefix.clone(),
    };
    let end = match high {
        Some((expr, inclusive)) => match with(expr)? {
            Some(key) if *inclusive => prefix_end(&key),
            Some(key) => Some(key),
            None => return Ok(None),
        },
        None if falls => Some([&prefix[..], &[0xFF]].concat()),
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
    /// How many values the last row had.
    pub width: usize,
}

impl Operator for Scan {
    fn next(&mut self, ctx: &Ctx) -> Result<Option<Row>> {
        let mut row = Vec::with_capacity(self.width);
        let found = self.next_into(ctx, &mut row)?;
        self.width = row.len();
        Ok(found.then_some(row))
    }

    fn next_into(&mut self, ctx: &Ctx, row: &mut Row) -> Result<bool> {
        if !std::mem::replace(&mut self.started, true) {
            self.reader.start(ctx, &[])?;
        }
        loop {
            row.clear();
            if !self.reader.read(ctx, row)? {
                return Ok(false);
            }
            if passes(&self.filter, row, ctx)? {
                return Ok(true);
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
