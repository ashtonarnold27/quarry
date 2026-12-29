//! A page: 4 KB, the unit of reading, writing and caching.
//!
//! ```text
//!  0        1     2       4         6         8       12         16
//!  ┌────────┬─────┬───────┬─────────┬─────────┬───────┬──────────┬───────────────┐
//!  │ kind   │  –  │ cells │ content │ garbage │ link  │ checksum │ slots → … ← cells │
//!  └────────┴─────┴───────┴─────────┴─────────┴───────┴──────────┴───────────────┘
//! ```
//!
//! Slots are two-byte offsets that grow from the front, in key order. Cells
//! grow from the back, in any order. Removing a cell leaves garbage, which is
//! swept up when the space is needed.

use crate::error::{Result, fail};
use crate::storage::checksum::checksum;

pub type PageId = u32;

pub const PAGE_SIZE: usize = 4096;
pub const HEADER: usize = 16;
pub const USABLE: usize = PAGE_SIZE - HEADER;
const SLOT: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PageKind {
    Meta = 1,
    Internal = 2,
    Leaf = 3,
    Overflow = 4,
    Free = 5,
}

#[derive(Clone)]
pub struct Page([u8; PAGE_SIZE]);

impl Page {
    pub fn new(kind: PageKind) -> Self {
        let mut page = Self([0; PAGE_SIZE]);
        page.reset(kind);
        page
    }

    pub fn from_bytes(bytes: [u8; PAGE_SIZE]) -> Self {
        Self(bytes)
    }

    pub fn reset(&mut self, kind: PageKind) {
        self.0.fill(0);
        self.0[0] = kind as u8;
        self.set_u16(4, PAGE_SIZE as u16);
    }

    pub fn bytes(&self) -> &[u8; PAGE_SIZE] {
        &self.0
    }

    pub fn kind(&self) -> Result<PageKind> {
        Ok(match self.0[0] {
            1 => PageKind::Meta,
            2 => PageKind::Internal,
            3 => PageKind::Leaf,
            4 => PageKind::Overflow,
            5 => PageKind::Free,
            other => fail!(Corrupt, "unknown page kind {other}"),
        })
    }

    pub fn is_leaf(&self) -> bool {
        self.0[0] == PageKind::Leaf as u8
    }

    fn u16(&self, at: usize) -> usize {
        usize::from(u16::from_le_bytes([self.0[at], self.0[at + 1]]))
    }

