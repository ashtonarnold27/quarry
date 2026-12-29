//! Finds the indexes that would help a query most.
//!
//! The planner is the judge. It is shown indexes that do not exist, with the
//! size that they would have, and asked again how it would run the query. An
//! index that it would use, and that makes the plan clearly cheaper, is worth
//! suggesting. Nothing is built for this, so it takes milliseconds even if the
//! table is huge. Microsoft calls this "what-if" and described it in 1998.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::physical::{Access, Op, Plan, QueryPlan};
use super::{ColId, Columns, Logical, Scalar, SortKey};
use crate::catalog::{COMPUTED, Catalog, Index, Table};
use crate::error::Result;
use crate::exec::func::Function;
use crate::regex;
use crate::sql::ast::{BinaryOp, Ident};
use crate::storage::btree::Shape;
use crate::storage::page::{PAGE_SIZE, USABLE};
use crate::storage::txn::Txn;
use crate::util::FastMap;
use crate::value::{Type, Value};

/// More indexes than this for one query are a sign of something else.
const MOST: usize = 3;
/// An index must save this share of the first cost to be worth its keep.
const WORTH: f64 = 0.1;
/// Combinations to try for one table. Each takes as long as planning does.
const MOST_TRIED: usize = 60;
/// With more columns an index is little smaller than its table.
const MOST_COLUMNS: usize = 5;

#[derive(Clone, Debug)]
pub struct Suggestion {
    /// The statement that makes the index.
    pub sql: String,
    /// The cost of the query before and after, as the planner sees it.
    pub before: f64,
    pub after: f64,
    /// How much room the index would take, in bytes.
    pub size: u64,
}

/// How a query uses one of its tables. All columns are places in the table.
#[derive(Default)]
struct Use {
    table: String,
    /// Compared for being equal: with a value, a list or another table.
    equal: Vec<usize>,
    /// Compared in another way that an index can answer.
    range: Vec<usize>,
    /// Orders that would save a sort.
    sorts: Vec<Vec<(usize, bool)>>,
    read: Vec<usize>,
}

/// Suggests indexes, and gives a catalog in which they seem to exist.
/// `logical` is the query after all rewriting, and `plan` makes the plan with
/// what a catalog says.
pub fn suggest(
    txn: &Txn,
    catalog: &Catalog,
    logical: &Logical,
    columns: &Columns,
    plan: &dyn Fn(&Catalog) -> Result<QueryPlan>,
) -> Result<(Vec<Suggestion>, Catalog)> {
    let uses = uses(logical, columns);
    let mut catalog = catalog.clone();
    let mut before = plan(&catalog)?.root.cost;
    let at_first = before;
    let mut chosen: Vec<(Arc<Index>, Suggestion)> = Vec::new();
    let mut root = u32::MAX;
    while chosen.len() < MOST {
        let mut tried: Vec<(Index, QueryPlan)> = Vec::new();
        for used in uses.values() {
            let Ok(table) = catalog.table(&Ident::new(&used.table)).cloned() else { continue };
            for key in used.keys(&table) {
                let known = tried.iter().any(|(other, _)| {
                    other.table == table.name && other.columns.iter().eq(key.iter().map(|(c, _)| c))
                });
                if known {
                    continue;
                }
                root -= 1;
                let index = imagine(txn, &catalog, &table, &key, root)?;
                let plan = plan(&with(&catalog, &index)?)?;
                // Nor may it take the place of one that was chosen before.
                let mut wanted = chosen.iter().map(|(index, _)| index.root).chain([root]);
                if before - plan.root.cost >= at_first * WORTH
                    && wanted.all(|root| uses_index(&plan, root))
                {
                    tried.push((index, plan));
                }
            }
        }
        let cheapest = tried.iter().map(|(_, p)| p.root.cost).fold(f64::INFINITY, f64::min);
        // A wide index is a burden, so it has to be clearly better.
        let enough = cheapest + (before - cheapest) * 0.2;
        tried.retain(|(_, plan)| plan.root.cost <= enough);
        let width = |(index, plan): &(Index, QueryPlan)| (index.columns.len(), plan.root.cost);
        tried.sort_by(|a, b| width(a).partial_cmp(&width(b)).expect("costs are numbers"));
        if tried.is_empty() {
            break;
        }
        let (index, plan) = tried.swap_remove(0);
        catalog = with(&catalog, &index)?;
        let shape = index.imagined.expect("it does not exist");
        let table = catalog.table(&Ident::new(&index.table))?;
        let suggestion = Suggestion {
            sql: format!(
                "CREATE INDEX {} ON {} ({})",
                Ident::new(&index.name),
                Ident::new(&index.table),
                index.shown_columns(table)
            ),
            before,
            after: plan.root.cost,
            size: (shape.leaves * PAGE_SIZE as f64) as u64,
        };
        chosen.push((Arc::new(index), suggestion));
        before = plan.root.cost;
    }
    Ok((chosen.into_iter().map(|(_, suggestion)| suggestion).collect(), catalog))
}

