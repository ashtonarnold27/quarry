//! B+trees: sorted keys with values, both plain bytes.
//!
//! Tables and indexes are the same structure. A table maps row ids to records;
//! an index maps its columns, followed by the row id, to nothing.
//!
//! All values are in the leaves. An internal page with keys k1..kn has n + 1
//! children: child i holds the keys below k(i+1), and the last child, kept in
//! the page's link, holds the rest. The root never moves, so the catalog can
//! refer to a tree by its root page for good.
//!
//! ```text
//! leaf cell     = key length, value length × 2 + spilled, key, value or page id
//! internal cell = child page id(4), key length, key
//! ```

use std::borrow::Cow;
use std::sync::Arc;

use crate::codec::{put_varint, read_varint, varint_len};
use crate::error::{Result, fail};
use crate::storage::page::{Page, PageId, PageKind, USABLE};
use crate::storage::txn::Txn;
use crate::util::FastMap;

/// Four cells must fit in a page, or splitting could fail.
const MAX_CELL: usize = USABLE / 4 - 2;
pub const MAX_KEY: usize = MAX_CELL - 12;
/// Pages emptier than this look for a sibling to merge with.
const UNDERFULL: usize = USABLE / 3;

/// A leaf cell in parts.
pub struct LeafCell<'a> {
    pub key: &'a [u8],
    value: Stored<'a>,
    /// Bytes that the cell takes in the page.
    pub length: usize,
}

enum Stored<'a> {
    Here(&'a [u8]),
    /// The value was too long: its length and its first overflow page.
    Spilled(usize, PageId),
}

/// A tree of 2^32 pages with the fewest children that a page can have is not
/// as high as this.
const MAX_DEPTH: usize = 32;

/// Checks that a page that comes from a file keeps the rules that all code here
/// relies on. A checksum finds chance damage, but anybody can write a file with
/// the right checksums.
///
/// What a page says about others is checked on the way: see [`tree_page`].
pub fn check_format(page: &Page) -> Result<()> {
    let leaf = match page.kind()? {
        PageKind::Leaf => true,
        PageKind::Internal => false,
        PageKind::Meta | PageKind::Overflow | PageKind::Free => return Ok(()),
    };
    let mut used = 0;
    let mut last: Option<&[u8]> = None;
    for i in 0..page.checked_cell_count()? {
        let cell = page.cell(i);
        let (key, length) = parse(cell, leaf)?;
        if key.len() > MAX_KEY || length > MAX_CELL || last.is_some_and(|last| last >= key) {
            fail!(Corrupt, "cell {i} is too long or out of order");
        }
        used += length;
        last = Some(key);
    }
    page.check_space(used)
}

/// The key and the length of a cell that may be damaged.
fn parse(bytes: &[u8], leaf: bool) -> Result<(&[u8], usize)> {
    let mut at = if leaf { 0 } else { 4 };
    let bytes_at = |start: usize, len: u64| {
        let end = start.checked_add(usize::try_from(len).ok()?)?;
        Some((bytes.get(start..end)?, end))
    };
    let key_len = read_varint(bytes, &mut at)?;
    let rest = if leaf { read_varint(bytes, &mut at)? } else { 0 };
    let after = if rest & 1 == 1 { 4 } else { rest >> 1 };
    let found = bytes_at(at, key_len).and_then(|(key, end)| Some((key, bytes_at(end, after)?.1)));
    match found {
        Some(found) => Ok(found),
        None => fail!(Corrupt, "a cell goes past the end of its page"),
    }
}

/// Reads a page on the way down a tree.
fn tree_page(txn: &Txn, id: PageId, depth: usize) -> Result<Arc<Page>> {
    let page = txn.read(id)?;
    if !page.is_in_tree() {
        fail!(Corrupt, "page {id} should be part of a tree");
    }
    if depth > MAX_DEPTH {
        fail!(Corrupt, "page {id} leads back to itself");
    }
    Ok(page)
}

/// Goes down to the leaf that would hold a key.
fn find_leaf(txn: &Txn, root: PageId, key: &[u8]) -> Result<Arc<Page>> {
    let mut page = tree_page(txn, root, 0)?;
    let mut depth = 0;
    while !page.is_leaf() {
        depth += 1;
        page = tree_page(txn, child_at(&page, search_internal(&page, key)), depth)?;
    }
    Ok(page)
}

fn number(bytes: &[u8], at: &mut usize) -> usize {
    // Pages are checked when they are read from a file, so a cell that cannot
    // be parsed is a bug and not damage.
    read_varint(bytes, at).expect("cells are well formed") as usize
}

