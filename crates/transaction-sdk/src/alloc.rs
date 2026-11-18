use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::{PersistentId, marker};

#[cfg(target_arch = "wasm32")]
const WASM_PAGE_SIZE: u32 = 64 * 1024;

/// Transactional-memory conflict granule. Allocator metadata that different
/// workers touch gets a granule of its own so it never shares one with data.
pub const TMEMORY_GRANULE: u32 = 64;

/// Bytes a worker claims from the global cursor at a time. Override at build
/// time with `TWASM_ALLOC_CHUNK_BYTES` (a multiple of 64, at least 128).
pub const CHUNK_BYTES: u32 = chunk_bytes(option_env!("TWASM_ALLOC_CHUNK_BYTES"));

const fn chunk_bytes(text: Option<&str>) -> u32 {
    let Some(text) = text else {
        return 16 * 1024;
    };
    let bytes = text.as_bytes();
    assert!(!bytes.is_empty(), "TWASM_ALLOC_CHUNK_BYTES is empty");
    let mut value: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let digit = bytes[i];
        assert!(
            digit.is_ascii_digit(),
            "TWASM_ALLOC_CHUNK_BYTES is not a decimal number"
        );
        value = match value.checked_mul(10) {
            Some(v) => match v.checked_add((digit - b'0') as u32) {
                Some(v) => v,
                None => panic!("TWASM_ALLOC_CHUNK_BYTES overflows u32"),
            },
            None => panic!("TWASM_ALLOC_CHUNK_BYTES overflows u32"),
        };
        i += 1;
    }
    assert!(
        value >= 2 * TMEMORY_GRANULE && value % TMEMORY_GRANULE == 0,
        "TWASM_ALLOC_CHUNK_BYTES must be a multiple of 64 and at least 128"
    );
    value
}

// The persistent heap is a sequence of chunks claimed from one global cursor.
// A chunk's first granule is its header: `[bump, end]`, both absolute tmemory
// offsets. Objects follow the header and are bump-allocated up to `end`.
//
// Each worker instance remembers the chunk it allocates from in a
// rewriter-provided mutable `tglobal` (`marker::chunk_hint`), so steady-state
// allocation touches only that chunk's header and never the global cursor. The
// tglobal commits and rolls back with the transaction that set it: an aborted
// claim also loses its hint, so a hint always names a chunk this worker's own
// committed claim took, and two workers never allocate from one chunk. (A hint
// in ordinary memory survived the abort: the loser of a cursor race then
// bumped the winner's chunk, and under MVCC kept losing certification on that
// shared header.) Rules, checked in `tests/transaction_gc_tla/rust_alloc_chunks`:
// - a hint is set only by a committed single-chunk claim, so hints are unique;
// - a hinted header that reads as zero is unclaimed and is never initialized in
//   place; the allocator claims from the cursor instead;
// - a claim larger than one chunk does not become the hint.
//
// This zero-initialized symbol lives below `__heap_base`. Its linked address is
// the transactional-memory location of the global cursor. Making it mutable
// gives the cursor unique linker storage even though SDK code accesses the
// corresponding transactional-memory address after rewriting. The alignment
// keeps it alone in its conflict granule.
#[cfg(target_arch = "wasm32")]
#[repr(C, align(64))]
struct CursorCell([u32; 16]);

#[cfg(target_arch = "wasm32")]
static mut PERSISTENT_HEAP_CURSOR: CursorCell = CursorCell([0; 16]);

// Host builds only: on wasm32 the depth is a rewriter-provided tglobal
// (`marker::transaction_depth`), which rolls back when a transaction aborts.
// An ordinary-memory counter kept the aborted transaction's increment, since a
// `tfail` or trap skips the guard's destructor, and later allocations outside
// any transaction then went to the persistent heap.
#[cfg(not(target_arch = "wasm32"))]
static TRANSACTION_DEPTH: AtomicU32 = AtomicU32::new(0);

#[cfg(target_arch = "wasm32")]
static VOLATILE_CURSOR: AtomicU32 = AtomicU32::new(0);

pub struct TxAllocator;

pub struct TransactionAllocGuard;

impl TxAllocator {
    pub const fn new() -> Self {
        Self
    }
}

impl Default for TxAllocator {
    fn default() -> Self {
        Self::new()
    }
}