fn with(catalog: &Catalog, index: &Index) -> Result<Catalog> {
    let mut catalog = catalog.clone();
    catalog.table_mut(&Ident::new(&index.table))?.indexes.push(Arc::new(index.clone()));
    Ok(catalog)
}

/// An index as it would be if it existed.
fn imagine(
    txn: &Txn,
    catalog: &Catalog,
    table: &Table,
    key: &[(usize, bool)],
    root: u32,
) -> Result<Index> {
    let names: Vec<_> = key.iter().map(|(column, _)| &*table.columns[*column].name).collect();
    let base = format!("{}_{}", table.name, names.join("_"));
    let numbers = (2..).map(|number| format!("{base}{number}"));
    let name = [base.clone()].into_iter().chain(numbers);
    let mut free = name.filter(|name| catalog.check_free(&Ident::new(name)).is_ok());
    let entries = table.tree().estimate(txn)?.entries;
    let width: f64 = key.iter().map(|(column, _)| width(table, *column)).sum();
    // Each entry also has the id of its row, its length and its place. A new
    // index is built in order, so its pages are full.
    let each = width + 9.0 + 3.0;
    let leaves = (entries * each / USABLE as f64).ceil().max(1.0);
    let branches = USABLE as f64 / (each + 4.0);
    let height = 1 + leaves.log(branches).ceil() as u32;
    Ok(Index {
        name: free.next().expect("numbers do not run out"),
        table: table.name.clone(),
        root,
        columns: key.iter().map(|(column, _)| *column).collect(),
        falls: key.iter().map(|(_, falls)| *falls).collect(),
        filter: None,
        unique: false,
        automatic: false,
        imagined: Some(Shape { height, leaves, entries }),
    })
}

/// The bytes that a value of a column takes in a key, on average.
fn width(table: &Table, column: usize) -> f64 {
    match table.columns[column].ty {
        Type::Boolean => 2.0,
        Type::Date => 5.0,
        Type::Integer | Type::Real | Type::Timestamp => 9.0,
        Type::Interval => 13.0,
        Type::Array(_) => 40.0,
        Type::Decimal => 25.0,
        Type::Text => {
            let Some(stats) = &table.stats else { return 20.0 };
            let Some(stats) = stats.columns.get(column) else { return 20.0 };
            let length = |value: &Value| match value {
                Value::Text(text) => text.len() as f64,
                _ => 0.0,
            };
            let common: f64 = stats.common.iter().map(|(v, share)| length(v) * share).sum();
            let others = stats.bounds.iter().map(length).sum::<f64>();
            3.0 + common + others / stats.bounds.len().max(1) as f64 * stats.rest()
        }
    }
}

