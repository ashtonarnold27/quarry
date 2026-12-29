//! The pager: versions of pages, the cache, commits and checkpoints.
//!
//! Pages are shared and never changed in place. A transaction reads the
//! database as of one commit, and a commit adds new versions beside the old
//! ones, so readers and the writer never wait for each other.
//!
//! A commit takes two steps. First its pages join the log, and the next writer
//! can start on top of them. Then the log is synced, and one sync serves all
//! commits that joined before it began. Nobody hears of a commit before it is
//! synced: not the one who made it, and no reader who saw it.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::error::{Result, fail};
use crate::storage::btree::check_format;
use crate::storage::file::Storage;
use crate::storage::page::{PAGE_SIZE, Page, PageId};
use crate::storage::txn::Meta;
use crate::storage::wal::{Recovery, Wal};
use crate::util::FastMap;

#[derive(Clone, Copy, Debug)]
pub struct PagerOptions {
    /// Pages kept in memory.
    pub cache_pages: usize,
    /// Sync at every commit. Without it a loss of power can undo the newest
    /// commits, but never damages the database.
    pub sync: bool,
    /// Checkpoint once the log has this many frames. Zero means never.
    pub checkpoint_frames: u64,
}

impl Default for PagerOptions {
    fn default() -> Self {
        Self { cache_pages: 16_384, sync: true, checkpoint_frames: 2000 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PagerStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub commits: u64,
    pub checkpoints: u64,
    pub pages_logged: u64,
}

pub struct Pager {
    inner: Mutex<Inner>,
    /// Syncs the log while others use it.
    log: Mutex<Box<dyn Storage>>,
    /// Someone may write now.
    free: Condvar,
    /// A sync has ended.
    synced: Condvar,
}

struct Inner {
    database: Box<dyn Storage>,
    wal: Wal,
    cache: Cache,
    /// The number of the newest commit.
    commit: u64,
    /// The newest commit that would survive a loss of power.
    durable: u64,
    /// Someone is syncing the log.
    syncing: bool,
    /// How many transactions read as of each commit.
    readers: BTreeMap<u64, usize>,
    writing: bool,
    /// Set when a sync failed. The state of the disk is then unknown, and
    /// trying again could report success for data that was lost.
    failed: bool,
    options: PagerOptions,
    stats: PagerStats,
}

impl Pager {
    pub fn open(
        database: Box<dyn Storage>,
        wal: Box<dyn Storage>,
        options: PagerOptions,
    ) -> Result<(Self, Recovery)> {
        let (wal, recovery) = Wal::open(wal)?;
        let log = Mutex::new(wal.share()?);
        let inner = Inner {
            database,
            wal,
            cache: Cache::new(options.cache_pages),
            commit: recovery.commits,
            durable: recovery.commits,
            syncing: false,
            readers: BTreeMap::new(),
            writing: false,
            failed: false,
            options,
            stats: PagerStats::default(),
        };
        let inner = Mutex::new(inner);
        Ok((Self { inner, log, free: Condvar::new(), synced: Condvar::new() }, recovery))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("no panic while locked")
    }

    /// True for a database that has never had a commit.
    pub fn is_blank(&self) -> Result<bool> {
        let mut inner = self.lock();
        Ok(inner.wal.frames() == 0 && inner.database.is_empty()?)
    }

    /// More pages than this cannot be in the files.
    pub fn most_pages(&self) -> Result<u64> {
        let mut inner = self.lock();
        Ok(inner.database.len()?.div_ceil(PAGE_SIZE as u64) + inner.wal.frames())
    }

    pub fn begin(&self) -> Result<u64> {
        let mut inner = self.lock();
        if inner.failed {
            fail!(Io, "an earlier write failed; open the database again to recover");
        }
        let commit = inner.commit;
        *inner.readers.entry(commit).or_default() += 1;
        Ok(commit)
    }

    pub fn end(&self, snapshot: u64, writer: bool) {
        let mut inner = self.lock();
        inner.leave(snapshot);
        if writer {
            inner.writing = false;
            self.free.notify_one();
        }
    }

    /// Takes the only permit to write. Gives the snapshot to go on with.
    ///
    /// A transaction that has read an old snapshot may not write, because its
    /// changes could rest on data that is no longer there. This makes every
    /// history serializable: as if transactions had run one after another. One
    /// that has read nothing is `flexible`, and moves on to the newest.
    ///
    /// Waits for another writer only as long as `patience` says.
    pub fn begin_write(&self, snapshot: u64, flexible: bool, patience: Duration) -> Result<u64> {
        let mut inner = self.lock();
        // A browser has no clock to ask here, and no patience either.
        let end = (!patience.is_zero()).then(|| Instant::now() + patience);
        while inner.writing && (flexible || inner.commit == snapshot) {
            let left = end.map_or(Duration::ZERO, |end| end - Instant::now().min(end));
            if left.is_zero() {
                fail!(Busy, "another connection is writing");
            }
            inner = self.free.wait_timeout(inner, left).expect("no panic while locked").0;
        }
        let commit = inner.commit;
        if commit != snapshot {
            if !flexible {
                // This one was perhaps told that it may write. Tell another.
                self.free.notify_one();
                fail!(Conflict, "another transaction committed since this one began; run it again");
            }
            inner.leave(snapshot);
            *inner.readers.entry(commit).or_default() += 1;
        }
        inner.writing = true;
        Ok(commit)
    }

    /// Reads a page as of a snapshot, and says whether it was in the cache.
    pub fn read(&self, id: PageId, snapshot: u64) -> Result<(Arc<Page>, bool)> {
        self.lock().read(id, snapshot)
    }

    /// Makes changed pages the newest version, all or none, and lets the next
    /// one write. The commit is not safe before [`Pager::settle`].
    pub fn commit(&self, pages: &[(PageId, Arc<Page>)]) -> Result<u64> {
        let mut inner = self.lock();
        let result = inner.commit(pages);
        inner.writing = false;
        drop(inner);
        self.free.notify_one();
        result
    }

    /// Waits until a commit and all before it would survive a loss of power.
    pub fn settle(&self, commit: u64) -> Result<()> {
        let mut inner = self.lock();
        while inner.durable < commit {
            if inner.failed {
                fail!(Io, "an earlier write failed; open the database again to recover");
            }
            if inner.syncing {
                inner = self.synced.wait(inner).expect("no panic while locked");
                continue;
            }
            // Everything that is in the log by now is safe after this sync.
            let newest = inner.commit;
            inner.syncing = true;
            drop(inner);
            let result = self.log.lock().expect("no panic while locked").sync();
            inner = self.lock();
            inner.syncing = false;
            inner.failed |= result.is_err();
            self.synced.notify_all();
            result?;
            inner.durable = inner.durable.max(newest);
        }
        Ok(())
    }

    /// Checkpoints if the log has grown long and nobody reads an old snapshot.
    pub fn maybe_checkpoint(&self) -> Result<()> {
        let mut inner = self.lock();
        let limit = inner.options.checkpoint_frames;
        if limit > 0 && inner.wal.frames() >= limit && !inner.failed {
            inner.checkpoint()?;
        }
        Ok(())
    }

    /// Moves the log into the database file. Gives the number of pages moved,
    /// or none if a transaction is in the way.
    pub fn checkpoint(&self) -> Result<Option<usize>> {
        self.lock().checkpoint()
    }

    pub fn stats(&self) -> PagerStats {
        self.lock().stats
    }

    pub fn wal_frames(&self) -> u64 {
        self.lock().wal.frames()
    }

    pub fn list_wal(&self, from: u64) -> Result<Vec<(PageId, u32, bool)>> {
        self.lock().wal.list(from)
    }

    /// Which pages are in the cache in the version that a snapshot sees.
    pub fn is_cached(&self, id: PageId, snapshot: u64) -> bool {
        let inner = self.lock();
        let commit = inner.wal.find(id, snapshot).map_or(0, |v| v.commit);
        inner.cache.slot_of.contains_key(&(id, commit))
    }

    /// Forgets every cached page, to measure a cold start.
    pub fn drop_cache(&self) {
        let mut inner = self.lock();
        inner.cache = Cache::new(inner.options.cache_pages);
    }
}

impl Inner {
    /// One reader less.
    fn leave(&mut self, snapshot: u64) {
        if let Some(count) = self.readers.get_mut(&snapshot) {
            *count -= 1;
            if *count == 0 {
                self.readers.remove(&snapshot);
            }
        }
    }

    fn read(&mut self, id: PageId, snapshot: u64) -> Result<(Arc<Page>, bool)> {
        let version = self.wal.find(id, snapshot);
        let key = (id, version.map_or(0, |v| v.commit));
        if let Some(page) = self.cache.get(key) {
            self.stats.hits += 1;
            return Ok((page, true));
        }
        self.stats.misses += 1;
        let page = match version {
            Some(version) => self.wal.read(version)?,
            None => {
                let mut bytes = [0; PAGE_SIZE];
                let offset = u64::from(id) * PAGE_SIZE as u64;
                if self.database.read_at(offset, &mut bytes)? < PAGE_SIZE {
                    fail!(Corrupt, "page {id} is past the end of the file");
                }
                Page::from_bytes(bytes)
            }
        };
        if !page.is_sealed(id) {
            if id == 0 {
                // It may be another program's file, or from another version.
                Meta::read(&page)?;
            }
            fail!(Corrupt, "page {id} does not match its checksum");
        }
        check_format(&page)?;
        let page = Arc::new(page);
        self.stats.evictions += u64::from(self.cache.insert(key, page.clone()));
        Ok((page, false))
    }

    fn checkpoint(&mut self) -> Result<Option<usize>> {
        let stale_reader = self.readers.keys().next().is_some_and(|&s| s < self.commit);
        if stale_reader || self.failed {
            return Ok(None);
        }
        let pages = self.wal.newest();
        if pages.is_empty() {
            return Ok(Some(0));
        }
        let outcome = self.move_log(&pages);
        // The log still has everything until it restarts, so a failure here
        // loses nothing, but this process can no longer tell what is on disk.
        self.failed = outcome.is_err();
        outcome?;
        self.cache.settle(&pages.iter().map(|(id, v)| (*id, v.commit)).collect());
        self.stats.checkpoints += 1;
        Ok(Some(pages.len()))
    }

    fn commit(&mut self, pages: &[(PageId, Arc<Page>)]) -> Result<u64> {
        if self.failed {
            fail!(Io, "an earlier write failed; open the database again to recover");
        }
        let commit = self.commit + 1;
        let list: Vec<_> = pages.iter().map(|(id, page)| (*id, &**page)).collect();
        if let Err(error) = self.wal.append(commit, &list) {
            self.failed = true;
            return Err(error);
        }
        self.commit = commit;
        if !self.options.sync {
            self.durable = commit;
        }
        self.stats.commits += 1;
        self.stats.pages_logged += pages.len() as u64;
        for (id, page) in pages {
            self.stats.evictions += u64::from(self.cache.insert((*id, commit), page.clone()));
        }
        Ok(commit)
    }

    fn move_log(&mut self, pages: &[(PageId, crate::storage::wal::Version)]) -> Result<()> {
        // The log must be safe before the only other copy is overwritten.
        self.wal.sync()?;
        self.durable = self.commit;
        // Page 0 says how long the database is, and is here if that changed.
        // Pages after the end may be left over from before a VACUUM.
        let mut count = u32::MAX;
        for (id, version) in pages {
            let page = match self.cache.get((*id, version.commit)) {
                Some(page) => page,
                None => Arc::new(self.wal.read(*version)?),
            };
            if *id == 0 {
                count = Meta::read(&page)?.page_count;
            } else if *id >= count {
                break;
            }
            self.database.write_at(u64::from(*id) * PAGE_SIZE as u64, page.bytes())?;
        }
        let length = u64::from(count) * PAGE_SIZE as u64;
        if self.database.len()? > length {
            self.database.truncate(length)?;
        }
        self.database.sync()?;
        self.wal.restart(self.commit)
    }
}

/// A page and the commit that wrote it, or 0 for the one in the database file.
type Key = (PageId, u64);

/// A fixed number of pages, replaced by the clock algorithm.
///
/// Each use sets a page's flag. To make room, a hand sweeps round the slots,
/// clears flags and takes the first page whose flag is already clear. This
/// comes close to least-recently-used without any list to maintain on a hit.
struct Cache {
    slots: Vec<Slot>,
    slot_of: FastMap<Key, usize>,
    capacity: usize,
    hand: usize,
}

struct Slot {
    key: Key,
    page: Arc<Page>,
    used: bool,
}

impl Cache {
    fn new(capacity: usize) -> Self {
        let capacity = capacity.max(8);
        Self { slots: Vec::new(), slot_of: FastMap::default(), capacity, hand: 0 }
    }

    fn get(&mut self, key: Key) -> Option<Arc<Page>> {
        let slot = &mut self.slots[*self.slot_of.get(&key)?];
        slot.used = true;
        Some(slot.page.clone())
    }

    /// Adds a page. Says whether another one had to leave.
    fn insert(&mut self, key: Key, page: Arc<Page>) -> bool {
        let slot = Slot { key, page, used: false };
        if let Some(&at) = self.slot_of.get(&key) {
            self.slots[at] = slot;
            return false;
        }
        if self.slots.len() < self.capacity {
            self.slot_of.insert(key, self.slots.len());
            self.slots.push(slot);
            return false;
        }
        while std::mem::take(&mut self.slots[self.hand].used) {
            self.hand = (self.hand + 1) % self.capacity;
        }
        self.slot_of.remove(&self.slots[self.hand].key);
        self.slot_of.insert(key, self.hand);
        self.slots[self.hand] = slot;
        self.hand = (self.hand + 1) % self.capacity;
        true
    }

    /// After a checkpoint the newest version of each moved page is the one in
    /// the database file, and all others are gone.
    fn settle(&mut self, moved: &FastMap<PageId, u64>) {
        let slots = std::mem::take(&mut self.slots);
        self.slot_of.clear();
        self.hand = 0;
        for mut slot in slots {
            match moved.get(&slot.key.0) {
                Some(&commit) if commit == slot.key.1 => slot.key.1 = 0,
                Some(_) => continue,
                None => {}
            }
            self.slot_of.insert(slot.key, self.slots.len());
            self.slots.push(slot);
        }
    }
}
