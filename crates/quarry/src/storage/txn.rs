//! One transaction's view of the pages.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{Result, fail};
use crate::storage::page::{Page, PageId, PageKind};
use crate::storage::pager::Pager;
use crate::util::FastMap;

const MAGIC: &[u8; 8] = b"QUARRYDB";
const FORMAT: u32 = 2;

/// Page 0: facts about the whole database.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub page_count: u32,
    /// The first of a chain of free pages, or 0.
    pub free_list: PageId,
    pub free_count: u32,
    /// The root of the B+tree that describes all tables, or 0.
    pub catalog: PageId,
    /// Changes whenever the catalog does.
    pub schema_version: u32,
}

impl Meta {
    pub fn read(page: &Page) -> Result<Self> {
        let body = page.body();
        if &body[..8] != MAGIC {
            fail!(Corrupt, "this is not a Quarry database");
        }
        let word = |i: usize| {
            u32::from_le_bytes(body[8 + i * 4..12 + i * 4].try_into().expect("four bytes"))
        };
        if word(0) != FORMAT {
            fail!(Corrupt, "the file has format {}, and this engine reads {FORMAT}", word(0));
        }
        Ok(Self {
            page_count: word(1),
            free_list: word(2),
            free_count: word(3),
            catalog: word(4),
            schema_version: word(5),
        })
    }

    fn write(&self) -> Page {
        let mut page = Page::new(PageKind::Meta);
        let body = page.body_mut();
        body[..8].copy_from_slice(MAGIC);
        let words = [
            FORMAT,
            self.page_count,
            self.free_list,
            self.free_count,
            self.catalog,
            self.schema_version,
        ];
        for (i, word) in words.iter().enumerate() {
            body[8 + i * 4..12 + i * 4].copy_from_slice(&word.to_le_bytes());
        }
        page
    }
}

pub struct Txn {
    pager: Arc<Pager>,
    snapshot: u64,
    pub meta: Meta,
    /// The same as it is in the file.
    stored: Meta,
    changes: Option<Changes>,
    /// The leaf where the last row went in some of the trees, by their roots,
    /// and whether it is the last leaf. Emptied when a tree gets or loses a page.
    places: FastMap<PageId, (PageId, bool)>,
    /// How long to wait for another writer.
    pub patience: Duration,
    hits: Cell<u64>,
    misses: Cell<u64>,
    /// The pages read, in order, while someone is watching.
    trail: RefCell<Option<Vec<(PageId, bool)>>>,
}

/// Pages that the transaction has written. They stay in memory until commit.
#[derive(Default)]
struct Changes {
    pages: FastMap<PageId, Arc<Page>>,
    savepoints: Vec<Savepoint>,
}

/// How to get back to an earlier moment: the pages changed since, as they were.
struct Savepoint {
    meta: Meta,
    before: FastMap<PageId, Option<Arc<Page>>>,
}

impl Txn {
    pub fn begin(pager: &Arc<Pager>) -> Result<Self> {
        let snapshot = pager.begin()?;
        let mut txn = Self {
            pager: pager.clone(),
            snapshot,
            meta: Meta { page_count: 1, ..Meta::default() },
            stored: Meta::default(),
            changes: None,
            places: FastMap::default(),
            patience: Duration::ZERO,
            hits: Cell::new(0),
            misses: Cell::new(0),
            trail: RefCell::new(None),
        };
        if !pager.is_blank()? {
            txn.stored = Meta::read(&pager.read(0, snapshot)?.0)?;
            txn.meta = txn.stored;
        }
        Ok(txn)
    }

    pub fn snapshot(&self) -> u64 {
        self.snapshot
    }

    pub fn is_writing(&self) -> bool {
        self.changes.is_some()
    }

    /// Turns a reader into the writer.
    pub fn begin_write(&mut self) -> Result<()> {
        if self.changes.is_none() {
            self.pager.begin_write(self.snapshot, false, self.patience)?;
            self.changes = Some(Changes::default());
        }
        Ok(())
    }

    /// The same, but for a transaction that has read nothing yet. It moves on
    /// to the newest snapshot.
    pub fn begin_write_afresh(&mut self) -> Result<()> {
        if self.changes.is_none() {
            let snapshot = self.pager.begin_write(self.snapshot, true, self.patience)?;
            self.changes = Some(Changes::default());
            if snapshot != self.snapshot {
                self.snapshot = snapshot;
                self.stored = Meta::read(&self.pager.read(0, snapshot)?.0)?;
                self.meta = self.stored;
            }
        }
        Ok(())
    }

    pub fn read(&self, id: PageId) -> Result<Arc<Page>> {
        if id >= self.meta.page_count {
            fail!(Corrupt, "page {id} is past the end of the database");
        }
        let own = self.changes.as_ref().and_then(|c| c.pages.get(&id));
        let (page, hit) = match own {
            Some(page) => (page.clone(), true),
            None => self.pager.read(id, self.snapshot)?,
        };
        let counter = if hit { &self.hits } else { &self.misses };
        counter.set(counter.get() + 1);
        if let Some(trail) = &mut *self.trail.borrow_mut() {
            trail.push((id, hit));
        }
        Ok(page)
    }

    fn changes(&mut self) -> Result<&mut Changes> {
        match &mut self.changes {
            Some(changes) => Ok(changes),
            None => fail!(Transaction, "this transaction only reads"),
        }
    }