pub fn leaf_cell(page: &Page, index: usize) -> LeafCell<'_> {
    parse_leaf(page.cell(index))
}

fn parse_leaf(bytes: &[u8]) -> LeafCell<'_> {
    let mut at = 0;
    let key_len = number(bytes, &mut at);
    let value_len = number(bytes, &mut at);
    let key = &bytes[at..at + key_len];
    at += key_len;
    let spilled = value_len & 1 == 1;
    let value_len = value_len >> 1;
    let (value, end) = if spilled {
        let page = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
        (Stored::Spilled(value_len, page), at + 4)
    } else {
        (Stored::Here(&bytes[at..at + value_len]), at + value_len)
    };
    LeafCell { key, value, length: end }
}

impl<'a> LeafCell<'a> {
    pub fn value_len(&self) -> usize {
        match self.value {
            Stored::Here(value) => value.len(),
            Stored::Spilled(len, _) => len,
        }
    }

    pub fn overflow(&self) -> Option<PageId> {
        match self.value {
            Stored::Here(_) => None,
            Stored::Spilled(_, page) => Some(page),
        }
    }

    pub fn value(&self, txn: &Txn) -> Result<Cow<'a, [u8]>> {
        match self.value {
            Stored::Here(value) => Ok(Cow::Borrowed(value)),
            Stored::Spilled(len, first) => {
                if len.div_ceil(USABLE) > txn.meta.page_count as usize {
                    fail!(Corrupt, "a value is longer than the database");
                }
                let mut value = Vec::with_capacity(len);
                let mut next = first;
                while value.len() < len {
                    let page = txn.read(next)?;
                    if page.kind()? != PageKind::Overflow {
                        fail!(Corrupt, "page {next} should be an overflow page");
                    }
                    value.extend_from_slice(&page.body()[..USABLE.min(len - value.len())]);
                    next = page.link();
                }
                Ok(Cow::Owned(value))
            }
        }
    }
}

/// An internal cell: a child, and the key that all of its keys are below.
pub fn internal_cell(page: &Page, index: usize) -> (PageId, &[u8]) {
    let (child, key, _) = parse_internal(page.cell(index));
    (child, key)
}

fn parse_internal(bytes: &[u8]) -> (PageId, &[u8], usize) {
    let child = u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"));
    let mut at = 4;
    let len = number(bytes, &mut at);
    (child, &bytes[at..at + len], at + len)
}

fn cell_length(leaf: bool) -> impl Fn(&[u8]) -> usize {
    move |bytes| if leaf { parse_leaf(bytes).length } else { parse_internal(bytes).2 }
}

fn make_internal(child: PageId, key: &[u8]) -> Vec<u8> {
    let mut cell = Vec::with_capacity(key.len() + 6);
    cell.extend_from_slice(&child.to_le_bytes());
    put_varint(&mut cell, key.len() as u64);
    cell.extend_from_slice(key);
    cell
}

/// The child at a position, where the position after the last cell is the link.
pub fn child_at(page: &Page, index: usize) -> PageId {
    if index < page.cell_count() { internal_cell(page, index).0 } else { page.link() }
}

fn set_child(page: &mut Page, index: usize, child: PageId) {
    if index < page.cell_count() {
        page.cell_mut(index)[..4].copy_from_slice(&child.to_le_bytes());
    } else {
        page.set_link(child);
    }
}

/// The first position in a leaf whose key is not below `key`.
fn search_leaf(page: &Page, key: &[u8]) -> (usize, bool) {
    let (mut low, mut high) = (0, page.cell_count());
    // New rows mostly go to the end.
    if high > 0 && leaf_cell(page, high - 1).key < key {
        return (high, false);
    }
    while low < high {
        let middle = (low + high) / 2;
        match leaf_cell(page, middle).key.cmp(key) {
            std::cmp::Ordering::Less => low = middle + 1,
            std::cmp::Ordering::Equal => return (middle, true),
            std::cmp::Ordering::Greater => high = middle,
        }
    }
    (low, false)
}

/// The position of the child that would hold `key`.
fn search_internal(page: &Page, key: &[u8]) -> usize {
    let (mut low, mut high) = (0, page.cell_count());
    while low < high {
        let middle = (low + high) / 2;
        if internal_cell(page, middle).1 <= key { low = middle + 1 } else { high = middle }
    }
    low
}

/// The shortest key above `left` and not above `right`. Internal pages store
/// these instead of whole keys, which makes them hold more children.
fn separator(left: &[u8], right: &[u8]) -> Result<Vec<u8>> {
    if left >= right {
        fail!(Corrupt, "two pages of a tree are in the wrong order");
    }
    let same = left.iter().zip(right).take_while(|(a, b)| a == b).count();
    Ok(right[..=same].to_vec())
}

