//! Everything below SQL: files, pages, the write-ahead log and B+trees.
//!
//! The layers, from the bottom up:
//!
//! 1. [`file`]: bytes at an offset, on a disk, in memory or on a simulated
//!    disk that loses power.
//! 2. [`page`]: a 4 KB block with a checksum and slots for cells.
//! 3. [`pager`]: finds the version of a page that a transaction may see, in
//!    the cache, in the log or in the database file, and commits new versions.
//! 4. [`txn`]: one transaction's view of all pages, with its own changes.
//! 5. [`btree`]: sorted keys and values on top of pages.

pub mod btree;
pub mod checksum;
pub mod file;
pub mod page;
pub mod pager;
pub mod txn;
pub mod wal;