/// Whether a plan reads the index with this root.
fn uses_index(plan: &QueryPlan, root: u32) -> bool {
    let reads = |access: &Access| access.index.as_ref().is_some_and(|index| index.root == root);
    fn any(plan: &Plan, reads: &dyn Fn(&Access) -> bool) -> bool {
        let here = match &plan.op {
            Op::Scan(access) | Op::IndexJoin { right: access, .. } => reads(access),
            _ => false,
        };
        here || plan.inputs().into_iter().any(|input| any(input, reads))
    }
    any(&plan.root, &reads) || plan.subplans.iter().any(|subplan| any(&subplan.plan, &reads))
}

impl Use {
    /// Every key that may be worth a try.
    fn keys(&self, table: &Table) -> Vec<Vec<(usize, bool)>> {
        let rising = |columns: &[usize]| columns.iter().map(|c| (*c, false)).collect::<Vec<_>>();
        let mut starts = vec![Vec::new()];
        starts.extend(self.equal.iter().map(|&column| rising(&[column])));
        for &a in &self.equal {
            starts.extend(self.equal.iter().filter(|&&b| a != b).map(|&b| rising(&[a, b])));
        }
        if self.equal.len() > 2 {
            starts.push(rising(&self.equal));
        }
        let mut keys: Vec<Vec<(usize, bool)>> = Vec::new();
        for start in starts {
            let ranges = self.range.iter().map(|&column| vec![(column, false)]);
            for end in [Vec::new()].into_iter().chain(ranges).chain(self.sorts.iter().cloned()) {
                let mut key = start.clone();
                for part in end {
                    if key.iter().all(|(column, _)| *column != part.0) {
                        key.push(part);
                    }
                }
                keys.push(key.clone());
                // One index is made wider only if it does not exist yet. A
                // second one that begins the same way is seldom worth it.
                let begins = |index: &Arc<Index>| {
                    index.columns.len() <= key.len()
                        && index.columns.iter().zip(&key).all(|(own, (column, _))| own == column)
                };
                if !key.is_empty() && table.indexes.iter().any(begins) {
                    continue;
                }
                // With all that the query reads, the table is not touched.
                let missing = self.read.iter().filter(|c| key.iter().all(|(own, _)| own != *c));
                key.extend(missing.map(|c| (*c, false)).collect::<Vec<_>>());
                keys.push(key);
            }
        }
        let mut good: Vec<Vec<(usize, bool)>> = Vec::new();
        for mut key in keys {
            // An index ends with the id of the row in any case.
            key.retain(|(column, _)| table.rowid_column != Some(*column));
            let exists = table.indexes.iter().any(|index| {
                index.filter.is_none() && index.columns.iter().eq(key.iter().map(|(c, _)| c))
            });
            let fits = !key.is_empty() && key.len() <= MOST_COLUMNS;
            if fits && !exists && !good.contains(&key) {
                good.push(key);
            }
        }
        good.sort_by_key(Vec::len);
        good.truncate(MOST_TRIED);
        good
    }
}

/// How a query uses its tables, by instance.
fn uses(logical: &Logical, columns: &Columns) -> BTreeMap<u32, Use> {
    let mut finder = Finder { columns, renamed: FastMap::default(), uses: BTreeMap::new() };
    finder.rename(logical);
    finder.plan(logical);
    finder.uses
}

struct Finder<'a> {
    columns: &'a Columns,
    /// Columns that got another id on the way up.
    renamed: FastMap<ColId, ColId>,
    uses: BTreeMap<u32, Use>,
}