/// Copies cells out of a page, with their lengths known.
fn cells_of(page: &Page) -> Vec<Vec<u8>> {
    let length = cell_length(page.is_leaf());
    let cut = |i| {
        let cell = page.cell(i);
        cell[..length(cell)].to_vec()
    };
    (0..page.cell_count()).map(cut).collect()
}

fn fill(page: &mut Page, kind: PageKind, cells: &[Vec<u8>], link: PageId) {
    page.reset(kind);
    page.set_link(link);
    for (i, cell) in cells.iter().enumerate() {
        let fits = page.insert_cell(i, cell, |_| unreachable!("a fresh page has no garbage"));
        assert!(fits, "cells were divided so that they fit");
    }
}

/// Where to cut a list of cells so that both sides hold about as many bytes.
fn halfway(cells: &[Vec<u8>]) -> usize {
    let space = |c: &Vec<u8>| Page::space_for(c.len());
    let total: usize = cells.iter().map(space).sum();
    let mut left = 0;
    for (i, cell) in cells.iter().enumerate() {
        left += space(cell);
        if left * 2 >= total {
            // Take the cut on whichever side of this cell is more even.
            let without = left - space(cell);
            let cut = if total - 2 * without < 2 * left - total { i } else { i + 1 };
            return cut.clamp(1, cells.len() - 1);
        }
    }
    cells.len() - 1
}

/// What a split gives the parent: a key and the new page to its right.
type Split = (Vec<u8>, PageId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BTree {
    pub root: PageId,
}

/// A guess at the size of a tree, from a few walks down it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shape {
    pub height: u32,
    pub leaves: f64,
    pub entries: f64,
}

impl BTree {
    pub fn create(txn: &mut Txn) -> Result<Self> {
        Ok(Self { root: txn.allocate(PageKind::Leaf)? })
    }

    pub fn get(&self, txn: &Txn, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let page = find_leaf(txn, self.root, key)?;
        match search_leaf(&page, key) {
            (index, true) => Ok(Some(leaf_cell(&page, index).value(txn)?.into_owned())),
            _ => Ok(None),
        }
    }

    pub fn contains(&self, txn: &Txn, key: &[u8]) -> Result<bool> {
        let page = find_leaf(txn, self.root, key)?;
        Ok(search_leaf(&page, key).1)
    }

    /// Adds an entry, or replaces the value if the key is there. Says whether
    /// it replaced one.
    pub fn insert(&self, txn: &mut Txn, key: &[u8], value: &[u8]) -> Result<bool> {
        self.put(txn, key, value, true, None)
    }

    /// Adds an entry, or replaces one only if `replace` says so. Says whether
    /// the key was there. Many rows go in next to the one before, so this looks
    /// there first.
    pub fn insert_near(
        &self,
        txn: &mut Txn,
        key: &[u8],
        value: &[u8],
        replace: bool,
    ) -> Result<bool> {
        let place = match txn.place_in(self.root) {
            Some((leaf, is_last)) if belongs(&*txn.read(leaf)?, key, is_last) => Some(leaf),
            _ => None,
        };
        self.put(txn, key, value, replace, Some(place))
    }

    /// `near` is there if the place should be remembered, and holds the leaf if
    /// it is known already.
    fn put(
        &self,
        txn: &mut Txn,
        key: &[u8],
        value: &[u8],
        replace: bool,
        near: Option<Option<PageId>>,
    ) -> Result<bool> {
        check_length(key)?;
        let cell = make_leaf(txn, key, value)?;
        let mut descent = Descent { txn, key, replace, remember: None };
        if let Some(Some(leaf)) = near
            && let Some(found) = descent.change_leaf(leaf, &cell)?
        {
            return Ok(found);
        }
        descent.remember = near.map(|_| self.root);
        let (replaced, split) = descent.insert(self.root, 0, cell, true)?;
        if let Some((key, right)) = split {
            // The root stays where it is: its content moves to a new page.
            let content = txn.read(self.root)?;
            let left = txn.allocate(content.kind()?)?;
            *txn.write(left)? = (*content).clone();
            let cell = make_internal(left, &key);
            fill(txn.write(self.root)?, PageKind::Internal, &[cell], right);
        }
        Ok(replaced)
    }

