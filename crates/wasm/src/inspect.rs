//! Looks into the file: the catalog, trees, pages and the log.

use std::fmt::Write;

use quarry::catalog::{Catalog, Index, Table};
use quarry::codec::key_rowid;
use quarry::sql::ast::Statement;
use quarry::storage::btree::{child_at, internal_cell, leaf_cell};
use quarry::storage::page::{HEADER, PAGE_SIZE, PageKind, USABLE};
use quarry::storage::txn::Txn;
use quarry::{Database, Result, Value};

use crate::json::{Json, object};

pub fn schema(txn: &Txn, catalog: &Catalog) -> Result<Json> {
    let mut tables = Vec::new();
    for table in catalog.tables.values() {
        let columns = table.columns.iter().enumerate().map(|(i, column)| {
            let stats = table.stats.as_ref().map(|s| &s.columns[i]);
            let parent = table.foreign_keys.iter().find(|k| k.columns.contains(&i));
            object! {
                name: &*column.name,
                type: column.ty.to_string(),
                required: column.not_null,
                key: table.primary_key.contains(&i),
                parent: parent.map(|k| &*k.parent),
                distinct: stats.map(|s| s.distinct),
                nulls: stats.map(|s| s.nulls),
            }
        });
        let indexes = table.indexes.iter().map(|index| {
            object! {
                name: &*index.name,
                root: index.root,
                columns: index.shown_columns(table),
                filter: index.filter.as_ref().map(|f| f.expr.to_string()),
                unique: index.unique,
                automatic: index.automatic,
            }
        });
        let triggers = table.triggers.iter().map(|trigger| {
            let sql = Statement::CreateTrigger((**trigger).clone()).to_string();
            object! { name: &*trigger.name.name, sql: sql }
        });
        let rows = match &table.stats {
            Some(stats) => stats.rows,
            None => table.tree().estimate(txn)?.entries,
        };
        tables.push(object! {
            name: &*table.name,
            root: table.root,
            rows: rows,
            analyzed: table.stats.is_some(),
            columns: Json::list(columns),
            indexes: Json::list(indexes),
            triggers: Json::list(triggers),
            sql: table.to_sql(),
        });
    }
    let views = catalog
        .views
        .values()
        .map(|view| object! { name: &*view.name, sql: view.definition().to_string() });
    Ok(object! { tables: tables, views: Json::list(views) })
}

/// Whose tree starts at a page.
enum Owner<'a> {
    Table(&'a Table),
    Index(&'a Table, &'a Index),
    Catalog,
}

fn owner(catalog: &Catalog, root: u32) -> Owner<'_> {
    for table in catalog.tables.values() {
        if table.root == root {
            return Owner::Table(table);
        }
        if let Some(index) = table.indexes.iter().find(|i| i.root == root) {
            return Owner::Index(table, index);
        }
    }
    Owner::Catalog
}

impl Owner<'_> {
    /// A key as text. Separators in internal pages may be cut short, so not
    /// every key can be read to the end.
    fn key(&self, key: &[u8]) -> String {
        match self {
            Self::Table(_) => {
                // Zeros at the end of a separator were left out.
                let mut whole = [0; 8];
                let len = key.len().min(8);
                whole[..len].copy_from_slice(&key[..len]);
                key_rowid(&whole).map_or_else(|_| hex(key), |id| id.to_string())
            }
            Self::Index(table, index) => {
                let mut at = 0;
                let mut parts = Vec::new();
                for place in 0..index.columns.len() {
                    match index.decode(table, key, &mut at, place) {
                        Ok(value) => parts.push(short(&value)),
                        Err(_) => {
                            parts.push(format!("{}…", hex(&key[at.min(key.len())..])));
                            break;
                        }
                    }
                }
                parts.join(", ")
            }
            Self::Catalog => {
                String::from_utf8_lossy(key).chars().filter(|c| !c.is_control()).collect()
            }
        }
    }
}

