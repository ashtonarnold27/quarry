//! `VACUUM`: gives free pages back to the file system.
//!
//! Deleting rows leaves free pages in the middle of the file. A file can only
//! be cut at its end, so the last pages in use move into those holes, and every
//! page that pointed at one of them is written again. Nothing else is touched:
//! the work depends on how much was deleted, not on how much is left.
//!
//! It is a transaction like any other. The next checkpoint cuts the file.

use std::sync::Arc;

use crate::catalog::{self, Catalog, Index};
use crate::error::{Result, fail};
use crate::storage::btree::BTree;
use crate::storage::txn::Txn;
use crate::util::FastMap;

/// Gives the catalog, in which roots may have moved, and how many pages the
/// database is smaller.
pub fn vacuum(txn: &mut Txn, catalog: &Catalog) -> Result<(Catalog, u32)> {
    let mut catalog = catalog.clone();
    let before = txn.meta.page_count;
    if txn.meta.free_count == 0 {
        return Ok((catalog, 0));
    }
    let mut trees = vec![BTree { root: txn.meta.catalog }];
    for table in catalog.tables.values() {
        trees.push(table.tree());
        trees.extend(table.indexes.iter().map(|index| index.tree()));
    }
    let mut used = vec![false; before as usize];
    used[0] = true;
    for tree in &trees {
        tree.pages(txn)?.into_iter().for_each(|(page, _)| used[page as usize] = true);
    }
    let count = used.iter().filter(|used| **used).count();
    if count + txn.meta.free_count as usize != used.len() {
        fail!(Corrupt, "some pages are neither used nor free");
    }
    let holes = (0..count).filter(|page| !used[*page]);
    let last = (count..used.len()).filter(|page| used[*page]);
    let moves: FastMap<u32, u32> = last.map(|p| p as u32).zip(holes.map(|p| p as u32)).collect();
    for tree in &trees {
        tree.relocate(txn, &moves)?;
    }
    txn.shrink(count as u32);

    // The catalog itself may have moved, and it says where each root is.
    let place = |root: u32| moves.get(&root).copied().unwrap_or(root);
    txn.meta.catalog = place(txn.meta.catalog);
    for table in catalog.tables.values_mut() {
        if place(table.root) != table.root {
            let mut new = (**table).clone();
            new.root = place(table.root);
            // Removing it first makes room, so that the catalog does not grow.
            catalog::remove(txn, "table", &new.name)?;
            catalog::save_table(txn, &new)?;
            *table = Arc::new(new);
        }
        for i in 0..table.indexes.len() {
            let index = &table.indexes[i];
            if place(index.root) != index.root {
                let new = Index { root: place(index.root), ..(**index).clone() };
                catalog::remove(txn, "index", &new.name)?;
                catalog::save_index(txn, table, &new)?;
                Arc::make_mut(table).indexes[i] = Arc::new(new);
            }
        }
    }
    Ok((catalog, before - txn.meta.page_count))
}