    /// Fills an empty tree with keys that come in order. Each page is written
    /// once, and full.
    pub fn fill(&self, txn: &mut Txn, keys: &[Vec<u8>]) -> Result<()> {
        let mut children = Vec::new();
        let mut between = Vec::new();
        let mut page = Page::new(PageKind::Leaf);
        for (i, key) in keys.iter().enumerate() {
            check_length(key)?;
            let cell = make_leaf(txn, key, &[])?;
            if !page.insert_cell(page.cell_count(), &cell, cell_length(true)) {
                children.push(store(txn, &page)?);
                between.push(separator(&keys[i - 1], key)?);
                page.reset(PageKind::Leaf);
                assert!(page.insert_cell(0, &cell, cell_length(true)), "an empty page has room");
            }
        }
        // Each level holds the pages of the one below, until one page is enough.
        while !children.is_empty() {
            children.push(store(txn, &page)?);
            let (mut above, mut keys_above) = (Vec::new(), Vec::new());
            page.reset(PageKind::Internal);
            let mut i = 0;
            while i < between.len() {
                let cell = make_internal(children[i], &between[i]);
                if page.insert_cell(page.cell_count(), &cell, cell_length(false)) {
                    i += 1;
                    continue;
                }
                if i + 1 == between.len() {
                    // Leave two children for the last page, not one.
                    i -= 1;
                    let length = make_internal(children[i], &between[i]).len();
                    page.remove_cell(page.cell_count() - 1, length);
                }
                page.set_link(children[i]);
                above.push(store(txn, &page)?);
                keys_above.push(std::mem::take(&mut between[i]));
                page.reset(PageKind::Internal);
                i += 1;
            }
            page.set_link(*children.last().expect("one was just added"));
            (children, between) = (above, keys_above);
        }
        *txn.write(self.root)? = page;
        Ok(())
    }

    /// Removes an entry. Says whether it was there.
    pub fn delete(&self, txn: &mut Txn, key: &[u8]) -> Result<bool> {
        let found = delete_from(txn, self.root, 0, key)?;
        let root = txn.read(self.root)?;
        if !root.is_leaf() && root.cell_count() == 0 {
            // Only one child is left, so it can take the place of the root.
            let child = root.link();
            let content = txn.read(child)?;
            *txn.write(self.root)? = (*content).clone();
            txn.free(child)?;
        }
        Ok(found)
    }

    /// Frees every page of the tree, the root included.
    pub fn destroy(&self, txn: &mut Txn) -> Result<()> {
        for (page, _) in self.pages(txn)? {
            txn.free(page)?;
        }
        Ok(())
    }

    /// Every page of the tree with its depth, parents first. Overflow pages
    /// have the depth of the leaf that they belong to.
    pub fn pages(&self, txn: &Txn) -> Result<Vec<(PageId, u32)>> {
        let mut pages = Vec::new();
        let mut open = vec![(self.root, 0)];
        while let Some((id, depth)) = open.pop() {
            pages.push((id, depth));
            if pages.len() > txn.meta.page_count as usize {
                fail!(Corrupt, "a page belongs to a tree twice");
            }
            let page = tree_page(txn, id, depth as usize)?;
            if page.is_leaf() {
                for i in 0..page.cell_count() {
                    let mut next = leaf_cell(&page, i).overflow().unwrap_or(0);
                    while next != 0 {
                        if pages.len() > txn.meta.page_count as usize {
                            fail!(Corrupt, "a page belongs to a tree twice");
                        }
                        pages.push((next, depth));
                        next = txn.read(next)?.link();
                    }
                }
            } else {
                let children = (0..=page.cell_count()).rev();
                open.extend(children.map(|i| (child_at(&page, i), depth + 1)));
            }
        }
        Ok(pages)
    }

    /// Moves some of the pages to free ones, and corrects whatever points at
    /// them.
    pub fn relocate(&self, txn: &mut Txn, moves: &FastMap<PageId, PageId>) -> Result<()> {
        for (id, _) in self.pages(txn)? {
            let old = txn.read(id)?;
            let mut page = (*old).clone();
            let mut changed = moves.contains_key(&id);
            let mut place = |page: PageId| match moves.get(&page) {
                Some(new) => {
                    changed = true;
                    *new
                }
                None => page,
            };
            match old.kind()? {
                PageKind::Internal => {
                    for i in 0..=old.cell_count() {
                        set_child(&mut page, i, place(child_at(&old, i)));
                    }
                }
                PageKind::Leaf => {
                    for i in 0..old.cell_count() {
                        let cell = leaf_cell(&old, i);
                        if let Some(first) = cell.overflow() {
                            // The page id is the end of the cell.
                            let at = cell.length - 4..cell.length;
                            page.cell_mut(i)[at].copy_from_slice(&place(first).to_le_bytes());
                        }
                    }
                }
                _ => page.set_link(place(old.link())),
            }
            if changed {
                *txn.write(moves.get(&id).copied().unwrap_or(id))? = page;
            }
        }
        Ok(())
    }