    /// A page to change. The first change copies it.
    pub fn write(&mut self, id: PageId) -> Result<&mut Page> {
        let known = self.changes()?.pages.contains_key(&id);
        let loaded = if known { None } else { Some(self.pager.read(id, self.snapshot)?.0) };
        let changes = self.changes()?;
        if let Some(savepoint) = changes.savepoints.last_mut() {
            let pages = &changes.pages;
            savepoint.before.entry(id).or_insert_with(|| pages.get(&id).cloned());
        }
        if let Some(page) = loaded {
            changes.pages.insert(id, page);
        }
        Ok(Arc::make_mut(changes.pages.get_mut(&id).expect("the page was just added")))
    }

    fn put(&mut self, id: PageId, page: Page) -> Result<()> {
        let changes = self.changes()?;
        let old = changes.pages.insert(id, Arc::new(page));
        if let Some(savepoint) = changes.savepoints.last_mut() {
            savepoint.before.entry(id).or_insert(old);
        }
        Ok(())
    }

    /// A new page, from the free list if it has one.
    pub fn allocate(&mut self, kind: PageKind) -> Result<PageId> {
        self.changes()?;
        self.places.clear();
        let id = if self.meta.free_list != 0 {
            let id = self.meta.free_list;
            let page = self.read(id)?;
            if page.kind()? != PageKind::Free {
                fail!(Corrupt, "page {id} is in use but listed as free");
            }
            self.meta.free_list = page.link();
            self.meta.free_count = self.meta.free_count.saturating_sub(1);
            id
        } else {
            let id = self.meta.page_count;
            if id == u32::MAX {
                fail!(Io, "the database is full");
            }
            self.meta.page_count += 1;
            id
        };
        self.put(id, Page::new(kind))?;
        Ok(id)
    }

    pub fn place_in(&self, root: PageId) -> Option<(PageId, bool)> {
        self.places.get(&root).copied()
    }

    pub fn remember_place(&mut self, root: PageId, leaf: PageId, is_last: bool) {
        self.places.insert(root, (leaf, is_last));
    }

    pub fn free(&mut self, id: PageId) -> Result<()> {
        let mut page = Page::new(PageKind::Free);
        page.set_link(self.meta.free_list);
        self.places.clear();
        self.put(id, page)?;
        self.meta.free_list = id;
        self.meta.free_count = self.meta.free_count.saturating_add(1);
        Ok(())
    }

    /// Gives up all pages from this one on, and the list of free ones. Nothing
    /// may refer to any of them.
    pub fn shrink(&mut self, page_count: u32) {
        self.places.clear();
        self.meta.page_count = page_count;
        self.meta.free_list = 0;
        self.meta.free_count = 0;
    }

    /// Marks a moment to go back to. Savepoints nest.
    pub fn savepoint(&mut self) -> Result<()> {
        let meta = self.meta;
        self.changes()?.savepoints.push(Savepoint { meta, before: FastMap::default() });
        Ok(())
    }

    /// Forgets the newest savepoint and keeps the changes made since.
    pub fn release(&mut self) {
        let Some(changes) = &mut self.changes else { return };
        let Some(newest) = changes.savepoints.pop() else { return };
        if let Some(outer) = changes.savepoints.last_mut() {
            for (id, before) in newest.before {
                outer.before.entry(id).or_insert(before);
            }
        }
    }

    /// Undoes everything since the newest savepoint, and forgets it.
    pub fn rollback_to_savepoint(&mut self) {
        self.places.clear();
        let Some(changes) = &mut self.changes else { return };
        let Some(newest) = changes.savepoints.pop() else { return };
        for (id, before) in newest.before {
            match before {
                Some(page) => changes.pages.insert(id, page),
                None => changes.pages.remove(&id),
            };
        }
        self.meta = newest.meta;
    }

    /// Writes the changes to the log. Dropping a transaction instead of
    /// committing it leaves no trace.
    pub fn commit(mut self) -> Result<Option<u64>> {
        let Some(changes) = &mut self.changes else { return Ok(None) };
        if changes.pages.is_empty() {
            return Ok(None);
        }
        let mut pages: Vec<_> = std::mem::take(&mut changes.pages).into_iter().collect();
        changes.savepoints.clear();
        pages.retain(|(id, _)| *id < self.meta.page_count);
        if self.meta != self.stored || pages.is_empty() {
            pages.push((0, Arc::new(self.meta.write())));
        }
        pages.sort_unstable_by_key(|(id, _)| *id);
        for (id, page) in &mut pages {
            Arc::make_mut(page).seal(*id);
        }
        // From here on another one may write.
        self.changes = None;
        let commit = self.pager.commit(&pages)?;
        let pager = self.pager.clone();
        drop(self);
        pager.settle(commit)?;
        // The commit is safe already. If this fails, the pager refuses further
        // work, so the next transaction reports it.
        let _ = pager.maybe_checkpoint();
        Ok(Some(commit))
    }

    /// Waits until the commit that this transaction sees is safe, so that
    /// nobody acts on something that a loss of power could take back.
    pub fn settle(&self) -> Result<()> {
        self.pager.settle(self.snapshot)
    }

    /// Pages read so far: found in memory, and fetched from a file.
    pub fn page_reads(&self) -> (u64, u64) {
        (self.hits.get(), self.misses.get())
    }

    pub fn watch(&self, on: bool) {
        *self.trail.borrow_mut() = on.then(Vec::new);
    }

    /// The pages read since the last call, while watching.
    pub fn take_trail(&self) -> Vec<(PageId, bool)> {
        self.trail.borrow_mut().as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub fn changed_pages(&self) -> usize {
        self.changes.as_ref().map_or(0, |c| c.pages.len())
    }

    pub fn is_cached(&self, id: PageId) -> bool {
        self.changes.as_ref().is_some_and(|c| c.pages.contains_key(&id))
            || self.pager.is_cached(id, self.snapshot)
    }
}

impl Drop for Txn {
    fn drop(&mut self) {
        self.pager.end(self.snapshot, self.changes.is_some());
    }
}
