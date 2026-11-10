//! Bounded, reusable resident record metadata. Slots never move logically when
//! backing capacity grows, and every reuse changes the opaque handle generation.

use super::TxRecordHandle;
use crate::prelude::*;
use alloc::vec::Vec;
use core::mem::size_of;

#[derive(Debug)]
struct Cell<T> {
    generation: u32,
    next_free: Option<usize>,
    value: Option<T>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Usage {
    pub cells: usize,
    pub occupied: usize,
    pub free: usize,
    pub disabled: usize,
    pub capacity: usize,
    pub bytes: usize,
}

#[derive(Debug)]
pub(super) struct RecordCells<T> {
    cells: Vec<Cell<T>>,
    limit: usize,
    free: Option<usize>,
    occupied: usize,
    disabled: usize,
    first_generation: u32,
    highest_generation: u32,
}

impl<T> RecordCells<T> {
    pub fn new(max_cells: usize, max_bytes: usize, first_generation: u32) -> Result<Self> {
        ensure!(
            max_cells <= u32::MAX as usize,
            "record cell limit exceeds handle index space"
        );
        ensure!(
            first_generation != 0,
            "record cell generation cannot be zero"
        );
        Ok(Self {
            cells: Vec::new(),
            limit: max_cells.min(max_bytes / size_of::<Cell<T>>()),
            free: None,
            occupied: 0,
            disabled: 0,
            first_generation,
            highest_generation: first_generation,
        })
    }

    pub fn usage(&self) -> Usage {
        Usage {
            cells: self.cells.len(),
            occupied: self.occupied,
            free: self.cells.len() - self.occupied - self.disabled,
            disabled: self.disabled,
            capacity: self.cells.capacity(),
            bytes: self.cells.capacity() * size_of::<Cell<T>>(),
        }
    }

    pub fn next_generation_floor(&self) -> Result<u32> {
        self.highest_generation
            .checked_add(1)
            .context("record cell generation exhausted")
    }

    fn growth_capacity(&self) -> Result<usize> {
        if self.free.is_some() {
            return Ok(self.cells.capacity());
        }
        // Do not evade generation exhaustion by appending replacement cells.
        ensure!(
            self.disabled == 0,
            "record cell generations exhausted; no replacement growth"
        );
        ensure!(
            self.cells.len() < self.limit,
            "object heap record cell limit reached"
        );
        if self.cells.len() < self.cells.capacity() {
            return Ok(self.cells.capacity());
        }
        Ok(self
            .cells
            .capacity()
            .saturating_mul(2)
            .max(16)
            .min(self.limit))
    }

    /// Additional temporary backing required to grow metadata. The owner must
    /// reserve this amount against its transient budget before calling prepare.
    pub fn prepare_bytes(&self) -> Result<usize> {
        let capacity = self.growth_capacity()?;
        Ok(if capacity > self.cells.capacity() {
            capacity * size_of::<Cell<T>>()
        } else {
            0
        })
    }

    /// Reserve metadata before allocating/decoding a record payload. A temporary
    /// vector lets us reject allocator excess without changing existing cells.
    /// The old vector and candidate coexist only within the owner's reservation.
    pub fn prepare(&mut self) -> Result<()> {
        let capacity = self.growth_capacity()?;
        if capacity == self.cells.capacity() {
            return Ok(());
        }
        let mut replacement = Vec::new();
        replacement.try_reserve_exact(capacity)?;
        ensure!(
            replacement.capacity() <= capacity,
            "record cell allocator exceeded reserved capacity"
        );
        replacement.append(&mut self.cells);
        self.cells = replacement;
        Ok(())
    }

    /// No allocation or fallible work remains after a successful prepare, until
    /// another insert consumes that preparation. Payload failures consume no cell.
    pub fn insert_prepared(&mut self, value: T) -> TxRecordHandle {
        let index = if let Some(index) = self.free {
            let cell = &mut self.cells[index];
            debug_assert!(cell.value.is_none());
            self.free = cell.next_free.take();
            cell.value = Some(value);
            index
        } else {
            assert!(self.cells.len() < self.cells.capacity() && self.cells.len() < self.limit);
            let index = self.cells.len();
            self.cells.push(Cell {
                generation: self.first_generation,
                next_free: None,
                value: Some(value),
            });
            index
        };
        self.occupied += 1;
        handle(index, self.cells[index].generation)
    }

    pub fn get(&self, record: TxRecordHandle) -> Option<&T> {
        let (index, generation) = parts(record)?;
        let cell = self.cells.get(index)?;
        (cell.generation == generation)
            .then_some(cell.value.as_ref())
            .flatten()
    }

    #[cfg(any(test, feature = "transaction-gc-offset-moving"))]
    pub fn get_mut(&mut self, record: TxRecordHandle) -> Option<&mut T> {
        let (index, generation) = parts(record)?;
        let cell = self.cells.get_mut(index)?;
        (cell.generation == generation)
            .then_some(cell.value.as_mut())
            .flatten()
    }

    pub fn remove(&mut self, record: TxRecordHandle) -> Option<T> {
        let (index, generation) = parts(record)?;
        let cell = self.cells.get_mut(index)?;
        if cell.generation != generation {
            return None;
        }
        let value = cell.value.take()?;
        self.occupied -= 1;
        match cell.generation.checked_add(1) {
            Some(next) => {
                cell.generation = next;
                self.highest_generation = self.highest_generation.max(next);
                cell.next_free = self.free;
                self.free = Some(index);
            }
            None => self.disabled += 1,
        }
        Some(value)
    }

    /// Includes free and exhausted holes: caller work is bounded by cell count,
    /// rather than historical number of allocated records or numeric object IDs.
    pub fn candidate(&self, index: usize) -> Option<Option<(TxRecordHandle, &T)>> {
        self.cells.get(index).map(|cell| {
            cell.value
                .as_ref()
                .map(|value| (handle(index, cell.generation), value))
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = (TxRecordHandle, &T)> {
        self.cells.iter().enumerate().filter_map(|(index, cell)| {
            cell.value
                .as_ref()
                .map(|value| (handle(index, cell.generation), value))
        })
    }
}

fn handle(index: usize, generation: u32) -> TxRecordHandle {
    TxRecordHandle((u64::from(generation) << 32) | (index as u64 + 1))
}

fn parts(handle: TxRecordHandle) -> Option<(usize, u32)> {
    let index = (handle.0 as u32).checked_sub(1)? as usize;
    let generation = (handle.0 >> 32) as u32;
    (generation != 0).then_some((index, generation))
}

#[cfg(test)]
#[path = "cells/tests.rs"]
mod tests;