    /// Guesses the size from a few paths, or counts exactly if the tree is
    /// small. The planner calls this for tables it has no statistics on.
    pub fn estimate(&self, txn: &Txn) -> Result<Shape> {
        const PATHS: usize = 4;
        let root = tree_page(txn, self.root, 0)?;
        if root.is_leaf() {
            return Ok(Shape { height: 1, leaves: 1.0, entries: root.cell_count() as f64 });
        }
        let children = root.cell_count() + 1;
        let paths = children.min(PATHS);
        let mut sum = Shape::default();
        for path in 0..paths {
            let child =
                |page: &Page, children| child_at(page, (2 * path + 1) * children / (2 * paths));
            let mut page = tree_page(txn, child(&root, children), 1)?;
            let mut leaves = children as f64;
            let mut height = 2;
            while !page.is_leaf() {
                let children = page.cell_count() + 1;
                leaves *= children as f64;
                height += 1;
                page = tree_page(txn, child(&page, children), height as usize)?;
            }
            sum.height = height;
            sum.leaves += leaves / paths as f64;
            sum.entries += leaves * page.cell_count() as f64 / paths as f64;
        }
        Ok(sum)
    }

    /// Checks every rule that the structure relies on, for tests and for
    /// `PRAGMA integrity_check`. Gives the number of entries.
    pub fn check(&self, txn: &Txn) -> Result<u64> {
        let mut depth = None;
        check_page(txn, self.root, None, None, 0, &mut depth)
    }

    pub fn cursor(&self) -> Cursor {
        Cursor { root: self.root, path: Vec::new() }
    }
}

fn check_length(key: &[u8]) -> Result<()> {
    if key.len() > MAX_KEY {
        let length = key.len();
        fail!(Constraint, "an indexed value of {length} bytes is too long; the limit is {MAX_KEY}");
    }
    Ok(())
}

fn store(txn: &mut Txn, page: &Page) -> Result<PageId> {
    let id = txn.allocate(page.kind()?)?;
    *txn.write(id)? = page.clone();
    Ok(id)
}

fn make_leaf(txn: &mut Txn, key: &[u8], value: &[u8]) -> Result<Vec<u8>> {
    let mut cell = Vec::with_capacity(key.len() + value.len() + 8);
    let size = varint_len(key.len() as u64) + varint_len((value.len() as u64) << 1);
    let spill = size + key.len() + value.len() > MAX_CELL;
    put_varint(&mut cell, key.len() as u64);
    put_varint(&mut cell, (value.len() as u64) << 1 | u64::from(spill));
    cell.extend_from_slice(key);
    if spill {
        // Written from the end, so that each page can link to the next.
        let mut next = 0;
        for part in value.chunks(USABLE).rev() {
            let id = txn.allocate(PageKind::Overflow)?;
            let page = txn.write(id)?;
            page.body_mut()[..part.len()].copy_from_slice(part);
            page.set_link(next);
            next = id;
        }
        cell.extend_from_slice(&next.to_le_bytes());
    } else {
        cell.extend_from_slice(value);
    }
    Ok(cell)
}

fn free_overflow(txn: &mut Txn, first: Option<PageId>) -> Result<()> {
    let mut next = first.unwrap_or(0);
    while next != 0 {
        let page = txn.read(next)?;
        if page.kind()? != PageKind::Overflow {
            fail!(Corrupt, "page {next} should be an overflow page");
        }
        let link = page.link();
        txn.free(next)?;
        next = link;
    }
    Ok(())
}

/// The way down to the leaf of a key, and what to do there.
struct Descent<'a> {
    txn: &'a mut Txn,
    key: &'a [u8],
    /// Whether an entry with the same key makes way for the new one.
    replace: bool,
    /// The root of the tree, if the leaf should be remembered.
    remember: Option<PageId>,
}

/// Whether a key goes to this leaf and to no other.
fn belongs(leaf: &Page, key: &[u8], is_last: bool) -> bool {
    let count = leaf.cell_count();
    leaf.is_leaf()
        && count > 0
        && leaf_cell(leaf, 0).key <= key
        && (is_last || key <= leaf_cell(leaf, count - 1).key)
}