fn short(value: &Value) -> String {
    let text = value.to_sql();
    if text.chars().count() > 40 {
        format!("{}…", text.chars().take(40).collect::<String>())
    } else {
        text
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

pub fn tree(txn: &Txn, catalog: &Catalog, root: u32) -> Result<Json> {
    let owner = owner(catalog, root);
    let mut pages = Vec::new();
    let mut level = vec![root];
    let mut depth = 0u32;
    while !level.is_empty() {
        let mut below = Vec::new();
        for id in level {
            let page = txn.read(id)?;
            let count = page.cell_count();
            let key = |i: usize| {
                if page.is_leaf() { leaf_cell(&page, i).key } else { internal_cell(&page, i).1 }
            };
            let ends = (count > 0).then(|| (owner.key(key(0)), owner.key(key(count - 1))));
            let children: Vec<u32> = if page.is_leaf() {
                Vec::new()
            } else {
                (0..=count).map(|i| child_at(&page, i)).collect()
            };
            let (first, last) = ends.unzip();
            pages.push(object! {
                id: id,
                depth: depth,
                leaf: page.is_leaf(),
                cells: count,
                used: page.used_space() as f64 / USABLE as f64,
                first: first,
                last: last,
                children: children.clone(),
            });
            below.extend(children);
        }
        level = below;
        depth += 1;
    }
    Ok(object! { root: root, height: depth, pages: pages })
}

pub fn page(txn: &Txn, catalog: &Catalog, root: u32, id: u32) -> Result<Json> {
    let owner = owner(catalog, root);
    let page = txn.read(id)?;
    let mut cells = Vec::new();
    let kind = page.kind()?;
    if matches!(kind, PageKind::Leaf | PageKind::Internal) {
        let count = page.cell_count();
        // A cell reaches to the next one, unless garbage lies between them.
        let mut starts: Vec<usize> = (0..count).map(|i| page.cell_offset(i)).collect();
        starts.sort_unstable();
        starts.push(PAGE_SIZE);
        for i in 0..count {
            let offset = page.cell_offset(i);
            let next = starts[starts.partition_point(|s| *s <= offset)];
            cells.push(if kind == PageKind::Leaf {
                let cell = leaf_cell(&page, i);
                let row = match &owner {
                    Owner::Table(table) => {
                        let row = table.decode_row(key_rowid(cell.key)?, &cell.value(txn)?)?;
                        Json::list(row.iter().map(short))
                    }
                    Owner::Index(..) => {
                        Json::list([key_rowid(&cell.key[cell.key.len() - 8..])?.to_string()])
                    }
                    Owner::Catalog => Json::Null,
                };
                object! {
                    offset: offset,
                    length: cell.length,
                    key: owner.key(cell.key),
                    row: row,
                    spills: cell.overflow(),
                }
            } else {
                let (child, key) = internal_cell(&page, i);
                object! { offset: offset, length: next - offset, key: owner.key(key), child: child }
            });
        }
    }
    Ok(object! {
        id: id,
        kind: name(kind),
        header: HEADER,
        link: page.link(),
        used: page.used_space(),
        checksum: format!("{:08x}", page.checksum()),
        cells: cells,
        bytes: hex(page.bytes()),
    })
}

fn name(kind: PageKind) -> &'static str {
    match kind {
        PageKind::Meta => "meta",
        PageKind::Internal => "internal",
        PageKind::Leaf => "leaf",
        PageKind::Overflow => "overflow",
        PageKind::Free => "free",
    }
}

/// Every page of the file with its kind and owner, and what the log holds.
pub fn storage(database: &Database) -> Result<Json> {
    let (txn, catalog) = database.snapshot()?;
    let mut owners: Vec<Option<(usize, &'static str)>> = vec![None; txn.meta.page_count as usize];
    let mut names = vec!["header and free pages".to_owned()];
    let mut trees = vec![("catalog".to_owned(), txn.meta.catalog)];
    for table in catalog.tables.values() {
        trees.push((table.name.clone(), table.root));
        trees.extend(table.indexes.iter().map(|i| (i.name.clone(), i.root)));
    }
    for (tree, root) in trees.into_iter().filter(|(_, root)| *root != 0) {
        names.push(tree);
        for (id, _) in (quarry::storage::btree::BTree { root }).pages(&txn)? {
            owners[id as usize] = Some((names.len() - 1, name(txn.read(id)?.kind()?)));
        }
    }
    let pages = owners.iter().enumerate().map(|(id, owner)| match owner {
        Some((tree, kind)) => Json::List(vec![(*tree).into(), (*kind).into()]),
        None => Json::List(vec![0usize.into(), if id == 0 { "meta" } else { "free" }.into()]),
    });
    let pages = Json::list(pages);
    let frames = database.pager().list_wal(0)?;
    let from = frames.len().saturating_sub(400);
    let stats = database.pager().stats();
    let log = frames[from..].iter().map(|(page, commit, last)| {
        Json::List(vec![(*page).into(), (*commit).into(), (*last).into()])
    });
    Ok(object! {
        size: PAGE_SIZE * txn.meta.page_count as usize,
        owners: names,
        pages: pages,
        frames: frames.len(),
        log: Json::list(log),
        hits: stats.hits,
        misses: stats.misses,
        commits: stats.commits,
        checkpoints: stats.checkpoints,
    })
}
