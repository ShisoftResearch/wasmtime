use crate::PersistentId;

#[cfg(not(target_arch = "wasm32"))]
const HOST_PERSISTENT_REF_PANIC: &str =
    "persistent references are only materialized for wasm32 transaction guests";

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "twasm_intrinsics")]
unsafe extern "C" {
    #[link_name = "__twasm_persistent_addr_mut"]
    fn wasm_persistent_addr_mut(raw_id: u64) -> *mut u8;

    #[link_name = "__twasm_mark_transaction_func"]
    fn wasm_mark_transaction_func();

    #[link_name = "__twasm_mark_persistent_arg"]
    fn wasm_mark_persistent_arg(index: u32);

    #[link_name = "__twasm_abort"]
    fn wasm_abort(code: u32);

    #[link_name = "__twasm_chunk_hint_get"]
    fn wasm_chunk_hint_get() -> u32;

    #[link_name = "__twasm_chunk_hint_set"]
    fn wasm_chunk_hint_set(base: u32);

    #[link_name = "__twasm_tx_depth_get"]
    fn wasm_tx_depth_get() -> u32;

    #[link_name = "__twasm_tx_depth_set"]
    fn wasm_tx_depth_set(depth: u32);
}

#[inline(always)]
pub unsafe fn persistent_addr_mut(id: PersistentId) -> *mut u8 {
    #[cfg(target_arch = "wasm32")]
    {
        unsafe { wasm_persistent_addr_mut(id.raw()) }
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = id;
        panic!("{HOST_PERSISTENT_REF_PANIC}")
    }
}

#[inline(always)]
pub fn mark_transaction_func() {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        wasm_mark_transaction_func();
    }
}

#[inline(always)]
pub fn mark_persistent_arg(index: u32) {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        wasm_mark_persistent_arg(index);
    }

    #[cfg(not(target_arch = "wasm32"))]
    let _ = index;
}

/// Fail the running transaction with `code`. The rewriter lowers the call to
/// `tfail`: staged transactional state is discarded, and a host that called
/// the transaction sees an uncaught transaction failure carrying `code`.
#[inline(always)]
pub fn abort(code: u32) -> ! {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        wasm_abort(code);
        core::arch::wasm32::unreachable()
    }

    #[cfg(not(target_arch = "wasm32"))]
    panic!("transaction abort with code {code} outside a wasm32 transaction guest")
}

/// The allocator's chunk hint. The rewriter backs it with a per-instance
/// mutable `tglobal`, so it commits and rolls back with the transaction that
/// set it. Outside a transaction there is no hint and this reads zero.
#[inline(always)]
pub fn chunk_hint() -> u32 {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        wasm_chunk_hint_get()
    }

    #[cfg(not(target_arch = "wasm32"))]
    0
}

/// Set the allocator's chunk hint (see [`chunk_hint`]). Only meaningful inside
/// a transaction; outside one the store is dropped.
#[inline(always)]
pub fn set_chunk_hint(base: u32) {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        wasm_chunk_hint_set(base);
    }

    #[cfg(not(target_arch = "wasm32"))]
    let _ = base;
}

/// Nesting depth of `transaction!` bodies, in a rewriter-provided mutable
/// `tglobal`. A `tfail` or trap skips the depth guard's destructor; the
/// tglobal rolls back with the transaction instead, so the depth never leaks
/// out of an aborted one. Outside transactional code it reads zero.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub fn transaction_depth() -> u32 {
    unsafe { wasm_tx_depth_get() }
}

/// Set the `transaction!` nesting depth (see [`transaction_depth`]).
#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub fn set_transaction_depth(depth: u32) {
    unsafe { wasm_tx_depth_set(depth) }
}