impl Descent<'_> {
    /// Changes the leaf that the key belongs to, and says whether the key was
    /// there. None if there is not enough room, and then nothing has changed.
    fn change_leaf(&mut self, id: PageId, cell: &[u8]) -> Result<Option<bool>> {
        let page = self.txn.read(id)?;
        let (index, found) = search_leaf(&page, self.key);
        if found && !self.replace {
            return Ok(Some(true));
        }
        let old = found.then(|| leaf_cell(&page, index));
        let old = old.map(|old| (old.length, old.overflow()));
        let has_room = page.free_space() >= Page::space_for(cell.len());
        if !has_room && old.is_none_or(|(length, _)| cell.len() > length) {
            return Ok(None);
        }
        // A page that nobody else looks at is changed without copying it.
        drop(page);
        if let Some((length, overflow)) = old {
            free_overflow(self.txn, overflow)?;
            let page = self.txn.write(id)?;
            if page.replace_cell(index, length, cell) {
                return Ok(Some(true));
            }
            page.remove_cell(index, length);
        }
        let added = self.txn.write(id)?.insert_cell(index, cell, cell_length(true));
        assert!(added, "there was enough room");
        Ok(Some(found))
    }

    /// Puts a cell into the part of the tree below a page. Says whether the key
    /// was there already. `rightmost` says that no page of this level is
    /// further right.
    fn insert(
        &mut self,
        id: PageId,
        depth: usize,
        cell: Vec<u8>,
        rightmost: bool,
    ) -> Result<(bool, Option<Split>)> {
        let page = tree_page(self.txn, id, depth)?;
        if page.is_leaf() {
            drop(page);
            if let Some(found) = self.change_leaf(id, &cell)? {
                if let Some(root) = self.remember {
                    self.txn.remember_place(root, id, rightmost);
                }
                return Ok((found, None));
            }
            let page = self.txn.read(id)?;
            let (index, found) = search_leaf(&page, self.key);
            if found {
                let old = leaf_cell(&page, index);
                let (length, overflow) = (old.length, old.overflow());
                drop(page);
                free_overflow(self.txn, overflow)?;
                self.txn.write(id)?.remove_cell(index, length);
            }
            let appending = rightmost && !found;
            return Ok((found, place(self.txn, id, index, cell, appending)?));
        }
        let index = search_internal(&page, self.key);
        let child = child_at(&page, index);
        let last = index == page.cell_count();
        drop(page);
        let (found, split) = self.insert(child, depth + 1, cell, rightmost && last)?;
        let Some((key, right)) = split else { return Ok((found, None)) };
        // The child kept the lower half. Its old place now leads to the upper one.
        set_child(self.txn.write(id)?, index, right);
        let cell = make_internal(child, &key);
        Ok((found, place(self.txn, id, index, cell, rightmost)?))
    }
}

/// Puts a cell into a page, and splits the page if it is full.
fn place(
    txn: &mut Txn,
    id: PageId,
    index: usize,
    cell: Vec<u8>,
    rightmost: bool,
) -> Result<Option<Split>> {
    let page = txn.write(id)?;
    let leaf = page.is_leaf();
    if page.insert_cell(index, &cell, cell_length(leaf)) {
        return Ok(None);
    }
    let appending = rightmost && index == page.cell_count();
    if leaf && appending {
        // The page stays as it is, and the cell begins the next one.
        let (last, new) = (leaf_cell(page, index - 1).key, parse_leaf(&cell).key);
        let key = separator(last, new)?;
        let right = txn.allocate(PageKind::Leaf)?;
        assert!(
            txn.write(right)?.insert_cell(0, &cell, cell_length(true)),
            "an empty page has room"
        );
        return Ok(Some((key, right)));
    }
    let link = page.link();
    let mut cells = cells_of(page);
    cells.insert(index, cell);
    // Rows mostly arrive in key order. Splitting in the middle would then
    // leave every page half empty for ever, so leave the left page full.
    let cut = if appending { cells.len() - 1 } else { halfway(&cells) };
    let kind = if leaf { PageKind::Leaf } else { PageKind::Internal };
    let right = txn.allocate(kind)?;
    let key = divide(txn, id, right, &cells, cut, link)?;
    Ok(Some((key, right)))
}

/// Fills two pages from one list of cells. Gives the key between them.
fn divide(
    txn: &mut Txn,
    left: PageId,
    right: PageId,
    cells: &[Vec<u8>],
    cut: usize,
    link: PageId,
) -> Result<Vec<u8>> {
    let kind = txn.read(left)?.kind()?;
    if kind == PageKind::Leaf {
        let key = separator(parse_leaf(&cells[cut - 1]).key, parse_leaf(&cells[cut]).key)?;
        fill(txn.write(left)?, kind, &cells[..cut], 0);
        fill(txn.write(right)?, kind, &cells[cut..], 0);
        return Ok(key);
    }
    // The key in the middle moves up, and its child becomes the left page's last.
    let cut = cut.min(cells.len() - 2);
    let (child, key, _) = parse_internal(&cells[cut]);
    fill(txn.write(left)?, kind, &cells[..cut], child);
    fill(txn.write(right)?, kind, &cells[cut + 1..], link);
    Ok(key.to_vec())
}

