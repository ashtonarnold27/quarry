//! Where bytes live.
//!
//! The engine writes through the [`Storage`] trait only, so the same code runs
//! on a disk, in a browser's memory, and on [`SimDisk`], which loses power on
//! demand to prove that recovery works.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::error::{Result, err, fail};
use crate::util::Rng;

pub trait Storage: Send {
    /// Fills `buf` from `offset`. Gives fewer bytes at the end of the file.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize>;
    /// Writes, growing the file with zeros if `offset` is past its end.
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()>;
    /// Returns once everything written so far would survive a loss of power.
    fn sync(&mut self) -> Result<()>;
    fn len(&mut self) -> Result<u64>;
    fn truncate(&mut self, len: u64) -> Result<()>;
    /// Another handle on the same file, so that one thread can sync it while
    /// others go on.
    fn share(&self) -> Result<Box<dyn Storage>>;

    fn is_empty(&mut self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

/// A file of the operating system, locked against other processes.
pub struct DiskFile(File);

impl DiskFile {
    pub fn open(path: &Path) -> Result<Self> {
        let file =
            OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                fail!(Busy, "{} is open in another process", path.display())
            }
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

impl Storage for DiskFile {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.0.seek(SeekFrom::Start(offset))?;
        let mut done = 0;
        while done < buf.len() {
            match self.0.read(&mut buf[done..]) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(done)
    }

    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.0.seek(SeekFrom::Start(offset))?;
        Ok(self.0.write_all(bytes)?)
    }

    fn sync(&mut self) -> Result<()> {
        Ok(self.0.sync_data()?)
    }

    fn len(&mut self) -> Result<u64> {
        Ok(self.0.metadata()?.len())
    }

    fn truncate(&mut self, len: u64) -> Result<()> {
        Ok(self.0.set_len(len)?)
    }

    fn share(&self) -> Result<Box<dyn Storage>> {
        Ok(Box::new(Self(self.0.try_clone()?)))
    }
}

/// A file in memory. Clones share the same bytes.
#[derive(Clone, Default)]
pub struct MemoryFile(Arc<Mutex<Vec<u8>>>);

impl MemoryFile {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(bytes)))
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.0.lock().expect("no panic while locked").clone()
    }
}

fn read_bytes(bytes: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let start = (offset as usize).min(bytes.len());
    let count = buf.len().min(bytes.len() - start);
    buf[..count].copy_from_slice(&bytes[start..start + count]);
    count
}

fn write_bytes(bytes: &mut Vec<u8>, offset: u64, new: &[u8]) {
    let end = offset as usize + new.len();
    if bytes.len() < end {
        bytes.resize(end, 0);
    }
    bytes[offset as usize..end].copy_from_slice(new);
}

impl Storage for MemoryFile {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        Ok(read_bytes(&self.0.lock().expect("no panic while locked"), offset, buf))
    }

    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        write_bytes(&mut self.0.lock().expect("no panic while locked"), offset, bytes);
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        Ok(())
    }

    fn len(&mut self) -> Result<u64> {
        Ok(self.0.lock().expect("no panic while locked").len() as u64)
    }

    fn truncate(&mut self, len: u64) -> Result<()> {
        self.0.lock().expect("no panic while locked").resize(len as usize, 0);
        Ok(())
    }

    fn share(&self) -> Result<Box<dyn Storage>> {
        Ok(Box::new(self.clone()))
    }
}

/// The unit that a real disk writes whole or not at all.
const SECTOR: usize = 512;

/// A disk with two files that can lose power.
///
/// Real disks keep recent writes in memory until a sync, and may store them in
/// any order. After [`SimDisk::crash`], each write since the last sync has
/// survived whole, survived in part or vanished, as the seed decides. Clones
/// share the same disk.
#[derive(Clone, Default)]
pub struct SimDisk(Arc<Mutex<SimState>>);

#[derive(Default)]
struct SimState {
    files: [SimFile; 2],
    operations: u64,
    power_until: Option<u64>,
}

#[derive(Default)]
struct SimFile {
    /// What would certainly survive.
    durable: Vec<u8>,
    /// What the engine sees.
    current: Vec<u8>,
    unsynced: Vec<Change>,
}

enum Change {
    Write(u64, Vec<u8>),
    Truncate(u64),
}

