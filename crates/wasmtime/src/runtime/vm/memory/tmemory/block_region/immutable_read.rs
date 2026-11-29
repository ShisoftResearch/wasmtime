//! Independently owned mapping generations for certified immutable payloads.
//!
//! This is an address-lifetime primitive, not a transaction/GC capability. The
//! reader supplies the latter each time it calls the unsafe bounded decoder.
//! Mutable headers and forwarding cells must never be borrowed through here.

use super::{FileBackedMapping, SendSyncPtr, StorageCoordinationKey};
use crate::prelude::*;
use core::ptr::NonNull;
use std::fs::File;
use std::sync::Arc;

#[cfg(all(test, unix))]
mod tests;

/// A separate MAP_SHARED alias, never the writer's ordinary or MAP_FIXED map.
/// Keeping this allocation alive does not prevent truncation, reuse or writes
/// through another alias: those remain the reader's admission obligations.
#[derive(Debug)]
pub(super) struct ReadOnlyMapping {
    pointer: SendSyncPtr<u8>,
    len: usize,
    key: StorageCoordinationKey,
    // Retain the authenticated inode independently of the writer and pathname.
    // In particular, do not retain the inner that caches this mapping (a cycle).
    _file: File,
}

impl ReadOnlyMapping {
    #[cfg(unix)]
    fn new(file: &File, len: usize, key: StorageCoordinationKey) -> Result<Self> {
        crate::runtime::transaction::read_cost_event!(MappingGeneration);
        ensure!(
            len <= isize::MAX as usize,
            "immutable mapping prefix exceeds Rust slice size limit"
        );
        let file = file
            .try_clone()
            .context("failed to retain immutable mapping backing")?;
        let pointer = if len == 0 {
            NonNull::dangling()
        } else {
            // SAFETY: an independent OS-owned address is requested, without
            // MAP_FIXED. No reference to the prefix or its mutable cells is
            // constructed. Only with_range may materialize an exact payload.
            let raw = unsafe {
                rustix::mm::mmap(
                    core::ptr::null_mut(),
                    len,
                    rustix::mm::ProtFlags::READ,
                    rustix::mm::MapFlags::SHARED,
                    &file,
                    0,
                )
                .context("failed to mmap immutable payload alias")?
            };
            match NonNull::new(raw.cast::<u8>()) {
                Some(pointer) => pointer,
                None => {
                    // A successful zero-address mapping cannot back NonNull.
                    // SAFETY: this is exactly the just-created mapping.
                    unsafe { rustix::mm::munmap(raw, len) }
                        .context("failed to unmap zero-address payload alias")?;
                    bail!("immutable payload alias has a null address");
                }
            }
        };
        Ok(Self {
            pointer: SendSyncPtr::new(pointer),
            len,
            key,
            _file: file,
        })
    }
}

impl Drop for ReadOnlyMapping {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.len != 0 {
            // SAFETY: this allocation is owned exclusively by this generation.
            // All bounded handles and borrowed views have finished before the
            // final Arc drops. The writer never remaps this address.
            let _ = unsafe { rustix::mm::munmap(self.pointer.as_ptr().cast(), self.len) };
        }
    }
}

/// Cold-acquired ownership of one bounded range in a stable mapping generation.
/// There is deliberately no safe byte accessor or exposed native pointer.
#[derive(Debug)]
pub(crate) struct ImmutableMappedRange {
    mapping: Arc<ReadOnlyMapping>,
    offset: usize,
    len: usize,
}

impl ImmutableMappedRange {
    pub(crate) fn backing_key(&self) -> &StorageCoordinationKey {
        &self.mapping.key
    }

    /// Physical backing offset, including after composite-source translation.
    pub(crate) fn source_offset(&self) -> usize {
        self.offset
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// No lock, allocation or reference-count operation on the warm path.
    pub(crate) fn borrow(&self) -> StableReadRange<'_> {
        StableReadRange {
            mapping: &self.mapping,
            offset: self.offset,
            len: self.len,
        }
    }