fn delete_from(txn: &mut Txn, id: PageId, depth: usize, key: &[u8]) -> Result<bool> {
    let page = tree_page(txn, id, depth)?;
    if page.is_leaf() {
        let (index, found) = search_leaf(&page, key);
        if found {
            let old = leaf_cell(&page, index);
            let (length, overflow) = (old.length, old.overflow());
            drop(page);
            free_overflow(txn, overflow)?;
            txn.write(id)?.remove_cell(index, length);
        }
        return Ok(found);
    }
    let index = search_internal(&page, key);
    let child = child_at(&page, index);
    let found = delete_from(txn, child, depth + 1, key)?;
    if found && page.cell_count() > 0 && txn.read(child)?.used_space() < UNDERFULL {
        // Prefer the sibling on the left. Only the first child has none.
        merge(txn, id, index.saturating_sub(1))?;
    }
    Ok(found)
}

/// Joins the children at `index` and `index + 1`, or evens them out if they do
/// not fit in one page.
fn merge(txn: &mut Txn, parent: PageId, index: usize) -> Result<()> {
    let page = txn.read(parent)?;
    let (left_id, key) = internal_cell(&page, index);
    let right_id = child_at(&page, index + 1);
    let (left, right) = (txn.read(left_id)?, txn.read(right_id)?);
    if left_id == right_id || left.kind()? != right.kind()? {
        fail!(Corrupt, "pages {left_id} and {right_id} cannot be neighbours");
    }
    let old_length = make_internal(left_id, key).len();

    let mut cells = cells_of(&left);
    if !left.is_leaf() {
        cells.push(make_internal(left.link(), key));
    }
    cells.extend(cells_of(&right));
    let link = right.link();
    let kind = left.kind()?;
    let total: usize = cells.iter().map(|c| Page::space_for(c.len())).sum();

    if total <= USABLE {
        fill(txn.write(left_id)?, kind, &cells, link);
        txn.free(right_id)?;
        let page = txn.write(parent)?;
        page.remove_cell(index, old_length);
        set_child(page, index, left_id);
        return Ok(());
    }
    let cut = halfway(&cells);
    let new_key = if left.is_leaf() {
        separator(parse_leaf(&cells[cut - 1]).key, parse_leaf(&cells[cut]).key)?
    } else {
        parse_internal(&cells[cut.min(cells.len() - 2)]).1.to_vec()
    };
    let cell = make_internal(left_id, &new_key);
    if page.free_space() + old_length < cell.len() {
        // The new key does not fit in the parent. An uneven pair is harmless.
        return Ok(());
    }
    divide(txn, left_id, right_id, &cells, cut, link)?;
    let page = txn.write(parent)?;
    page.remove_cell(index, old_length);
    assert!(page.insert_cell(index, &cell, cell_length(false)), "the space was checked");
    Ok(())
}

fn check_page(
    txn: &Txn,
    id: PageId,
    low: Option<&[u8]>,
    high: Option<&[u8]>,
    depth: u32,
    leaf_depth: &mut Option<u32>,
) -> Result<u64> {
    let page = tree_page(txn, id, depth as usize)?;
    let count = page.cell_count();
    let key = |i| if page.is_leaf() { leaf_cell(&page, i).key } else { internal_cell(&page, i).1 };
    for i in 0..count {
        let bounds = low.is_none_or(|low| low <= key(i)) && high.is_none_or(|high| key(i) < high);
        if !bounds || (i > 0 && key(i - 1) >= key(i)) {
            fail!(Corrupt, "page {id} has a key out of order at {i}");
        }
    }
    if page.is_leaf() {
        if *leaf_depth.get_or_insert(depth) != depth {
            fail!(Corrupt, "leaf {id} is at depth {depth}, unlike other leaves");
        }
        for i in 0..count {
            let cell = leaf_cell(&page, i);
            if cell.value(txn)?.len() != cell.value_len() {
                fail!(Corrupt, "page {id} has a value of the wrong length at {i}");
            }
        }
        return Ok(count as u64);
    }
    let mut entries = 0;
    for i in 0..=count {
        let low = if i == 0 { low } else { Some(key(i - 1)) };
        let high = if i == count { high } else { Some(key(i)) };
        entries += check_page(txn, child_at(&page, i), low, high, depth + 1, leaf_depth)?;
    }
    Ok(entries)
}

