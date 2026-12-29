//! The write-ahead log.
//!
//! A commit never touches the database file. It appends the new version of
//! every changed page to the log and syncs once. The last frame of a commit
//! carries a mark, and a transaction counts as committed only if its mark is
//! in the log. A checkpoint later copies the newest version of each page into
//! the database file and starts the log again.
//!
//! ```text
//! log    = header frame*
//! header = magic(8) version(4) page size(4) salt(8) checksum(4) zeros(4)
//! frame  = page id(4) mark(4) salt(8) commit(4) checksum(4) page(4096)
//! ```
//!
//! Each frame's checksum continues from the one before it, so frames are valid
//! only as an unbroken chain from the header. Recovery follows the chain and
//! stops where it breaks. The salt changes with every restart of the log, so
//! frames left over from an earlier round never join the chain. They stay in
//! the file, since writing over them is much faster than making a file grow:
//! its length does not have to be synced as well.

use crate::error::{Result, fail};
use crate::storage::checksum::checksum;
use crate::storage::file::Storage;
use crate::storage::page::{PAGE_SIZE, Page, PageId};
use crate::util::{FastMap, mix};

const MAGIC: &[u8; 8] = b"QUARRYWL";
const VERSION: u32 = 2;
const HEADER: usize = 32;
pub const FRAME_HEADER: usize = 24;
pub const FRAME: usize = FRAME_HEADER + PAGE_SIZE;
/// A longer log gives its space back when it starts again.
const KEEP: u64 = 4000 * FRAME as u64;

/// The file grows by this much at once, for the same reason.
const STEP: usize = 64 * FRAME;

/// Where the log keeps one version of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    /// The commit that wrote it.
    pub commit: u64,
    pub frame: u64,
}

pub struct Wal {
    file: Box<dyn Storage>,
    salt: u64,
    /// The checksum that the next frame continues from.
    chain: u32,
    frames: u64,
    /// The length of the file.
    length: u64,
    /// The committed versions of each page, oldest first.
    index: FastMap<PageId, Vec<Version>>,
}

/// What recovery found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    pub commits: u64,
    pub frames: u64,
    /// Bytes after the last commit: work that was never finished.
    pub discarded: u64,
}

impl Wal {
    /// Opens the log and replays its chain of frames.
    pub fn open(mut file: Box<dyn Storage>) -> Result<(Self, Recovery)> {
        let mut header = [0; HEADER];
        let got = file.read_at(0, &mut header)?;
        let length = file.len()?;
        let version = u32::from_le_bytes(header[8..12].try_into().expect("four bytes"));
        // Zeros were never written. This must come before anything is thrown away.
        if header[..8] == *MAGIC && ![0, VERSION].contains(&version) {
            fail!(Corrupt, "the log has format {version}, and this engine reads {VERSION}");
        }
        let mut wal =
            Self { file, salt: 0, chain: 0, frames: 0, length, index: FastMap::default() };
        let found = u32::from_le_bytes(header[24..28].try_into().expect("four bytes"));
        if got < HEADER || found != checksum(0, &header[..24]) || &header[..8] != MAGIC {
            // The log is empty, or the power failed while it was starting
            // again. That happens only after a checkpoint has been synced, so
            // the database file has everything.
            wal.file.truncate(0)?;
            wal.length = 0;
            wal.restart(mix(length))?;
            return Ok((wal, Recovery { discarded: length, ..Recovery::default() }));
        }
        wal.salt = u64::from_le_bytes(header[16..24].try_into().expect("eight bytes"));
        wal.chain = found;

        let mut recovery = Recovery::default();
        let mut pending = Vec::new();
        let (mut chain, mut at) = (wal.chain, 0);
        while let Some((id, mark, next)) = wal.check_frame(at, chain)? {
            chain = next;
            pending.push((id, at));
            at += 1;
            if mark {
                recovery.commits += 1;
                wal.chain = chain;
                wal.frames = at;
                for (id, frame) in pending.drain(..) {
                    wal.remember(id, Version { commit: recovery.commits, frame });
                }
            }
        }
        recovery.frames = wal.frames;
        recovery.discarded = wal.unfinished(length)?;
        if recovery.discarded > 0 {
            wal.length = Self::offset(wal.frames);
            wal.file.truncate(wal.length)?;
            wal.file.sync()?;
        }
        Ok((wal, recovery))
    }

    /// Bytes after the last commit that were written in this round.
    fn unfinished(&mut self, length: u64) -> Result<u64> {
        let end = Self::offset(self.frames);
        let mut last = end;
        for at in (end..length).step_by(FRAME) {
            let mut salt = [0; 8];
            self.file.read_at(at + 8, &mut salt)?;
            if salt == self.salt.to_le_bytes() {
                last = length.min(at + FRAME as u64);
            }
        }
        Ok(last - end)
    }

    fn offset(frame: u64) -> u64 {
        HEADER as u64 + frame * FRAME as u64
    }