    fn set_u16(&mut self, at: usize, value: u16) {
        self.0[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }

    fn set_u32(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// Another page: the last child of an internal page, or the next page of a
    /// chain of overflow or free pages.
    pub fn link(&self) -> PageId {
        self.u32(8)
    }

    pub fn set_link(&mut self, page: PageId) {
        self.set_u32(8, page);
    }

    /// The part after the header, for pages without cells.
    pub fn body(&self) -> &[u8] {
        &self.0[HEADER..]
    }

    pub fn body_mut(&mut self) -> &mut [u8] {
        &mut self.0[HEADER..]
    }

    /// The id is part of the checksum, so a page that was written to the wrong
    /// place is caught too.
    fn compute_checksum(&self, id: PageId) -> u32 {
        checksum(checksum(id, &self.0[..12]), &self.0[HEADER..])
    }

    pub fn checksum(&self) -> u32 {
        self.u32(12)
    }

    pub fn seal(&mut self, id: PageId) {
        self.set_u32(12, self.compute_checksum(id));
    }

    pub fn is_sealed(&self, id: PageId) -> bool {
        self.checksum() == self.compute_checksum(id)
    }

    // Cells.

    pub fn cell_count(&self) -> usize {
        self.u16(2)
    }

    pub fn cell_offset(&self, index: usize) -> usize {
        self.u16(HEADER + index * SLOT)
    }

    /// The bytes from the start of a cell to the end of the page.
    pub fn cell(&self, index: usize) -> &[u8] {
        &self.0[self.cell_offset(index).min(PAGE_SIZE)..]
    }

    pub fn cell_mut(&mut self, index: usize) -> &mut [u8] {
        let offset = self.cell_offset(index).min(PAGE_SIZE);
        &mut self.0[offset..]
    }

    pub fn is_in_tree(&self) -> bool {
        self.0[0] == PageKind::Leaf as u8 || self.0[0] == PageKind::Internal as u8
    }

    /// The number of cells, if there can be so many and each is in its place.
    pub fn checked_cell_count(&self) -> Result<usize> {
        let count = self.cell_count();
        let cells = self.content_start()..PAGE_SIZE;
        if cells.start < HEADER + count * SLOT
            || cells.start > PAGE_SIZE
            || !(0..count).all(|i| cells.contains(&self.cell_offset(i)))
        {
            fail!(Corrupt, "the cells of a page are out of place");
        }
        Ok(count)
    }

    /// Checks that the cells and the garbage between them fill their part of
    /// the page.
    pub fn check_space(&self, used: usize) -> Result<()> {
        if used + self.u16(6) != PAGE_SIZE - self.content_start() {
            fail!(Corrupt, "a page has another amount of free space than it says");
        }
        Ok(())
    }

    fn content_start(&self) -> usize {
        self.u16(4)
    }

    /// Bytes free for cells and slots, garbage included.
    pub fn free_space(&self) -> usize {
        let slots_end = HEADER + self.cell_count() * SLOT;
        self.content_start().saturating_sub(slots_end) + self.u16(6)
    }

    pub fn used_space(&self) -> usize {
        USABLE - self.free_space()
    }

    /// Bytes that a cell of this length takes, with its slot.
    pub fn space_for(cell: usize) -> usize {
        cell + SLOT
    }

    /// Adds a cell. `length_of` measures an existing cell, for when the page
    /// has to be tidied first. Gives false if there is no room.
    #[must_use]
    pub fn insert_cell(
        &mut self,
        index: usize,
        cell: &[u8],
        length_of: impl Fn(&[u8]) -> usize,
    ) -> bool {
        if self.free_space() < Self::space_for(cell.len()) {
            return false;
        }
        let count = self.cell_count();
        if self.content_start() - (HEADER + count * SLOT) < Self::space_for(cell.len()) {
            self.sweep(length_of);
        }
        let start = self.content_start() - cell.len();
        self.0[start..start + cell.len()].copy_from_slice(cell);
        let slot = HEADER + index * SLOT;
        self.0.copy_within(slot..HEADER + count * SLOT, slot + SLOT);
        self.set_u16(slot, start as u16);
        self.set_u16(4, start as u16);
        self.set_u16(2, count as u16 + 1);
        true
    }

    /// Overwrites a cell with one that is not longer. Gives false if it is.
    #[must_use]
    pub fn replace_cell(&mut self, index: usize, old_length: usize, cell: &[u8]) -> bool {
        if cell.len() > old_length {
            return false;
        }
        self.cell_mut(index)[..cell.len()].copy_from_slice(cell);
        self.set_u16(6, (self.u16(6) + old_length - cell.len()) as u16);
        true
    }

    /// Removes a cell of the given length.
    pub fn remove_cell(&mut self, index: usize, length: usize) {
        let count = self.cell_count();
        let offset = self.cell_offset(index);
        let slot = HEADER + index * SLOT;
        self.0.copy_within(slot + SLOT..HEADER + count * SLOT, slot);
        self.set_u16(2, count as u16 - 1);
        if offset == self.content_start() {
            self.set_u16(4, (offset + length) as u16);
        } else {
            self.set_u16(6, (self.u16(6) + length) as u16);
        }
    }

    /// Moves all cells to the end of the page, so that the garbage between
    /// them becomes one free block.
    fn sweep(&mut self, length_of: impl Fn(&[u8]) -> usize) {
        let old = self.clone();
        let mut end = PAGE_SIZE;
        for index in 0..self.cell_count() {
            let cell = old.cell(index);
            let length = length_of(cell);
            end -= length;
            self.0[end..end + length].copy_from_slice(&cell[..length]);
            self.set_u16(HEADER + index * SLOT, end as u16);
        }
        self.set_u16(4, end as u16);
        self.set_u16(6, 0);
    }
}