/// A position in a tree. It holds on to the pages it stands on, so it stays
/// valid only while the tree does not change.
#[derive(Clone)]
pub struct Cursor {
    root: PageId,
    /// From the root to a leaf, with the position in each page.
    path: Vec<(Arc<Page>, usize)>,
}

impl Cursor {
    /// Goes to the first entry whose key is at least `key`.
    pub fn seek(&mut self, txn: &Txn, key: &[u8]) -> Result<()> {
        self.path.clear();
        let mut page = tree_page(txn, self.root, 0)?;
        while !page.is_leaf() {
            let index = search_internal(&page, key);
            let child = child_at(&page, index);
            self.path.push((page, index));
            page = tree_page(txn, child, self.path.len())?;
        }
        let index = search_leaf(&page, key).0;
        self.path.push((page, index));
        self.settle_forward(txn)
    }

    /// Like `seek`, but looks around first. Someone who asks for many keys often
    /// asks for neighbours.
    pub fn seek_near(&mut self, txn: &Txn, key: &[u8]) -> Result<()> {
        if let Some((page, index)) = self.path.last_mut()
            && let count = page.cell_count()
            && count > 0
        {
            let next = (*index + 1).min(count - 1);
            if leaf_cell(page, next).key == key {
                *index = next;
                return Ok(());
            }
            if leaf_cell(page, 0).key <= key && key <= leaf_cell(page, count - 1).key {
                *index = search_leaf(page, key).0;
                return Ok(());
            }
        }
        self.seek(txn, key)
    }

    pub fn first(&mut self, txn: &Txn) -> Result<()> {
        self.path.clear();
        self.descend(txn, self.root, false)?;
        self.settle_forward(txn)
    }

    pub fn last(&mut self, txn: &Txn) -> Result<()> {
        self.path.clear();
        self.descend(txn, self.root, true)?;
        self.prev(txn)
    }

    /// Goes to the last entry whose key is below `key`.
    pub fn seek_before(&mut self, txn: &Txn, key: &[u8]) -> Result<()> {
        self.path.clear();
        let mut page = tree_page(txn, self.root, 0)?;
        while !page.is_leaf() {
            let index = search_internal(&page, key);
            let child = child_at(&page, index);
            self.path.push((page, index));
            page = tree_page(txn, child, self.path.len())?;
        }
        let index = search_leaf(&page, key).0;
        self.path.push((page, index));
        self.prev(txn)
    }

    /// Walks down one edge. At the right edge it ends after the last entry.
    fn descend(&mut self, txn: &Txn, mut id: PageId, right: bool) -> Result<()> {
        loop {
            let page = tree_page(txn, id, self.path.len())?;
            let index = if right { page.cell_count() } else { 0 };
            if page.is_leaf() {
                self.path.push((page, index));
                return Ok(());
            }
            id = child_at(&page, index);
            self.path.push((page, index));
        }
    }

    /// If the cursor is past the end of a leaf, goes to the next one.
    fn settle_forward(&mut self, txn: &Txn) -> Result<()> {
        while let Some((page, index)) = self.path.last() {
            if *index < page.cell_count() {
                return Ok(());
            }
            self.path.pop();
            while let Some((page, index)) = self.path.last_mut() {
                if *index < page.cell_count() {
                    *index += 1;
                    let child = child_at(page, *index);
                    self.descend(txn, child, false)?;
                    break;
                }
                self.path.pop();
            }
        }
        Ok(())
    }

    pub fn next(&mut self, txn: &Txn) -> Result<()> {
        if let Some((_, index)) = self.path.last_mut() {
            *index += 1;
        }
        self.settle_forward(txn)
    }

    pub fn prev(&mut self, txn: &Txn) -> Result<()> {
        while let Some((_, index)) = self.path.last_mut() {
            if *index > 0 {
                *index -= 1;
                return Ok(());
            }
            self.path.pop();
            while let Some((page, index)) = self.path.last_mut() {
                if *index > 0 {
                    *index -= 1;
                    let child = child_at(page, *index);
                    self.descend(txn, child, true)?;
                    break;
                }
                self.path.pop();
            }
        }
        Ok(())
    }

    /// The entry under the cursor, or none past either end.
    pub fn entry(&self) -> Option<LeafCell<'_>> {
        let (page, index) = self.path.last()?;
        Some(leaf_cell(page, *index))
    }
}