    /// Decode a bounded subrange without copying its encoded bytes.
    ///
    /// # Safety
    /// The requirements of `StableReadRange::with_range` apply unchanged.
    pub(crate) unsafe fn with_range<R>(
        &self,
        relative_offset: usize,
        len: usize,
        decode: impl for<'bytes> FnOnce(&'bytes [u8]) -> Result<R>,
    ) -> Result<R> {
        // SAFETY: forwarded verbatim from this method's caller.
        unsafe { self.borrow().with_range(relative_offset, len, decode) }
    }

    /// Callback-shaped adapter for the reader's existing decode-range helper.
    ///
    /// # Safety
    /// The requirements of `StableReadRange::with_range` apply unchanged.
    #[cfg(test)]
    pub(crate) unsafe fn with_mapped_slice(
        &self,
        relative_offset: usize,
        len: usize,
        decode: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        // SAFETY: forwarded verbatim from this method's caller.
        unsafe { self.borrow().with_range(relative_offset, len, decode) }
    }
}

/// A borrowed pin: obtaining/copying this view never clones an Arc or locks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StableReadRange<'mapping> {
    mapping: &'mapping ReadOnlyMapping,
    offset: usize,
    len: usize,
}

impl StableReadRange<'_> {
    /// Decode exactly the requested payload bytes into an owned result.
    /// Offsets are relative to the pinned range, not the full backing prefix.
    /// The higher-ranked callback cannot return a safe borrow into the map.
    /// Bytewise/unaligned decoding is required; field alignment is not assumed.
    ///
    /// # Safety
    /// The caller must retain actual User/source admission excluding retirement,
    /// reuse and truncation, plus a committed immutable payload certificate for
    /// these exact bytes for the complete callback. The range must exclude all
    /// mutable headers, forwarding cells and other concurrently writable bytes.
    /// No writer, even through an independent mapping, may mutate these bytes
    /// while the shared slice exists. Mapping ownership and bounds alone do not
    /// establish any of these conditions.
    ///
    /// The callback must perform only non-reentrant decoding into owned values:
    /// no runtime/guest/host calls, yielding, mutation or admission invalidation.
    /// It must not save a mapped reference or raw pointer for later access.
    //
    // Inlined into every direct scalar read (`DirectBorrowedView::read_admitted`).
    // Since N1 (3520ff94cd) changed unrelated code in this crate, LLVM kept this
    // instance out of line: +4.5% offset / +3.8% MVCC `scalar_precast` over 30
    // random link layouts (docs/shisoft/2026-11-28-layout-attribution.md, item 3).
    #[inline(always)]
    pub(crate) unsafe fn with_range<R>(
        &self,
        relative_offset: usize,
        len: usize,
        decode: impl for<'bytes> FnOnce(&'bytes [u8]) -> Result<R>,
    ) -> Result<R> {
        let end = relative_offset
            .checked_add(len)
            .context("immutable payload subrange overflow")?;
        ensure!(end <= self.len, "immutable payload subrange out of bounds");
        // SAFETY: acquisition checked offset + self.len against this owned
        // generation. This forms a shared reference ONLY to the certified
        // payload subrange, never to the encompassing mutable mapping prefix.
        let bytes = unsafe {
            core::slice::from_raw_parts(
                self.mapping
                    .pointer
                    .as_ptr()
                    .add(self.offset + relative_offset),
                len,
            )
        };
        decode(bytes)
    }
}

impl FileBackedMapping {
    pub(crate) fn pin_immutable_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Option<ImmutableMappedRange>> {
        crate::runtime::transaction::read_cost_event!(ImmutablePin);
        #[cfg(unix)]
        {
            // Read the writer's published prefix once, under its remap lock.
            // No prefix slice is formed, and no byte is read at acquisition.
            // Admission is still needed against independent-open truncation.
            let memory = self.inner.memory.read();
            let prefix_len = memory.len();
            let end = offset
                .checked_add(len)
                .context("immutable mapping range overflow")?;
            ensure!(end <= prefix_len, "immutable mapping range out of bounds");
            let mut cache = self
                .inner
                .immutable_read
                .lock()
                .map_err(|_| crate::format_err!("immutable mapping cache poisoned"))?;
            if cache
                .as_ref()
                .is_none_or(|mapping| mapping.len != prefix_len)
            {
                let mapping = ReadOnlyMapping::new(
                    &self.inner.file,
                    prefix_len,
                    self.storage_coordination_key()?,
                )?;
                // Old generations remain alive through outstanding range pins.
                *cache = Some(Arc::new(mapping));
            }
            Ok(Some(ImmutableMappedRange {
                mapping: Arc::clone(cache.as_ref().unwrap()),
                offset,
                len,
            }))
        }
        #[cfg(not(unix))]
        {
            let _ = (offset, len);
            Ok(None)
        }
    }
}