impl SimDisk {
    pub fn new(database: Vec<u8>, wal: Vec<u8>) -> Self {
        let file = |bytes: Vec<u8>| SimFile {
            durable: bytes.clone(),
            current: bytes,
            unsynced: Vec::new(),
        };
        let files = [file(database), file(wal)];
        Self(Arc::new(Mutex::new(SimState { files, ..SimState::default() })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SimState> {
        self.0.lock().expect("no panic while locked")
    }

    /// The database file and the log, to open a database on.
    pub fn files(&self) -> (Box<dyn Storage>, Box<dyn Storage>) {
        (Box::new(SimHandle(self.clone(), 0)), Box::new(SimHandle(self.clone(), 1)))
    }

    /// How many writes, truncations and syncs were asked for.
    pub fn operations(&self) -> u64 {
        self.state().operations
    }

    /// Cuts the power during the operation after the next `operations`. That
    /// operation and all later ones fail.
    pub fn cut_power_after(&self, operations: u64) {
        let mut state = self.state();
        state.power_until = Some(state.operations + operations);
    }

    /// Bytes that are written but not yet safe.
    pub fn unsynced_bytes(&self) -> usize {
        let state = self.state();
        let changes = state.files.iter().flat_map(|f| &f.unsynced);
        changes.map(|c| if let Change::Write(_, b) = c { b.len() } else { 0 }).sum()
    }

    /// The disk as it is found when the power returns.
    #[must_use]
    pub fn crash(&self, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let state = self.state();
        let [database, wal] = &state.files;
        let mut survive = |file: &SimFile| {
            let mut bytes = file.durable.clone();
            for change in &file.unsynced {
                match change {
                    Change::Truncate(len) if rng.below(2) == 0 => bytes.resize(*len as usize, 0),
                    Change::Truncate(_) => {}
                    Change::Write(offset, new) => match rng.below(3) {
                        0 => write_bytes(&mut bytes, *offset, new),
                        1 => {
                            for (i, sector) in new.chunks(SECTOR).enumerate() {
                                if rng.below(2) == 0 {
                                    write_bytes(&mut bytes, offset + (i * SECTOR) as u64, sector);
                                }
                            }
                        }
                        _ => {}
                    },
                }
            }
            bytes
        };
        Self::new(survive(database), survive(wal))
    }
}

impl SimState {
    /// Counts an operation, and says whether the power held.
    fn operate(&mut self) -> bool {
        self.operations += 1;
        self.power_until.is_none_or(|limit| self.operations <= limit)
    }
}

struct SimHandle(SimDisk, usize);

fn dark() -> crate::error::Error {
    err!(Io, "the power is out")
}

impl Storage for SimHandle {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let state = self.0.state();
        if state.power_until.is_some_and(|limit| state.operations > limit) {
            return Err(dark());
        }
        Ok(read_bytes(&state.files[self.1].current, offset, buf))
    }

    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        let mut state = self.0.state();
        let before = state.power_until.is_none_or(|limit| state.operations <= limit);
        let powered = state.operate();
        let file = &mut state.files[self.1];
        if before {
            // The write during which the power fails may still reach the disk.
            file.unsynced.push(Change::Write(offset, bytes.to_vec()));
            write_bytes(&mut file.current, offset, bytes);
        }
        if powered { Ok(()) } else { Err(dark()) }
    }

    fn sync(&mut self) -> Result<()> {
        let mut state = self.0.state();
        if !state.operate() {
            return Err(dark());
        }
        let file = &mut state.files[self.1];
        file.durable.clone_from(&file.current);
        file.unsynced.clear();
        Ok(())
    }

    fn len(&mut self) -> Result<u64> {
        Ok(self.0.state().files[self.1].current.len() as u64)
    }

    fn truncate(&mut self, len: u64) -> Result<()> {
        let mut state = self.0.state();
        if !state.operate() {
            return Err(dark());
        }
        let file = &mut state.files[self.1];
        file.unsynced.push(Change::Truncate(len));
        file.current.resize(len as usize, 0);
        Ok(())
    }

    fn share(&self) -> Result<Box<dyn Storage>> {
        Ok(Box::new(Self(self.0.clone(), self.1)))
    }
}