    fn remember(&mut self, id: PageId, version: Version) {
        let versions = self.index.entry(id).or_default();
        // No snapshot can fall between two versions from the same commit.
        if versions.last().is_some_and(|last| last.commit == version.commit) {
            versions.pop();
        }
        versions.push(version);
    }

    /// Reads a frame's id, mark and checksum if it continues the chain.
    fn check_frame(&mut self, frame: u64, chain: u32) -> Result<Option<(PageId, bool, u32)>> {
        let mut bytes = [0; FRAME];
        if self.file.read_at(Self::offset(frame), &mut bytes)? < FRAME {
            return Ok(None);
        }
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four"));
        let id = word(0);
        if bytes[8..16] != self.salt.to_le_bytes() {
            return Ok(None);
        }
        let page = Page::from_bytes(bytes[FRAME_HEADER..].try_into().expect("a page"));
        let next = frame_checksum(chain, &bytes[..20], &page);
        if next != word(20) || !page.is_sealed(id) {
            return Ok(None);
        }
        Ok(Some((id, word(4) != 0, next)))
    }

    /// The version of a page that a snapshot sees, or none if it must read the
    /// database file.
    pub fn find(&self, id: PageId, snapshot: u64) -> Option<Version> {
        let versions = self.index.get(&id)?;
        versions.iter().rev().find(|v| v.commit <= snapshot).copied()
    }

    pub fn read(&mut self, version: Version) -> Result<Page> {
        let mut bytes = [0; PAGE_SIZE];
        let offset = Self::offset(version.frame) + FRAME_HEADER as u64;
        if self.file.read_at(offset, &mut bytes)? < PAGE_SIZE {
            fail!(Corrupt, "the log ends inside frame {}", version.frame);
        }
        Ok(Page::from_bytes(bytes))
    }

    /// Appends one transaction. On failure the log is as it was before.
    pub fn append(&mut self, commit: u64, pages: &[(PageId, &Page)]) -> Result<()> {
        let mut bytes = Vec::with_capacity(pages.len() * FRAME);
        let mut chain = self.chain;
        for (i, (id, page)) in pages.iter().enumerate() {
            let start = bytes.len();
            let mark = u32::from(i + 1 == pages.len());
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(&mark.to_le_bytes());
            bytes.extend_from_slice(&self.salt.to_le_bytes());
            bytes.extend_from_slice(&(commit as u32).to_le_bytes());
            chain = frame_checksum(chain, &bytes[start..], page);
            bytes.extend_from_slice(&chain.to_le_bytes());
            bytes.extend_from_slice(page.bytes());
        }
        let end = Self::offset(self.frames) + bytes.len() as u64;
        if end > self.length {
            bytes.resize(bytes.len() + STEP, 0);
        }
        self.file.write_at(Self::offset(self.frames), &bytes)?;
        self.length = self.length.max(end + (bytes.len() - pages.len() * FRAME) as u64);
        self.chain = chain;
        for (id, _) in pages {
            let version = Version { commit, frame: self.frames };
            self.remember(*id, version);
            self.frames += 1;
        }
        Ok(())
    }

    /// A second handle on the file, to sync it with.
    pub fn share(&self) -> Result<Box<dyn Storage>> {
        self.file.share()
    }

    pub fn sync(&mut self) -> Result<()> {
        self.file.sync()
    }

    /// The newest version of every page in the log, by page id.
    pub fn newest(&self) -> Vec<(PageId, Version)> {
        let newest = |(id, v): (&PageId, &Vec<Version>)| Some((*id, *v.last()?));
        let mut pages: Vec<_> = self.index.iter().filter_map(newest).collect();
        pages.sort_unstable_by_key(|(id, _)| *id);
        pages
    }

    /// Empties the log. Only safe once the database file has its pages.
    pub fn restart(&mut self, entropy: u64) -> Result<()> {
        self.salt = mix(self.salt.wrapping_add(entropy | 1));
        let mut header = [0; HEADER];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
        header[16..24].copy_from_slice(&self.salt.to_le_bytes());
        self.chain = checksum(0, &header[..24]);
        header[24..28].copy_from_slice(&self.chain.to_le_bytes());
        if self.length > KEEP {
            self.file.truncate(0)?;
            self.length = 0;
        }
        self.file.write_at(0, &header)?;
        self.length = self.length.max(HEADER as u64);
        self.file.sync()?;
        self.frames = 0;
        self.index.clear();
        Ok(())
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Every frame in the log, for the inspector: page, commit, last of commit.
    pub fn list(&mut self, from: u64) -> Result<Vec<(PageId, u32, bool)>> {
        let mut frames = Vec::new();
        for frame in from..self.frames {
            let mut b = [0; FRAME_HEADER];
            self.file.read_at(Self::offset(frame), &mut b)?;
            let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().expect("four"));
            frames.push((word(0), word(16), word(4) != 0));
        }
        Ok(frames)
    }
}

/// The page's own checksum already covers its bytes.
fn frame_checksum(chain: u32, header: &[u8], page: &Page) -> u32 {
    checksum(checksum(chain, header), &page.checksum().to_le_bytes())
}