pub fn enter_transaction() -> TransactionAllocGuard {
    set_depth(depth() + 1);
    TransactionAllocGuard
}

pub fn in_transaction() -> bool {
    depth() != 0
}

impl Drop for TransactionAllocGuard {
    fn drop(&mut self) {
        set_depth(depth() - 1);
    }
}

#[cfg(target_arch = "wasm32")]
fn depth() -> u32 {
    marker::transaction_depth()
}

#[cfg(target_arch = "wasm32")]
fn set_depth(depth: u32) {
    marker::set_transaction_depth(depth)
}

#[cfg(not(target_arch = "wasm32"))]
fn depth() -> u32 {
    TRANSACTION_DEPTH.load(Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
fn set_depth(depth: u32) {
    TRANSACTION_DEPTH.store(depth, Ordering::Relaxed)
}

unsafe impl GlobalAlloc for TxAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if in_transaction() {
            unsafe { persistent_alloc(layout) }
        } else {
            unsafe { volatile_alloc(layout) }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if in_transaction() {
            unsafe { persistent_alloc_zeroed(layout) }
        } else {
            unsafe { volatile_alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if in_transaction() {
            unsafe { persistent_dealloc(ptr, layout) };
        } else {
            unsafe { volatile_dealloc(ptr, layout) };
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if in_transaction() {
            unsafe { persistent_realloc(ptr, layout, new_size) }
        } else {
            unsafe { volatile_realloc(ptr, layout, new_size) }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn volatile_alloc(layout: Layout) -> *mut u8 {
    unsafe { std::alloc::System.alloc(layout) }
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn volatile_alloc_zeroed(layout: Layout) -> *mut u8 {
    unsafe { std::alloc::System.alloc_zeroed(layout) }
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn volatile_dealloc(ptr: *mut u8, layout: Layout) {
    unsafe { std::alloc::System.dealloc(ptr, layout) };
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn volatile_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
}

#[cfg(target_arch = "wasm32")]
unsafe fn volatile_alloc(layout: Layout) -> *mut u8 {
    let size = layout.size().max(1);
    let align = layout.align().max(1);

    loop {
        let current = volatile_cursor();
        let aligned = align_up_usize(current, align);
        let Some(end) = aligned.checked_add(size) else {
            return ptr::null_mut();
        };
        if !ensure_wasm_memory(end) {
            return ptr::null_mut();
        }

        if VOLATILE_CURSOR
            .compare_exchange(
                current as u32,
                end as u32,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            return aligned as *mut u8;
        }
    }
}

#[cfg(target_arch = "wasm32")]
unsafe fn volatile_dealloc(_ptr: *mut u8, _layout: Layout) {}

#[cfg(target_arch = "wasm32")]
unsafe fn volatile_alloc_zeroed(layout: Layout) -> *mut u8 {
    let ptr = unsafe { volatile_alloc(layout) };
    if !ptr.is_null() {
        unsafe {
            ptr::write_bytes(ptr, 0, layout.size());
        }
    }
    ptr
}

#[cfg(target_arch = "wasm32")]
unsafe fn volatile_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    let new_ptr = unsafe {
        volatile_alloc(Layout::from_size_align_unchecked(
            new_size,
            layout.align().max(1),
        ))
    };
    if !new_ptr.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
        }
    }
    new_ptr
}

#[cfg(target_arch = "wasm32")]
fn volatile_cursor() -> usize {
    let current = VOLATILE_CURSOR.load(Ordering::Relaxed);
    if current != 0 {
        return current as usize;
    }

    let heap_base = core::ptr::addr_of!(__heap_base) as usize;
    let heap_base = align_up_usize(heap_base, 16);
    let _ =
        VOLATILE_CURSOR.compare_exchange(0, heap_base as u32, Ordering::Relaxed, Ordering::Relaxed);
    VOLATILE_CURSOR.load(Ordering::Relaxed) as usize
}

#[cfg(target_arch = "wasm32")]
fn ensure_wasm_memory(required_end: usize) -> bool {
    let current_pages = core::arch::wasm32::memory_size(0);
    let current_bytes = current_pages.saturating_mul(WASM_PAGE_SIZE as usize);
    if required_end <= current_bytes {
        return true;
    }

    let needed_bytes = required_end - current_bytes;
    let needed_pages = needed_bytes.div_ceil(WASM_PAGE_SIZE as usize);
    core::arch::wasm32::memory_grow(0, needed_pages) != usize::MAX
}

#[cfg(target_arch = "wasm32")]
unsafe extern "C" {
    static __heap_base: u8;
}

#[inline(never)]
unsafe fn persistent_alloc(layout: Layout) -> *mut u8 {
    marker::mark_transaction_func();

    let size = u32::try_from(layout.size().max(1)).unwrap_or(u32::MAX);
    let align = layout.align().max(1);

    // Fast path: bump within this worker's chunk.
    let hint = chunk_hint();
    if hint != 0 {
        let header =
            unsafe { marker::persistent_addr_mut(PersistentId::tmemory_offset(hint)) } as *mut u32;
        let bump = unsafe { header.read() };
        let end = unsafe { header.add(1).read() };
        // A zero header is a chunk whose claim rolled back. Never initialize it
        // in place: the cursor may hand it to another worker later.
        if end != 0 {
            if let Some(start) = align_up_u32(bump, align) {
                if let Some(next) = start.checked_add(size) {
                    if next <= end {
                        unsafe {
                            header.write(next);
                            return marker::persistent_addr_mut(PersistentId::tmemory_offset(
                                start,
                            ));
                        }
                    }
                }
            }
        }
    }

    unsafe { claim_chunk(size, align) }
}

// Claim fresh chunks at the global cursor and allocate the block from them.
#[inline(never)]
unsafe fn claim_chunk(size: u32, align: usize) -> *mut u8 {
    marker::mark_transaction_func();

    let cursor_ptr =
        unsafe { marker::persistent_addr_mut(persistent_heap_cursor_id()) } as *mut u32;
    let cursor = unsafe { cursor_ptr.read() };
    let heap_base = persistent_heap_base();
    let cursor = if cursor < heap_base {
        heap_base
    } else {
        cursor
    };
    // Images written before chunking may leave the cursor mid-granule.
    let Some(base) = align_up_u32(cursor, TMEMORY_GRANULE as usize) else {
        return ptr::null_mut();
    };
    let Some(payload) = base.checked_add(TMEMORY_GRANULE) else {
        return ptr::null_mut();
    };
    let Some(start) = align_up_u32(payload, align) else {
        return ptr::null_mut();
    };
    let Some(next) = start.checked_add(size) else {
        return ptr::null_mut();
    };
    let used = next - base;
    let chunks = used.div_ceil(CHUNK_BYTES).max(1);
    let Some(span) = chunks.checked_mul(CHUNK_BYTES) else {
        return ptr::null_mut();
    };
    let Some(end) = base.checked_add(span) else {
        return ptr::null_mut();
    };

    unsafe {
        cursor_ptr.write(end);
        let header = marker::persistent_addr_mut(PersistentId::tmemory_offset(base)) as *mut u32;
        header.write(next);
        header.add(1).write(end);
        // A multi-chunk claim holds one large block; keep the current chunk.
        if chunks == 1 {
            set_chunk_hint(base);
        }
        marker::persistent_addr_mut(PersistentId::tmemory_offset(start))
    }
}

#[inline(never)]
unsafe fn persistent_alloc_zeroed(layout: Layout) -> *mut u8 {
    marker::mark_transaction_func();

    let ptr = unsafe { persistent_alloc(layout) };
    if !ptr.is_null() {
        for offset in 0..layout.size() {
            unsafe {
                ptr.add(offset).write(0);
            }
        }
    }
    ptr
}

#[inline(never)]
unsafe fn persistent_dealloc(ptr: *mut u8, _layout: Layout) {
    marker::mark_transaction_func();
    marker::mark_persistent_arg(0);
    // The heap does not reclaim yet. Keep `ptr` used: optimized builds would
    // otherwise drop the parameter, leaving the marker above pointing at a
    // parameter that no longer exists.
    core::hint::black_box(ptr);
}

#[inline(never)]
unsafe fn persistent_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    marker::mark_transaction_func();
    marker::mark_persistent_arg(0);

    let old_size = layout.size();
    if new_size <= old_size {
        return ptr;
    }
    if unsafe { grow_in_place(ptr, old_size, new_size) } {
        return ptr;
    }

    let new_ptr = unsafe {
        persistent_alloc(Layout::from_size_align_unchecked(
            new_size,
            layout.align().max(1),
        ))
    };
    if !new_ptr.is_null() {
        for offset in 0..old_size {
            unsafe {
                let byte = ptr.add(offset).read();
                new_ptr.add(offset).write(byte);
            }
        }
    }
    new_ptr
}

// Extend the block in place when it is the last one bumped from this worker's
// chunk and the chunk has room, which is the common case for a growing `Vec`.
#[inline(never)]
unsafe fn grow_in_place(ptr: *mut u8, old_size: usize, new_size: usize) -> bool {
    marker::mark_transaction_func();
    marker::mark_persistent_arg(0);

    let hint = chunk_hint();
    if hint == 0 {
        return false;
    }
    let header =
        unsafe { marker::persistent_addr_mut(PersistentId::tmemory_offset(hint)) } as *mut u32;
    let bump = unsafe { header.read() };
    let end = unsafe { header.add(1).read() };
    if end == 0 {
        return false;
    }
    let bump_ptr = unsafe { marker::persistent_addr_mut(PersistentId::tmemory_offset(bump)) };
    if unsafe { ptr.add(old_size) } != bump_ptr {
        return false;
    }
    let Ok(extra) = u32::try_from(new_size - old_size) else {
        return false;
    };
    match bump.checked_add(extra) {
        Some(next) if next <= end => {
            unsafe { header.write(next) };
            true
        }
        _ => false,
    }
}

/// Base offset of the chunk this instance currently allocates from, or zero
/// before its first committed claim. For diagnostics and tests. Call it inside
/// a transaction: outside one the hint reads as zero.
pub fn current_chunk() -> u32 {
    chunk_hint()
}

fn chunk_hint() -> u32 {
    marker::chunk_hint()
}

fn set_chunk_hint(base: u32) {
    marker::set_chunk_hint(base)
}

#[cfg(target_arch = "wasm32")]
fn align_up_usize(value: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    (value + align - 1) & !(align - 1)
}

fn align_up_u32(value: u32, align: usize) -> Option<u32> {
    let align = u32::try_from(align).ok()?;
    debug_assert!(align.is_power_of_two());
    value
        .checked_add(align - 1)
        .map(|value| value & !(align - 1))
}

#[cfg(target_arch = "wasm32")]
fn persistent_heap_cursor_id() -> PersistentId {
    PersistentId::tmemory_offset(core::ptr::addr_of!(PERSISTENT_HEAP_CURSOR) as usize as u32)
}

#[cfg(not(target_arch = "wasm32"))]
fn persistent_heap_cursor_id() -> PersistentId {
    // Host calls trap in `persistent_addr_mut` before this identity can be
    // materialized. Keep a value here so the SDK remains host-testable.
    PersistentId::tmemory_offset(0)
}

#[cfg(target_arch = "wasm32")]
fn persistent_heap_base() -> u32 {
    // Keep this as call-free arithmetic. The transaction rewriter tracks the
    // linked address as persistent, so routing it through generic `Option`
    // helpers would look like a persistent pointer escaping to ordinary code.
    let heap_base = core::ptr::addr_of!(__heap_base) as usize as u32;
    let aligned = heap_base.wrapping_add(15) & !15;
    if aligned < heap_base {
        // Force the subsequent checked allocation arithmetic to fail rather
        // than wrapping the persistent heap into static storage.
        u32::MAX
    } else {
        aligned
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn persistent_heap_base() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_size_parses_and_defaults() {
        assert_eq!(chunk_bytes(None), 16 * 1024);
        assert_eq!(chunk_bytes(Some("4096")), 4096);
        assert_eq!(chunk_bytes(Some("128")), 128);
    }

    #[test]
    #[should_panic(expected = "multiple of 64")]
    fn chunk_size_rejects_unaligned() {
        chunk_bytes(Some("100"));
    }

    #[test]
    fn transaction_guard_tracks_nested_depth() {
        assert!(!in_transaction());
        let outer = enter_transaction();
        assert!(in_transaction());
        {
            let _inner = enter_transaction();
            assert!(in_transaction());
        }
        assert!(in_transaction());
        drop(outer);
        assert!(!in_transaction());
    }
}