impl Finder<'_> {
    fn rename(&mut self, plan: &Logical) {
        if let Logical::Project { exprs, .. } = plan {
            for (id, expr) in exprs {
                if let Scalar::Column(from) = expr
                    && from != id
                {
                    self.renamed.insert(*id, *from);
                }
            }
        }
        plan.inputs().into_iter().for_each(|input| self.rename(input));
    }

    /// The table column that an expression is, with the instance of its table.
    fn column(&self, expr: &Scalar) -> Option<(u32, usize)> {
        let &Scalar::Column(mut id) = expr else { return None };
        while let Some(from) = self.renamed.get(&id) {
            id = *from;
        }
        let origin = self.columns.get(id).origin.as_ref()?;
        (origin.ordinal < COMPUTED).then_some((origin.instance, origin.ordinal))
    }

    fn note(&mut self, instance: u32, column: usize, list: impl Fn(&mut Use) -> &mut Vec<usize>) {
        let list = list(self.uses.entry(instance).or_default());
        if !list.contains(&column) {
            list.push(column);
        }
    }

    fn plan(&mut self, plan: &Logical) {
        match plan {
            Logical::Scan { table, columns, .. } => {
                for (ordinal, id) in columns {
                    let Some(origin) = &self.columns.get(*id).origin else { continue };
                    self.uses.entry(origin.instance).or_default().table.clone_from(&table.name);
                    if *ordinal < COMPUTED {
                        self.note(origin.instance, *ordinal, |used| &mut used.read);
                    }
                }
            }
            Logical::Sort { keys, .. } => self.sort(keys),
            Logical::Aggregate { groups, aggregates, .. } => {
                let key = |expr: &Scalar| SortKey {
                    expr: expr.clone(),
                    descending: false,
                    nulls_first: true,
                };
                self.sort(&groups.iter().map(|(_, expr)| key(expr)).collect::<Vec<_>>());
                if groups.is_empty() {
                    let args = aggregates.iter().filter_map(|(_, a)| a.arg.as_ref());
                    args.for_each(|arg| self.sort(&[key(arg)]));
                }
            }
            _ => {}
        }
        let mut subqueries = Vec::new();
        plan.visit_exprs(&mut |expr| {
            self.condition(expr);
            subqueries.extend(expr.subqueries().into_iter().map(|s| s.plan.clone()));
        });
        for subquery in &subqueries {
            self.rename(subquery);
            self.plan(subquery);
        }
        plan.inputs().into_iter().for_each(|input| self.plan(input));
    }

    fn sort(&mut self, keys: &[SortKey]) {
        let mut found: Option<(u32, Vec<(usize, bool)>)> = None;
        for key in keys {
            let Some((instance, column)) = self.column(&key.expr) else { break };
            match &mut found {
                None => found = Some((instance, vec![(column, key.descending)])),
                Some((first, list)) if *first == instance => list.push((column, key.descending)),
                Some(_) => break,
            }
        }
        let Some((instance, mut list)) = found else { return };
        // An index can be read from either end.
        if list.iter().all(|(_, falls)| *falls) {
            list.iter_mut().for_each(|(_, falls)| *falls = false);
        }
        let sorts = &mut self.uses.entry(instance).or_default().sorts;
        if !sorts.contains(&list) {
            sorts.push(list);
        }
    }

    fn condition(&mut self, expr: &Scalar) {
        match expr {
            Scalar::Binary { op: BinaryOp::And | BinaryOp::Or, left, right } => {
                self.condition(left);
                self.condition(right);
            }
            Scalar::Binary { op, left, right } if op.is_comparison() => {
                let (left, right) = (self.column(left), self.column(right));
                if let (Some((a, _)), Some((b, _))) = (left, right)
                    && a == b
                {
                    return;
                }
                for (instance, column) in [left, right].into_iter().flatten() {
                    match op {
                        BinaryOp::Eq => self.note(instance, column, |used| &mut used.equal),
                        BinaryOp::NotEq => {}
                        _ => self.note(instance, column, |used| &mut used.range),
                    }
                }
            }
            Scalar::InList { expr, .. } => {
                if let Some((instance, column)) = self.column(expr) {
                    self.note(instance, column, |used| &mut used.equal);
                }
            }
            Scalar::Like { expr, ignore_case: false, .. } => {
                if let Some((instance, column)) = self.column(expr) {
                    self.note(instance, column, |used| &mut used.range);
                }
            }
            Scalar::Call(Function::RegexpLike, args) => match &args[..] {
                [expr, Scalar::Const(Value::Text(pattern))]
                    if !regex::prefix(pattern).is_empty() =>
                {
                    if let Some((instance, column)) = self.column(expr) {
                        self.note(instance, column, |used| &mut used.range);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}
