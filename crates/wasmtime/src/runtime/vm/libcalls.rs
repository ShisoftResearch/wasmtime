//! Runtime library calls.
//!
//! Note that Wasm compilers may sometimes perform these inline rather than
//! calling them, particularly when CPUs have special instructions which compute
//! them directly.
//!
//! These functions are called by compiled Wasm code, and therefore must take
//! certain care about some things:
//!
//! * They must only contain basic, raw i32/i64/f32/f64/pointer parameters that
//!   are safe to pass across the system ABI.
//!
//! * If any nested function propagates an `Err(trap)` out to the library
//!   function frame, we need to raise it. This involves some nasty and quite
//!   unsafe code under the covers! Notably, after raising the trap, drops
//!   **will not** be run for local variables! This can lead to things like
//!   leaking `InstanceHandle`s which leads to never deallocating JIT code,
//!   instances, and modules if we are not careful!
//!
//! * The libcall must be entered via a Wasm-to-libcall trampoline that saves
//!   the last Wasm FP and PC for stack walking purposes. (For more details, see
//!   `crates/wasmtime/src/runtime/vm/backtrace.rs`.)
//!
//! To make it easier to correctly handle all these things, **all** libcalls
//! must be defined via the `libcall!` helper macro! See its doc comments below
//! for an example, or just look at the rest of the file.
//!
//! ## Dealing with `externref`s
//!
//! When receiving a raw `*mut u8` that is actually a `VMExternRef` reference,
//! convert it into a proper `VMExternRef` with `VMExternRef::clone_from_raw` as
//! soon as apossible. Any GC before raw pointer is converted into a reference
//! can potentially collect the referenced object, which could lead to use after
//! free.
//!
//! Avoid this by eagerly converting into a proper `VMExternRef`! (Unfortunately
//! there is no macro to help us automatically get this correct, so stay
//! vigilant!)
//!
//! ```ignore
//! pub unsafe extern "C" my_libcall_takes_ref(raw_extern_ref: *mut u8) {
//!     // Before `clone_from_raw`, `raw_extern_ref` is potentially unrooted,
//!     // and doing GC here could lead to use after free!
//!
//!     let my_extern_ref = if raw_extern_ref.is_null() {
//!         None
//!     } else {
//!         Some(VMExternRef::clone_from_raw(raw_extern_ref))
//!     };
//!
//!     // Now that we did `clone_from_raw`, it is safe to do a GC (or do
//!     // anything else that might transitively GC, like call back into
//!     // Wasm!)
//! }
//! ```

#[cfg(all(feature = "gc", feature = "transaction"))]
use crate::ExternRef;
use crate::bail_bug;
#[cfg(not(feature = "transaction-mvcc"))]
mod single_version_commit;
#[cfg(feature = "transaction-mvcc")]
mod mvcc_commit;
// Read by `snapshot_tests.rs` (offset + MVCC tests only).
#[cfg(all(test, feature = "transaction-mvcc"))]
#[allow(unused_imports)]
use mvcc_commit::semantic_transaction_global_snapshot;
use wasmtime_environ::TransactionRefBits;
type NonZeroTransactionRef = core::num::NonZero<TransactionRefBits>;

#[cfg(feature = "transaction-address-offset")]
mod transaction_identity;

#[cfg(feature = "transaction-address-offset")]
fn transaction_ref_eq(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    lhs: TransactionRefBits,
    rhs: TransactionRefBits,
) -> Result<u32> {
    transaction_identity::transaction_ref_eq(store.store_opaque_mut(), lhs, rhs)
}

/// The name a native exception payload field stores for a transactional
/// reference at `throw` (`ExternAddressing::exception_payload_word`).
/// Emitted only when `ExternAddressing::EXCEPTION_PAYLOAD_CONVERTS` holds.
fn transaction_exception_payload_word(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    raw_ref: TransactionRefBits,
) -> Result<u32> {
    SelectedAddressing::exception_payload_word(
        store.store_opaque_mut(),
        SelectedRef::from_bits(raw_ref),
    )
}

/// The current transactional reference for a native exception payload name at
/// catch (`ExternAddressing::exception_payload_ref`).
fn transaction_exception_payload_ref(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    word: u32,
) -> Result<NullableTransactionRef> {
    SelectedAddressing::exception_payload_ref(store.store_opaque_mut(), word)
        .map(|word| NullableTransactionRef(word.bits()))
}

/// Nullable transactional reference transported with an excluded unwind word.
struct NullableTransactionRef(TransactionRefBits);
unsafe impl super::HostResultHasUnwindSentinel for NullableTransactionRef {
    type Abi = u64;
    const SENTINEL: u64 = u64::MAX;
    fn into_abi(self) -> u64 {
        u64::from(self.0)
    }
}

use crate::prelude::*;
use crate::runtime::store::{Asyncness, AutoAssertNoGc, InstanceId, StoreOpaque};
use crate::runtime::transaction::addressing::SELECTED_IS_OFFSET;
use crate::runtime::transaction::{
    Addressing, CommitStaging, ExternAddressing, ObjectAccessAddressing, ObjectFieldRead, RefClass,
    RefWord, ReferenceAddressing, SelectedAddressing, SelectedCommitStaging, SelectedRef,
    TransactionAddressingMode,
};
use crate::runtime::transaction::{LoggingScheme, SelectedLoggingScheme, SelectedVisibility, Visibility};
use crate::runtime::transaction::{TMemoryGranuleSnapshot, collect_tmemory_access_versions};
#[cfg(feature = "transaction-mvcc")]
use crate::runtime::transaction::{MvccCommitStaging, MvccExternAddressing};
#[cfg(feature = "gc")]
use crate::runtime::transaction::DurableExternRefHostData;
#[cfg(all(test, feature = "transaction-mvcc"))]
use crate::runtime::transaction::MvccCommitFaultPoint;
// Read by `commit_retry_tests.rs` (offset + MVCC tests only).
#[cfg(all(test, feature = "transaction-mvcc"))]
#[allow(unused_imports)]
use alloc::sync::Arc;
#[cfg(all(feature = "gc", feature = "transaction"))]
use crate::runtime::transaction::TransactionExternalizedRefHostData;
use crate::runtime::transaction::{
    DurableReferenceRegistry, GlobalSnapshot, GranuleId, OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC, OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_I31, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED, OBJECT_VALUE_ABI_TAG_REF, ObjectKind, ObjectTable,
    ObjectValue, ObjectValueAbi, OrdinaryGcPromotionAdapter, OrdinaryGcPromotionSource,
    OrdinaryGcPromotionValue, PERSISTENT_OBJECT_ABI_SLOT_SIZE, StagedRecord, TMemoryAccessSnapshot,
    TMemoryBackend, TableElementSnapshot, TableGranuleSnapshot, TransactionId, TransactionState,
    WasmtimePersistentFieldLayout, WasmtimePersistentFieldLayoutAbi,
    collect_tmemory_access_snapshot, combine_operation_and_cleanup_results,
};
use crate::runtime::vm::VMGcRef;
use crate::runtime::vm::{
    self, FuncRefTableId, GcStore, HostResultHasUnwindSentinel, TableElementType, VMStore, f32x4,
    f64x2, i8x16,
};
#[cfg(feature = "gc")]
use crate::{ArrayType, StructType};
use crate::{Engine, HeapType, StorageType, ValType};
use alloc::collections::BTreeMap;
use core::convert::Infallible;
use core::ptr::NonNull;
#[cfg(feature = "threads")]
use core::time::Duration;
use wasmtime_core::math::WasmFloat;
use wasmtime_environ::{
    CompiledTrap, DefinedMemoryIndex, DefinedTableIndex, FuncIndex, PassiveElemIndex,
    PassiveTElemIndex, TGlobalIndex, TMemoryIndex, TableIndex, Trap, VMGcKind, VMSharedTypeIndex,
    WasmHeapTopType, WasmValType,
};
#[cfg(feature = "gc")]
use wasmtime_environ::{GcLayout, TypeIndex};
#[cfg(feature = "wmemcheck")]
use wasmtime_wmemcheck::AccessError::{
    DoubleMalloc, InvalidFree, InvalidRead, InvalidWrite, OutOfBounds,
};

/// Raw functions which are actually called from compiled code.
///
/// Invocation of a builtin currently looks like:
///
/// * A wasm function calls a cranelift-compiled trampoline that's generated
///   once-per-builtin.
/// * The cranelift-compiled trampoline performs any necessary actions to exit
///   wasm, such as dealing with fp/pc/etc.
/// * The cranelift-compiled trampoline loads a function pointer from an array
///   stored in `VMContext` That function pointer is defined in this module.
/// * This module runs, handling things like `catch_unwind` and `Result` and
///   such.
/// * This module delegates to the outer module (this file) which has the actual
///   implementation.
///
/// For more information on converting from host-defined values to Cranelift ABI
/// values see the `catch_unwind_and_record_trap` function.
pub mod raw {
    use crate::runtime::vm::{Instance, VMContext, f32x4, f64x2, i8x16};
    use core::ptr::NonNull;

    macro_rules! libcall {
        (
            $(
                $( #[cfg($attr:meta)] )?
                $name:ident( vmctx: vmctx $(, $pname:ident: $param:ident )* ) $(-> $result:ident)?;
            )*
        ) => {
            $(
                // This is the direct entrypoint from the compiled module which
                // still has the raw signature.
                //
                // This will delegate to the outer module to the actual
                // implementation and automatically perform `catch_unwind` along
                // with conversion of the return value in the face of traps.
                #[allow(improper_ctypes_definitions, reason = "__m128i known not FFI-safe")]
                #[allow(unused_variables, reason = "macro-generated")]
                #[allow(unreachable_code, reason = "some types uninhabited on some platforms")]
                pub unsafe extern "C" fn $name(
                    vmctx: NonNull<VMContext>,
                    $( $pname : libcall!(@ty $param), )*
                ) $(-> libcall!(@ty $result))? {
                    $(#[cfg($attr)])?
                    unsafe {
                        Instance::enter_host_from_wasm(vmctx, |store, instance| {
                            super::$name(store, instance, $($pname),*)
                        })
                    }
                    $(
                        #[cfg(not($attr))]
                        {
                            let _ = vmctx;
                            unreachable!();
                        }
                    )?
                }

                // This works around a `rustc` bug where compiling with LTO
                // will sometimes strip out some of these symbols resulting
                // in a linking failure.
                #[allow(improper_ctypes_definitions, reason = "__m128i known not FFI-safe")]
                const _: () = {
                    #[used]
                    static I_AM_USED: unsafe extern "C" fn(
                        NonNull<VMContext>,
                        $( $pname : libcall!(@ty $param), )*
                    ) $( -> libcall!(@ty $result))? = $name;
                };
            )*
        };

        (@ty txref) => (wasmtime_environ::TransactionRefBits);
        (@ty u32) => (u32);
        (@ty u64) => (u64);
        (@ty f32) => (f32);
        (@ty f64) => (f64);
        (@ty u8) => (u8);
        (@ty i8x16) => (i8x16);
        (@ty f32x4) => (f32x4);
        (@ty f64x2) => (f64x2);
        (@ty bool) => (bool);
        (@ty pointer) => (*mut u8);
        (@ty size) => (usize);
    }

    wasmtime_environ::foreach_builtin_function!(libcall);
}

/// Uses the `$store` provided to invoke the async closure `$f` and block on the
/// result.
///
/// This will internally multiplex on `$store.with_blocking(...)` vs simply
/// asserting the closure is ready depending on whether a store's
/// `can_block` flag is set or not.
///
/// FIXME: ideally this would be a function, not a macro. If this is a function
/// though it would require placing a bound on the async closure $f where the
/// returned future is itself `Send`. That's not possible in Rust right now,
/// unfortunately.
///
/// As a workaround this takes advantage of the fact that we can assume that the
/// compiler can infer that the future returned by `$f` is indeed `Send` so long
/// as we don't try to name the type or place it behind a generic. In the future
/// when we can bound the return future of async functions with `Send` this
/// macro should be replaced with an equivalent function.
macro_rules! block_on {
    ($store:expr, $f:expr) => {{
        let store: &mut StoreOpaque = $store;
        let closure = assert_async_fn_closure($f);

        if store.can_block() {
            // If the store can block then that means it's on a fiber. We can
            // forward to `block_on` and everything should be fine and dandy.
            #[cfg(feature = "async")]
            {
                store.with_blocking(|store, cx| cx.block_on(closure(store, Asyncness::Yes)))
            }
            #[cfg(not(feature = "async"))]
            {
                unreachable!()
            }
        } else {
            // If the store cannot block it's not on a fiber. That means that we get
            // at most one poll of `closure(store)` here. In the typical case
            // what this means is that nothing async is configured in the store
            // and one poll should be all we need. There are niche cases where
            // one poll is not sufficient though, for example:
            //
            // * Store is created.
            // * Wasm is called.
            // * Wasm calls host.
            // * Host configures an async resource limiter, returns back to
            //   wasm.
            // * Wasm grows memory.
            // * Limiter wants to block asynchronously.
            //
            // Technically there's nothing wrong with this, but it means that
            // we're in wasm and one poll is not enough here. Given the niche
            // nature of this scenario and how it's not really expected to work
            // this translates failures in `closure` to a trap. This trap is
            // only expected to show up in niche-ish scenarios, not for actual
            // blocking work, as that would otherwise be too surprising.
            vm::one_poll(closure(store, Asyncness::No)).ok_or_else(|| {
                crate::format_err!(
                    "

A synchronously called wasm function invoked an async-defined libcall which
failed to complete synchronously and is thus raising a trap. It's expected
that this indicates that the store was configured to do async things after the
original synchronous entrypoint to wasm was called. That's generally not
supported in Wasmtime and async entrypoint should be used instead. If you're
seeing this message in error please file an issue on Wasmtime.

"
                )
            })
        }
    }};
}

fn assert_async_fn_closure<F, R>(f: F) -> F
where
    F: AsyncFnOnce(&mut StoreOpaque, Asyncness) -> R,
{
    f
}

fn memory_grow(
    store: &mut dyn VMStore,
    instance: InstanceId,
    delta: u64,
    memory_index: u32,
) -> Result<Option<AllocationSize>> {
    let memory_index = DefinedMemoryIndex::from_u32(memory_index);
    let (mut limiter, store) = store.resource_limiter_and_store_opaque();
    let limiter = limiter.as_mut();
    block_on!(store, async |store, _| {
        let instance = store.instance_mut(instance);
        let module = instance.env_module();
        let page_size_log2 = module.memories[module.memory_index(memory_index)].page_size_log2;

        let result = instance
            .memory_grow(limiter, memory_index, delta)
            .await?
            .map(|size_in_bytes| AllocationSize(size_in_bytes >> page_size_log2));

        Ok(result)
    })?
}

// Transaction libcalls execute compiled transactional operators against
// store-local transaction state and per-instance `tmemory` sidecars.
fn transaction_enter_tfunc(store: &mut dyn VMStore, instance: InstanceId) -> Result<u32> {
    <SelectedVisibility as CommitDriver>::finish_terminal_commit(store, instance)?;

    let store = store.store_opaque_mut();
    let region = store.transaction_region_runtime().clone();
    let state = store.transaction_state_mut();
    if state.structured_failure_pending() {
        return Ok(2);
    }
    if state.active_transaction().is_some() {
        return Ok(u32::from(state.take_active_tfunc_ownership()));
    }
    state.begin_with_region_runtime(&region)?;
    Ok(1)
}

fn transaction_enter_tblock(store: &mut dyn VMStore, _instance: InstanceId) -> Result<u32> {
    let store = store.store_opaque_mut();
    let region = store.transaction_region_runtime().clone();
    let state = store.transaction_state_mut();
    if state.structured_failure_pending() {
        return Ok(2);
    }
    if state.active_transaction().is_some() {
        return Ok(0);
    }
    state.begin_with_region_runtime(&region)?;
    Ok(1)
}

fn transaction_active(store: &mut dyn VMStore, _instance: InstanceId) -> u32 {
    u32::from(
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .active_transaction()
            .is_some(),
    )
}

fn transaction_transfer_tfunc_ownership(
    store: &mut dyn VMStore,
    _instance: InstanceId,
) -> Result<()> {
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .transfer_active_tfunc_ownership()
}

fn transaction_start_tfunc_tail(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .request_tfunc_tail_start()
}

fn transaction_claim_tfunc_tail(store: &mut dyn VMStore, _instance: InstanceId) -> Result<u32> {
    let store = store.store_opaque_mut();
    let region = store.transaction_region_runtime().clone();
    store
        .transaction_state_mut()
        .claim_tfunc_tail_for_host(&region)
        .map(u32::from)
}

/// Independent stopped-mutator boundary: no physical reference argument has
/// been copied into this Rust frame, and no operation-local guard is retained.
fn transaction_mutator_poll(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    crate::runtime::transaction::read_cost_event!(MutatorPoll);
    {
        let store = store.store_opaque_mut();
        let state = store.transaction_state_mut();
        let handoff: Result<()> = (|| {
            // An offset segment whose admission revalidates in place keeps its
            // permit and receiver facts; nothing is released, so nothing derived
            // outlives admission. Every other case takes the full handoff.
            if state.retain_mutator_segment_at_poll() {
                return Ok(());
            }
            let had_segment = state.suspend_mutator_segment()?;
            // Empty handoff only. Do not collect, relax snapshot exclusions, or
            // introduce maintenance eligibility here. Resume before Wasm runs.
            if had_segment {
                state.resume_mutator_segment()?;
            }
            Ok(())
        })();
        if let Err(error) = handoff {
            // A failing handoff traps instead of resuming the guest. Drop any
            // partially reconstructed segment before propagating the error.
            state.set_mutator_enabled(false);
            return Err(error);
        }
        *store
            .vm_store_context_mut()
            .transaction_mutator_budget
            .get_mut() = 64;
    }
    Ok(())
}

fn transaction_begin(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
    <SelectedVisibility as CommitDriver>::finish_terminal_commit(store, instance)?;

    let store = store.store_opaque_mut();
    let region = store.transaction_region_runtime().clone();
    let state = store.transaction_state_mut();
    if state.structured_failure_pending() {
        return Ok(());
    }
    state.begin_with_region_runtime(&region)?;
    Ok(())
}

fn transaction_ttry_end(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
    let state = store.store_opaque_mut().transaction_state_mut();
    if state.structured_failure_pending() {
        state.clear_structured_failure();
        return Ok(());
    }
    transaction_commit_impl(store, instance)
}

fn transaction_commit(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
    let result = transaction_commit_impl(store, instance);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

/// Commit the Store's active transaction (one a test began from the host with
/// `begin_with_region_runtime`), as a `tfunc` return does.
#[cfg(test)]
#[allow(
    dead_code,
    reason = "only the in-place MVCC and optimistic/timestamp tests (Undo or Redo builds) use it"
)]
pub(crate) fn transaction_commit_for_test(
    store: &mut dyn VMStore,
    instance: InstanceId,
) -> Result<()> {
    transaction_commit(store, instance)
}

fn transaction_preserve_tref_result(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    raw_ref: TransactionRefBits,
) -> Result<()> {
    transaction_preserve_tref_result_impl(store.store_opaque_mut(), raw_ref)
}

fn transaction_preserve_textern_result(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    raw_ref: u32,
) -> Result<()> {
    transaction_preserve_textern_result_impl(store.store_opaque_mut(), raw_ref)
}

pub(crate) fn transaction_preserve_textern_result_impl(
    store: &mut StoreOpaque,
    raw_ref: u32,
) -> Result<()> {
    let result = (|| {
        if raw_ref == 0 {
            return Ok(());
        }
        #[cfg(all(feature = "gc", feature = "transaction"))]
        if let Some(raw_ref) = transaction_externalized_ref_raw(store, raw_ref)? {
            return transaction_preserve_tref_result_impl(store, raw_ref);
        }
        Ok(())
    })();
    let cleanup = if result.is_err() && store.transaction_state().active_transaction().is_some() {
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.abort_allocated_objects(object_table)
    } else {
        Ok(())
    };
    combine_operation_and_cleanup_results(
        result,
        cleanup,
        "failed to abort transaction after externalized result preservation failure",
    )
}

#[cfg(all(feature = "gc", feature = "transaction"))]
fn transaction_externalized_ref_raw(
    store: &StoreOpaque,
    raw_ref: u32,
) -> Result<Option<TransactionRefBits>> {
    let gc_ref = VMGcRef::from_raw_u32(raw_ref).context("invalid transactional externref")?;
    let gc_store = store.require_gc_store()?;
    let extern_ref = gc_ref
        .as_externref(&*gc_store.gc_heap)
        .context("transactional extern value is not an externref")?;
    Ok(gc_store
        .externref_host_data(extern_ref)?
        .downcast_ref::<TransactionExternalizedRefHostData>()
        .map(|data| data.raw_ref(store))
        .transpose()?)
}

fn transaction_textern_convert_tany(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    raw_ref: TransactionRefBits,
) -> Result<u32> {
    #[cfg(not(all(feature = "gc", feature = "transaction")))]
    let _ = &store;
    if raw_ref == 0 {
        return Ok(0);
    }

    #[cfg(feature = "transaction")]
    {
        let mut scope = crate::OpaqueRootScope::new(store.store_opaque_mut());
        if let Some(reference) = scope.transaction_extern_for_handle(raw_ref) {
            let mut no_gc = AutoAssertNoGc::new(&mut **scope);
            return reference._to_raw(&mut no_gc);
        }
    }

    #[cfg(not(all(feature = "gc", feature = "transaction")))]
    bail!("transactional external conversion requires GC support");
    #[cfg(all(feature = "gc", feature = "transaction"))]
    {
        let (mut limiter, store) = store.resource_limiter_and_store_opaque();
        let mut scope = crate::OpaqueRootScope::new(store);
        let native_root = scope
            .transaction_state()
            .known_object_id_for_transaction_ref_handle(scope.transaction_object_table(), raw_ref)
            .map(|_| scope.gc_roots_mut().push_owned_transaction_root(raw_ref));
        let reference = block_on!(&mut **scope, async |store, asyncness| {
            ExternRef::_new_async(
                store,
                limiter.as_mut(),
                TransactionExternalizedRefHostData::new(raw_ref, native_root),
                asyncness,
            )
            .await
        })??;
        let mut no_gc = AutoAssertNoGc::new(&mut **scope);
        reference._to_raw(&mut no_gc)
    }
}

fn transaction_tany_convert_textern(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    raw_ref: u32,
) -> Result<NullableTransactionRef> {
    #[cfg(not(all(feature = "gc", feature = "transaction")))]
    let _ = &store;
    if raw_ref == 0 {
        return Ok(NullableTransactionRef(0));
    }

    #[cfg(not(all(feature = "gc", feature = "transaction")))]
    bail!("transactional external conversion requires GC support");
    #[cfg(all(feature = "gc", feature = "transaction"))]
    {
        let mut scope = crate::OpaqueRootScope::new(store.store_opaque_mut());
        if let Some(raw) = transaction_externalized_ref_raw(&**scope, raw_ref)? {
            return Ok(NullableTransactionRef(raw));
        }
        let reference = {
            let mut no_gc = AutoAssertNoGc::new(&mut **scope);
            ExternRef::_from_raw(&mut no_gc, raw_ref).context("null transactional externref")?
        };
        let handle = scope.transaction_extern_handle(reference)?;
        Ok(NullableTransactionRef(handle))
    }
}

pub(crate) fn transaction_preserve_tref_result_impl(
    store: &mut StoreOpaque,
    raw_ref: TransactionRefBits,
) -> Result<()> {
    let result = (|| {
        if raw_ref == 0 || ObjectTable::is_raw_i31_ref(u64::from(raw_ref)) {
            return Ok(());
        }
        // A persistent direct word names a persistent object, whose escape
        // record is inert (finalization neither retains nor traverses it), and
        // lookup errors are discarded below; skip the leased resolution.
        if SelectedAddressing::is_persistent_ref(SelectedRef::from_bits(raw_ref)) {
            return Ok(());
        }

        let (state, object_table) = store.transaction_state_and_object_table_mut();
        let Some(object_id) =
            state.known_object_id_for_transaction_ref_handle(object_table, raw_ref)
        else {
            // Transactional external identities share the `tany` hierarchy but
            // are not backed by transaction object records.
            return Ok(());
        };
        state.preserve_transaction_object(object_id)?;
        Ok(())
    })();
    let cleanup = if result.is_err() && store.transaction_state().active_transaction().is_some() {
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.abort_allocated_objects(object_table)
    } else {
        Ok(())
    };
    combine_operation_and_cleanup_results(
        result,
        cleanup,
        "failed to abort transaction after result preservation failure",
    )
}


fn transaction_commit_structured(store: &mut dyn VMStore, instance: InstanceId) -> Result<u32> {
    let result = transaction_commit_impl(store, instance);
    let conflict = result.as_ref().is_err_and(crate::runtime::transaction::transaction_error_is_conflict);
    let cleanup = abort_active_transaction_on_error(store, &result);
    if conflict {
        cleanup.context("failed to abort structured transaction after commit conflict")?;
        return Ok(1);
    }
    combine_operation_and_cleanup_results(
        result,
        cleanup,
        "failed to abort structured transaction after commit failure",
    )?;
    Ok(0)
}

pub(crate) fn transaction_commit_selected_for_host(
    store: &mut dyn VMStore,
    instance: InstanceId,
    transaction: TransactionId,
) -> Result<bool> {
    let previous = {
        let state = store.store_opaque_mut().transaction_state_mut();
        if !state.transaction_is_open(transaction) {
            return Ok(false);
        }
        if state.active_transaction() == Some(transaction) {
            None
        } else {
            state.enter_transaction(transaction)?
        }
    };

    let result = transaction_commit_impl(store, instance);
    let _ = abort_active_transaction_on_error(store, &result);
    let restore_result = store
        .store_opaque_mut()
        .transaction_state_mut()
        .restore_transaction(previous);

    result?;
    restore_result?;
    Ok(true)
}

#[cfg_attr(not(feature = "gc"), allow(dead_code))]
struct StoreBackedOrdinaryGcPromotionAdapter<'a> {
    engine: &'a Engine,
    gc_store: Option<&'a mut GcStore>,
    durable_refs: &'a mut DurableReferenceRegistry,
}

#[cfg_attr(not(feature = "gc"), allow(dead_code))]
impl<'a> StoreBackedOrdinaryGcPromotionAdapter<'a> {
    fn new(
        engine: &'a Engine,
        gc_store: Option<&'a mut GcStore>,
        durable_refs: &'a mut DurableReferenceRegistry,
    ) -> Self {
        Self {
            engine,
            gc_store,
            durable_refs,
        }
    }

    fn gc_store_mut(&mut self) -> Result<&mut GcStore> {
        self.gc_store
            .as_deref_mut()
            .context("ordinary Wasmtime GC promotion requires a GC store")
    }

    fn read_storage_value(
        &mut self,
        gc_ref: &VMGcRef,
        ty: &StorageType,
        offset: u32,
    ) -> Result<OrdinaryGcPromotionValue> {
        let data = self.gc_store_mut()?.gc_object_data(gc_ref)?;
        Ok(match ty {
            StorageType::I8 => OrdinaryGcPromotionValue::I32(i32::from(data.read_u8(offset)?)),
            StorageType::I16 => OrdinaryGcPromotionValue::I32(i32::from(data.read_u16(offset)?)),
            StorageType::ValType(ValType::I32) => {
                OrdinaryGcPromotionValue::I32(data.read_i32(offset)?)
            }
            StorageType::ValType(ValType::I64) => {
                OrdinaryGcPromotionValue::I64(data.read_i64(offset)?)
            }
            StorageType::ValType(ValType::F32) => {
                OrdinaryGcPromotionValue::F32(data.read_u32(offset)?)
            }
            StorageType::ValType(ValType::F64) => {
                OrdinaryGcPromotionValue::F64(data.read_u64(offset)?)
            }
            StorageType::ValType(ValType::V128) => {
                OrdinaryGcPromotionValue::V128(data.read_v128(offset)?.as_u128().to_le_bytes())
            }
            StorageType::ValType(ValType::Ref(ref_type)) => {
                let raw = data.read_u32(offset)?;
                match ref_type.heap_type() {
                    HeapType::Func | HeapType::ConcreteFunc(_) | HeapType::NoFunc => {
                        return self.read_func_ref_value(raw);
                    }
                    HeapType::Extern | HeapType::NoExtern => {
                        return self.read_extern_ref_value(raw);
                    }
                    HeapType::Cont | HeapType::ConcreteCont(_) | HeapType::NoCont => {
                        bail!("ordinary GC promotion cannot encode continuation references durably")
                    }
                    HeapType::Exn | HeapType::ConcreteExn(_) | HeapType::NoExn => {
                        bail!("ordinary GC promotion cannot encode exception references durably")
                    }
                    HeapType::Any
                    | HeapType::Eq
                    | HeapType::I31
                    | HeapType::Array
                    | HeapType::ConcreteArray(_)
                    | HeapType::Struct
                    | HeapType::ConcreteStruct(_)
                    | HeapType::None => {
                        return self.read_generic_gc_ref_value(raw);
                    }
                }
            }
        })
    }

    fn read_generic_gc_ref_value(&mut self, raw_gc_ref: u32) -> Result<OrdinaryGcPromotionValue> {
        if raw_gc_ref == 0 {
            return Ok(OrdinaryGcPromotionValue::GcRef(None));
        }
        let Some(gc_ref) = VMGcRef::from_raw_u32(raw_gc_ref) else {
            bail!("ordinary GC promotion cannot encode invalid generic reference");
        };
        if gc_ref.is_i31() {
            return Ok(OrdinaryGcPromotionValue::I31(
                ObjectTable::decode_raw_i31_ref(u64::from(raw_gc_ref))?,
            ));
        }
        if self.durable_refs.resolve_extern_ref(raw_gc_ref).is_some() {
            return self.read_extern_ref_value(raw_gc_ref);
        }
        #[cfg(feature = "gc")]
        if let Some(gc_store) = self.gc_store.as_mut()
            && gc_ref.as_externref(&*gc_store.gc_heap).is_some()
        {
            return self.read_extern_ref_value(raw_gc_ref);
        }
        Ok(OrdinaryGcPromotionValue::GcRef(Some(raw_gc_ref)))
    }

    fn read_func_ref_value(&mut self, raw_func_ref_id: u32) -> Result<OrdinaryGcPromotionValue> {
        let vm_func_ref_addr = {
            let func_ref_id = FuncRefTableId::from_raw(raw_func_ref_id);
            let Some(func_ref) = self
                .gc_store_mut()?
                .func_ref_table
                .get_untyped(func_ref_id)?
            else {
                return Ok(OrdinaryGcPromotionValue::GcRef(None));
            };
            func_ref.as_non_null().as_ptr().addr()
        };
        let identity = self
            .durable_refs
            .resolve_or_register_live_func_ref(vm_func_ref_addr)?;
        Ok(OrdinaryGcPromotionValue::FuncRef(identity))
    }

    fn read_extern_ref_value(&mut self, raw_gc_ref: u32) -> Result<OrdinaryGcPromotionValue> {
        if raw_gc_ref == 0 {
            return Ok(OrdinaryGcPromotionValue::GcRef(None));
        }
        let Some(gc_ref) = VMGcRef::from_raw_u32(raw_gc_ref) else {
            bail!("ordinary GC promotion cannot encode invalid external reference");
        };
        #[cfg(not(feature = "gc"))]
        let _ = gc_ref;
        #[cfg(feature = "gc")]
        let embedded_identity = {
            let gc_store = self.gc_store_mut()?;
            let Some(extern_ref) = gc_ref.as_externref(&*gc_store.gc_heap) else {
                bail!("ordinary GC promotion expected an external reference");
            };
            gc_store
                .externref_host_data(extern_ref)?
                .downcast_ref::<DurableExternRefHostData>()
                .map(DurableExternRefHostData::identity)
        };
        #[cfg(not(feature = "gc"))]
        let embedded_identity = None;
        let identity = match embedded_identity {
            Some(identity) => {
                self.durable_refs
                    .register_extern_ref(raw_gc_ref, identity)?;
                identity
            }
            None => self
                .durable_refs
                .resolve_or_register_live_extern_ref(raw_gc_ref)?,
        };
        Ok(OrdinaryGcPromotionValue::ExternRef(identity))
    }

    fn storage_type_traces_object_refs(ty: &StorageType) -> bool {
        match ty {
            StorageType::I8 | StorageType::I16 => false,
            StorageType::ValType(ty) => match ty {
                ValType::Ref(ref_type) => matches!(
                    ref_type.heap_type(),
                    HeapType::Any
                        | HeapType::Eq
                        | HeapType::Array
                        | HeapType::ConcreteArray(_)
                        | HeapType::Struct
                        | HeapType::ConcreteStruct(_)
                ),
                ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64 | ValType::V128 => false,
            },
        }
    }

    fn canonical_field_layouts(
        field_types: &[StorageType],
    ) -> Result<Vec<WasmtimePersistentFieldLayout>> {
        field_types
            .iter()
            .enumerate()
            .map(|(index, ty)| {
                let field_index =
                    u32::try_from(index).context("ordinary GC struct field index overflow")?;
                let field_offset = field_index
                    .checked_mul(PERSISTENT_OBJECT_ABI_SLOT_SIZE)
                    .context("ordinary GC struct field offset overflow")?;
                Ok(WasmtimePersistentFieldLayout {
                    field_index,
                    field_offset,
                    value_size: PERSISTENT_OBJECT_ABI_SLOT_SIZE,
                    is_object_ref: Self::storage_type_traces_object_refs(ty),
                })
            })
            .collect()
    }

    fn promote_struct_source(
        &mut self,
        object_table: &mut ObjectTable,
        gc_ref: &VMGcRef,
        type_index: VMSharedTypeIndex,
    ) -> Result<OrdinaryGcPromotionSource> {
        #[cfg(not(feature = "gc"))]
        {
            let _ = (object_table, gc_ref, type_index);
            bail!("ordinary GC struct promotion requires the `gc` cargo feature");
        }
        #[cfg(feature = "gc")]
        {
            let layout = self
                .engine
                .signatures()
                .layout(type_index)
                .with_context(|| {
                    format!(
                        "ordinary GC struct type {} has no registered GC layout",
                        type_index.bits()
                    )
                })?;
            let GcLayout::Struct(layout) = layout else {
                bail!("ordinary GC struct type layout is not a struct layout");
            };
            let field_types = StructType::from_shared_type_index(self.engine, type_index)
                .fields()
                .map(|field| field.element_type().clone())
                .collect::<Vec<_>>();
            ensure!(
                field_types.len() == layout.fields.len(),
                "ordinary GC struct layout field count mismatch"
            );
            let mut fields = Vec::with_capacity(field_types.len());
            for (field_type, field_layout) in field_types.iter().zip(layout.fields.iter()) {
                fields.push(self.read_storage_value(gc_ref, field_type, field_layout.offset)?);
            }
            let field_layouts = Self::canonical_field_layouts(&field_types)?;
            let type_layout_id = object_table
                .ensure_persistent_struct_layout_for_wasmtime_type_layout_namespace(
                    // VMSharedTypeIndex is engine-global, so ordinary Wasmtime GC
                    // promotion uses the stable engine-level namespace.
                    0,
                    type_index.bits(),
                    field_layouts,
                )?;
            Ok(OrdinaryGcPromotionSource::Struct {
                type_layout_id,
                fields,
            })
        }
    }

    fn promote_array_source(
        &mut self,
        object_table: &mut ObjectTable,
        gc_ref: &VMGcRef,
        type_index: VMSharedTypeIndex,
    ) -> Result<OrdinaryGcPromotionSource> {
        #[cfg(not(feature = "gc"))]
        {
            let _ = (object_table, gc_ref, type_index);
            bail!("ordinary GC array promotion requires the `gc` cargo feature");
        }
        #[cfg(feature = "gc")]
        {
            let layout = self
                .engine
                .signatures()
                .layout(type_index)
                .with_context(|| {
                    format!(
                        "ordinary GC array type {} has no registered GC layout",
                        type_index.bits()
                    )
                })?;
            let GcLayout::Array(layout) = layout else {
                bail!("ordinary GC array type layout is not an array layout");
            };
            let element_type =
                ArrayType::from_shared_type_index(self.engine, type_index).element_type();
            let len = {
                let gc_store = self.gc_store_mut()?;
                let array_ref = gc_ref
                    .as_arrayref(&*gc_store.gc_heap)
                    .context("ordinary GC ref is not an arrayref")?;
                gc_store.array_len(array_ref)?
            };
            let mut elements = Vec::with_capacity(
                usize::try_from(len).context("ordinary GC array length exceeds usize")?,
            );
            for index in 0..len {
                let offset = layout
                    .elem_offset(index)
                    .context("ordinary GC array element offset overflow")?;
                elements.push(self.read_storage_value(gc_ref, &element_type, offset)?);
            }
            let element_is_object_ref = Self::storage_type_traces_object_refs(&element_type);
            let type_layout_id = object_table
                .ensure_persistent_array_layout_for_wasmtime_type_layout_namespace(
                    // VMSharedTypeIndex is engine-global, so ordinary Wasmtime GC
                    // promotion uses the stable engine-level namespace.
                    0,
                    type_index.bits(),
                    PERSISTENT_OBJECT_ABI_SLOT_SIZE,
                    element_is_object_ref,
                )?;
            Ok(OrdinaryGcPromotionSource::Array {
                type_layout_id,
                elements,
            })
        }
    }
}

impl OrdinaryGcPromotionAdapter for StoreBackedOrdinaryGcPromotionAdapter<'_> {
    fn promotion_source_for_gc_ref(
        &mut self,
        object_table: &mut ObjectTable,
        gc_ref: u32,
    ) -> Result<Option<OrdinaryGcPromotionSource>> {
        let Some(gc_ref) = VMGcRef::from_raw_u32(gc_ref) else {
            return Ok(None);
        };
        if gc_ref.is_i31() {
            return Ok(Some(OrdinaryGcPromotionSource::I31(
                ObjectTable::decode_raw_i31_ref(u64::from(gc_ref.as_raw_u32()))?,
            )));
        }
        let Some(gc_store) = self.gc_store.as_mut() else {
            return Ok(None);
        };
        let (kind, type_index) = {
            let header = match gc_store.header(&gc_ref) {
                Ok(header) => header,
                Err(_) => {
                    return Ok(Some(OrdinaryGcPromotionSource::Unsupported(
                        "ordinary GC reference is not valid in this store",
                    )));
                }
            };
            (header.kind(), header.ty())
        };
        if kind.matches(VMGcKind::StructRef) {
            let type_index = type_index.context("ordinary GC struct has no concrete type")?;
            return self
                .promote_struct_source(object_table, &gc_ref, type_index)
                .map(Some);
        }
        if kind.matches(VMGcKind::ArrayRef) {
            let type_index = type_index.context("ordinary GC array has no concrete type")?;
            return self
                .promote_array_source(object_table, &gc_ref, type_index)
                .map(Some);
        }
        if kind.matches(VMGcKind::ExternRef) {
            let OrdinaryGcPromotionValue::ExternRef(identity) =
                self.read_extern_ref_value(gc_ref.as_raw_u32())?
            else {
                bail!("ordinary GC promotion expected durable external reference leaf");
            };
            return Ok(Some(OrdinaryGcPromotionSource::ExternRef(identity)));
        }
        Ok(Some(OrdinaryGcPromotionSource::Unsupported(
            "ordinary GC object kind is not supported for persistent promotion",
        )))
    }
}

fn transaction_preserve_global_refs(store: &mut dyn VMStore) -> Result<()> {
    let engine = store.store_opaque().engine().clone();
    let instances = store
        .store_opaque_mut()
        .all_instances()
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    let mut references = Vec::new();
    for instance in instances {
        let instance_ref = store.instance(instance);
        let module = instance_ref.env_module();
        for (index, global) in module.globals.iter() {
            let WasmValType::Ref(reference) = global.wasm_ty else {
                continue;
            };
            if !reference.is_transactional_ref()
                || !matches!(
                    reference.heap_type.top(),
                    WasmHeapTopType::Any | WasmHeapTopType::Extern
                )
            {
                continue;
            }
            let Some(defined) = module.defined_global_index(index) else {
                continue;
            };
            let definition = unsafe { instance_ref.global_ptr(defined).as_ref() };
            let raw: TransactionRefBits =
                if wasmtime_environ::uses_transaction_offset_abi(engine.tunables(), global.wasm_ty) {
                    TransactionRefBits::try_from(unsafe { *definition.as_u64() })
                        .context("transaction reference width mismatch")?
                } else {
                    TransactionRefBits::from(unsafe { *definition.as_u32() })
                };
            references.push((instance, reference.heap_type.top(), raw));
        }
    }
    for (instance, top, raw) in references {
        match top {
            WasmHeapTopType::Any => {
                transaction_preserve_tref_result_impl(store.store_opaque_mut(), raw)?
            }
            WasmHeapTopType::Extern => {
                transaction_preserve_textern_result(store, instance, u32::try_from(raw)?)?
            }
            WasmHeapTopType::Func | WasmHeapTopType::Exn | WasmHeapTopType::Cont => {}
        }
    }
    Ok(())
}

fn transaction_commit_impl(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;

    {
        let state = store.store_opaque_mut().transaction_state_mut();
        if state.structured_failure_pending() {
            state.clear_structured_failure();
            return Ok(());
        }
        if state.active_transaction().is_none() {
            return Ok(());
        }
    }

    <SelectedVisibility as CommitDriver>::commit(store, instance)
}

/// The visibility's commit driver: the commit sequence of
/// `transaction.commit`. Single-version builds commit in
/// `single_version_commit.rs`, MVCC builds in `mvcc_commit.rs`; each
/// implements this for its `SelectedVisibility`, so the shared entry points
/// dispatch statically and name no visibility.
///
/// The driver decides the order of a commit's steps (promotion, prepare,
/// certification, durable publication, commit point, installs, release) for
/// its visibility; the per-scheme steps are the hooks of `CommitSequence`
/// (single-version) and `MvccCommitSequence` (MVCC). Only the libcalls of
/// this file call it, always as `<SelectedVisibility as CommitDriver>`:
/// `transaction_commit_impl` (every commit entry point), the MVCC
/// self-commit of a published table write outside a transaction, the begin
/// and entry points (`transaction_begin`, `transaction_enter_tfunc`,
/// `ensure_active_transaction`) and the abort-on-error path. M02 2.3.3
/// (single-version order), M02 2.3.6 (MVCC terminal commit).
///
/// # Implementing
///
/// A new visibility implements it for its own type in its own commit module
/// under `vm/libcalls/`, declared only for builds that select it. Checklist:
/// component manual M01 1.9.2, step 5.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no commit driver in this build",
    label = "`CommitDriver` is implemented only for `SelectedVisibility`",
    note = "the selected visibility implements `CommitDriver` in its own commit module: `vm/libcalls/single_version_commit.rs` (single-version) or `vm/libcalls/mvcc_commit.rs` (MVCC), each compiled only when that visibility is selected",
    note = "call it through `SelectedVisibility`; a new visibility adds its own module (component manual M01 1.9.2, step 5)"
)]
pub(super) trait CommitDriver: Visibility {
    /// Commits the active transaction of `store`; `instance` is the calling
    /// instance, the owner of staged records that name none. Called by
    /// `transaction_commit_impl` after it flushed the pending tmemory store
    /// and checked that a transaction is active (a pending structured
    /// failure is cleared instead), and by `finish_terminal_commit`.
    /// Single-version runs the whole commit in this call
    /// (`transaction_commit_single_version_impl`). MVCC first drives a
    /// pending terminal commit if there is one, else prepares a new one and
    /// drives it (`drive_mvcc_terminal_commit`). `Ok` means the commit
    /// completed and the transaction is released. An `Err` before the commit
    /// point means it did not commit: a conflict aborts it, or (MVCC) a
    /// failed admission leaves the terminal commit pending for the next call;
    /// an outcome that may be durable is quarantined for recovery.
    fn commit(store: &mut dyn VMStore, instance: InstanceId) -> Result<()>;

    /// Whether a terminal commit an earlier call began is still in flight.
    /// Only an MVCC commit outlives the call that began it
    /// (`MvccTerminalCommitState`); a single-version commit never does, so
    /// only the MVCC driver overrides it (`has_mvcc_terminal_commit`). Read
    /// by `finish_terminal_commit` and by `abort_active_transaction_on_error`,
    /// which leaves a pending terminal commit alone instead of aborting it.
    fn terminal_commit_pending(_store: &mut dyn VMStore) -> bool {
        false
    }

    /// Before a transaction starts (or a transactional function is entered),
    /// completes a terminal commit still in flight, and reports whether there
    /// was one. Called first by `transaction_begin`,
    /// `transaction_enter_tfunc` and `ensure_active_transaction` (the guard
    /// of the transactional operation libcalls, which then begins a new
    /// transaction when this returns `true`). The default drives `commit`
    /// when `terminal_commit_pending`; an `Err` is the retried commit's and
    /// fails the calling libcall. No impl overrides it.
    fn finish_terminal_commit(store: &mut dyn VMStore, instance: InstanceId) -> Result<bool> {
        if !Self::terminal_commit_pending(store) {
            return Ok(false);
        }
        Self::commit(store, instance)?;
        Ok(true)
    }
}

/// All entry points, including constructor/MVCC direct calls, retain escaping
/// roots before promotion and immutable commit classification.
fn preserve_transaction_commit_references(store: &mut dyn VMStore) -> Result<()> {
    // Commit establishes its own admission. End any borrowed mutator segment
    // first, including on subsequent commit errors.
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .suppress_mutator();
    SelectedCommitStaging::preserve_commit_stack_roots(store.store_opaque_mut())?;
    transaction_preserve_global_refs(store)?;

    Ok(())
}

/// Make the next commit point of this process exit as
/// `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP` does (for a child process that first
/// builds state with commits of its own).
#[cfg(all(test, feature = "transaction-logging-undo", feature = "transaction-mvcc"))]
pub(crate) fn crash_at_next_commit_lp_for_test() {
    CRASH_AT_NEXT_COMMIT_LP.store(true, core::sync::atomic::Ordering::SeqCst);
}

#[cfg(all(test, feature = "transaction-logging-undo", feature = "transaction-mvcc"))]
static CRASH_AT_NEXT_COMMIT_LP: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Unit-test subprocess crash point after every pre-marker durable write and
/// before the commit marker. `WASMTIME_TX_CRASH_BEFORE_COMMIT_LP=N` exits at the
/// Nth commit marker of the process, without destructors or RAM rollback, so
/// the files are a crash image. Not present outside unit-test builds.
fn crash_before_commit_lp_for_test() {
    #[cfg(all(test, feature = "transaction-logging-undo", feature = "transaction-mvcc"))]
    if CRASH_AT_NEXT_COMMIT_LP.swap(false, core::sync::atomic::Ordering::SeqCst) {
        std::process::exit(77);
    }
    #[cfg(test)]
    {
        use core::sync::atomic::{AtomicU64, Ordering};
        static MARKERS: AtomicU64 = AtomicU64::new(0);
        if let Some(target) = std::env::var("WASMTIME_TX_CRASH_BEFORE_COMMIT_LP")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            if MARKERS.fetch_add(1, Ordering::SeqCst) + 1 == target {
                std::process::exit(77);
            }
        }
    }
}

/// Unit-test subprocess crash point just after the commit marker is durable
/// and before any post-commit work (Redo installs, object table installs).
/// `WASMTIME_TX_CRASH_AFTER_COMMIT_LP=N` exits at the Nth such point.
fn crash_after_commit_lp_for_test() {
    #[cfg(test)]
    {
        use core::sync::atomic::{AtomicU64, Ordering};
        static MARKERS: AtomicU64 = AtomicU64::new(0);
        if let Some(target) = std::env::var("WASMTIME_TX_CRASH_AFTER_COMMIT_LP")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            if MARKERS.fetch_add(1, Ordering::SeqCst) + 1 == target {
                std::process::exit(77);
            }
        }
    }
}

/// Classify the commit and acquire its admission before any effect.
fn prepare_commit_with_admission(
    store: &mut dyn VMStore,
) -> Result<(
    <SelectedCommitStaging as CommitStaging>::Prepared,
    Option<<SelectedCommitStaging as CommitStaging>::Admission>,
)> {
    let prepared = {
        let opaque = store.store_opaque_mut();
        let (state, objects) = opaque.transaction_state_and_object_table_mut();
        SelectedCommitStaging::prepare_commit(state, objects)?
    };
    let admission = SelectedCommitStaging::acquire_commit_admission(
        &prepared,
        store.store_opaque().transaction_state(),
        store.store_opaque().transaction_region_runtime(),
    )?;
    Ok((prepared, admission))
}

fn publish_transaction_commit_authority(
    store: &mut dyn VMStore,
    stream: u32,
    txid: u32,
    marker: crate::runtime::transaction::persist::PendingCommitLogEntry,
    publications: &[crate::runtime::transaction::persist::PendingPublication],
    markers: &[crate::runtime::transaction::persist::PendingCommitLogEntry],
    prepared: &<SelectedCommitStaging as CommitStaging>::Prepared,
) -> Result<()> {
    // The steps from here to the durable commit operation
    // (`publish_commit_lp_authority`) can fail with the commit certainly not
    // durable; the test fault stands for such a failure.
    #[cfg(test)]
    if store
        .store_opaque_mut()
        .transaction_state_mut()
        .take_fail_next_commit_entering_lp_for_test()
    {
        bail!("transaction test failure entering the commit LP");
    }
    SelectedCommitStaging::validate_commit(
        prepared,
        store.store_opaque().transaction_state(),
        publications,
        &Default::default(),
    )?;
    if let Some(targets) = SelectedCommitStaging::relocation_targets(
        prepared,
        store.store_opaque().transaction_state(),
        publications,
        markers,
    )? {
        SelectedCommitStaging::publish_relocated(
            store.store_opaque_mut(),
            &targets,
            |state, _objects| state.publish_commit_lp_authority(stream, txid, marker),
        )?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .finish_commit_lp_cleanup(stream);
        return Ok(());
    }
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .publish_commit_lp(stream, txid, marker)
}

fn transaction_fail(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    state.fail_allocated_objects(object_table)
}

fn transaction_fail_with_code(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    code: u32,
) -> Result<()> {
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    state.fail_allocated_objects_with_code(object_table, code)
}

fn transaction_failure_pending(store: &mut dyn VMStore, _instance: InstanceId) -> u32 {
    u32::from(
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .structured_failure_pending(),
    )
}

fn transaction_failure_code(store: &mut dyn VMStore, _instance: InstanceId) -> u32 {
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .structured_failure_code()
}

const TRANSACTION_TREF_TEST_KIND_EQ: u32 = 1;
const TRANSACTION_TREF_TEST_KIND_STRUCT: u32 = 3;
const TRANSACTION_TREF_TEST_KIND_ARRAY: u32 = 4;
const TRANSACTION_TREF_TEST_EXPECTED_TYPE_NONE: u32 = u32::MAX;

#[cfg(feature = "gc")]
fn transaction_module_type_index_to_shared(
    store: &mut dyn VMStore,
    instance: InstanceId,
    type_index: u32,
) -> Result<VMSharedTypeIndex> {
    let instance = store.instance(instance);
    let module_type = TypeIndex::from_u32(type_index);
    match instance.env_module().types[module_type] {
        wasmtime_environ::EngineOrModuleTypeIndex::Engine(engine_type) => Ok(engine_type),
        wasmtime_environ::EngineOrModuleTypeIndex::Module(module_type) => {
            Ok(instance.engine_type_index(module_type))
        }
        wasmtime_environ::EngineOrModuleTypeIndex::RecGroup(_) => {
            bail!("transaction object constructor received a recgroup-relative type index")
        }
    }
}

#[cfg(not(feature = "gc"))]
fn transaction_module_type_index_to_shared(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    _type_index: u32,
) -> Result<VMSharedTypeIndex> {
    bail!("transaction object constructors require GC support")
}

fn transaction_tref_test(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    raw_ref: TransactionRefBits,
    test_kind: u32,
    nullable: u32,
    expected_engine_type: u32,
) -> u32 {
    if raw_ref == 0 {
        return u32::from(nullable != 0);
    }

    if ObjectTable::is_raw_i31_ref(u64::from(raw_ref)) {
        return u32::from(test_kind == TRANSACTION_TREF_TEST_KIND_EQ);
    }

    let store = store.store_opaque();
    let state = store.transaction_state();
    let object_table = store.transaction_object_table();
    let Some(object_id) = state.known_object_id_for_transaction_ref_handle(object_table, raw_ref)
    else {
        // Non-object identities in the transaction-any hierarchy are
        // converted transactional extern references. They cannot satisfy an
        // eq/struct/array test, and must never be passed to the ordinary GC
        // reference machinery.
        return 0;
    };
    let Ok(kind) = state.object_kind(object_table, object_id) else {
        return 0;
    };

    let abstract_match = match test_kind {
        TRANSACTION_TREF_TEST_KIND_EQ => {
            matches!(
                kind,
                ObjectKind::Struct | ObjectKind::Array | ObjectKind::I31
            )
        }
        TRANSACTION_TREF_TEST_KIND_STRUCT => kind == ObjectKind::Struct,
        TRANSACTION_TREF_TEST_KIND_ARRAY => kind == ObjectKind::Array,
        _ => return 0,
    };
    if !abstract_match {
        return 0;
    }

    if expected_engine_type == TRANSACTION_TREF_TEST_EXPECTED_TYPE_NONE {
        return 1;
    }

    let Ok(Some(actual)) = state.runtime_type_index(object_table, object_id) else {
        return 0;
    };
    let expected = VMSharedTypeIndex::from_u32(expected_engine_type);
    u32::from(store.engine().signatures().is_subtype(actual, expected))
}

fn transaction_tref_cast_read(
    store: &mut dyn VMStore,
    instance: InstanceId,
    ref_handle: TransactionRefBits,
) -> Result<()> {
    let result = transaction_tref_cast_read_impl(store, instance, ref_handle);
    if result.as_ref().is_err_and(crate::runtime::transaction::transaction_error_is_conflict) {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        // A conflict restart keeps its age under wait-die / wound-wait, as on
        // every other conflict exit (`abort_active_transaction_on_error`).
        state.note_conflict_restart();
        state
            .fail_allocated_objects(object_table)
            .context("failed to abort structured transaction after tref.cast_read conflict")?;
        return Ok(());
    }
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tref_cast_read_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    ref_handle: TransactionRefBits,
) -> Result<()> {
    crate::runtime::transaction::read_cost_event!(CastRead);
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    state.acquire_tref_read_for_transaction_ref_handle(object_table, ref_handle)?;
    Ok(())
}

fn transaction_tref_cast_write(
    store: &mut dyn VMStore,
    instance: InstanceId,
    ref_handle: TransactionRefBits,
) -> Result<()> {
    let result = transaction_tref_cast_write_impl(store, instance, ref_handle);
    if result.as_ref().is_err_and(crate::runtime::transaction::transaction_error_is_conflict) {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        // A conflict restart keeps its age under wait-die / wound-wait, as on
        // every other conflict exit (`abort_active_transaction_on_error`).
        state.note_conflict_restart();
        state
            .fail_allocated_objects(object_table)
            .context("failed to abort structured transaction after tref.cast_write conflict")?;
        return Ok(());
    }
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tref_cast_write_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    ref_handle: TransactionRefBits,
) -> Result<()> {
    crate::runtime::transaction::read_cost_event!(CastWrite);
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    state.acquire_tref_write_for_transaction_ref_handle(object_table, ref_handle)?;
    Ok(())
}

fn transaction_tglobal_get(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
) -> Result<*mut u8> {
    let result = transaction_tglobal_get_impl(store, instance, global);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tglobal_set(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    tag: u32,
    value: u64,
) -> Result<()> {
    let result = transaction_tglobal_set_impl(store, instance, global, tag, value);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tglobal_set_v128(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    value: *mut u8,
) -> Result<()> {
    let result = transaction_tglobal_set_v128_impl(store, instance, global, value);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tglobal_get_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
) -> Result<*mut u8> {
    flush_pending_tmemory_store(store, instance)?;

    let (owner, global_index, wasm_ty) = transaction_global(store, instance, global)?;
    store
        .store_opaque()
        .transaction_state()
        .ensure_global_recovery_bound(owner, global_index.as_u32())?;
    if store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_none()
    {
        let snapshot = read_global_snapshot(store, owner, global_index, wasm_ty)?;
        ensure_global_snapshot_type(snapshot, wasm_ty)?;
        let snapshot = live_transaction_global_snapshot_for_read(store, snapshot, wasm_ty)?;
        let bytes = global_snapshot_bytes(snapshot)?;
        return Ok(store
            .store_opaque_mut()
            .transaction_state_mut()
            .set_scratch(bytes));
    }

    let (staged, visibility) = {
        let state = store.store_opaque_mut().transaction_state_mut();
        ensure!(
            state.active_transaction().is_some(),
            "transaction operation requires an active transaction"
        );
        state.acquire_global_read_owned(Some(owner), global_index.as_u32())?;
        (
            state.staged_global_owned(Some(owner), global_index.as_u32()),
            state.active_visibility_read_context()?,
        )
    };
    let snapshot = match staged {
        Some(snapshot) => snapshot,
        None => visibility.read_global(
            store
                .store_opaque()
                .transaction_state()
                .global_granule_id(Some(owner), global_index.as_u32()),
            || read_global_snapshot(store, owner, global_index, wasm_ty),
        )?,
    };
    ensure_global_snapshot_type(snapshot, wasm_ty)?;

    let snapshot = live_transaction_global_snapshot_for_read(store, snapshot, wasm_ty)?;
    let bytes = global_snapshot_bytes(snapshot)?;
    Ok(store
        .store_opaque_mut()
        .transaction_state_mut()
        .set_scratch(bytes))
}

fn transaction_tglobal_set_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    tag: u32,
    value: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;

    let (owner, global_index, wasm_ty) = transaction_global(store, instance, global)?;
    store
        .store_opaque()
        .transaction_state()
        .ensure_global_recovery_bound(owner, global_index.as_u32())?;
    let snapshot = global_snapshot_from_tag(tag, value)?;
    ensure_active_transaction(store, instance)?;
    stage_transaction_global_snapshot(store, owner, global_index, wasm_ty, snapshot)
}

fn transaction_tglobal_startup_set(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    tag: u32,
    value: u64,
) -> Result<()> {
    let result = transaction_tglobal_startup_set_impl(store, instance, global, tag, value);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tglobal_startup_set_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    tag: u32,
    value: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;

    let (owner, global_index, wasm_ty) = transaction_global(store, instance, global)?;
    let snapshot = global_snapshot_from_tag(tag, value)?;
    write_or_stage_transaction_global_snapshot(store, owner, global_index, wasm_ty, snapshot)
}

#[cfg(feature = "transaction")]
pub(crate) fn transaction_bind_recovered_globals(
    store: &mut dyn VMStore,
    instance: InstanceId,
) -> Result<()> {
    use crate::runtime::transaction::PersistentRootKey;

    let bindings = store
        .store_opaque()
        .transaction_state()
        .recovered_global_bindings
        .clone();
    for (key, root) in bindings {
        let PersistentRootKey::Global {
            instance: owner,
            global_index,
        } = key
        else {
            bail!("checked reopen received a non-global root");
        };
        ensure!(
            owner == Some(instance.as_u32()),
            "persistent root instance topology mismatch"
        );
        let (_, global, ty) = transaction_global(store, instance, global_index)?;
        ensure!(
            store.instance(instance).env_module().tglobals[global].persistent,
            "recovered root targets a nonpersistent tglobal"
        );
        let raw = if let Some(root) = root {
            let (durable_refs, state, object_table) = store
                .store_opaque_mut()
                .transaction_durable_refs_state_and_object_table_mut();
            object_table.refresh_persistent_object_from_shared_directory(root)?;
            transaction_object_ref_handle_for_object_id(durable_refs, state, object_table, root)?
                .get()
        } else {
            ensure!(
                matches!(ty, WasmValType::Ref(ty) if ty.nullable),
                "recovered null root targets a non-nullable global"
            );
            0
        };
        let snapshot = match ty {
            WasmValType::Ref(reference)
                if reference.is_transactional_ref()
                    && reference.heap_type.top() == WasmHeapTopType::Extern =>
            {
                let wrapper = if raw == 0 {
                    0
                } else {
                    transaction_textern_convert_tany(store, instance, raw)?
                };
                // No native-GC safepoint occurs between conversion and the
                // barriered global write. The converter roots the inner object.
                GlobalSnapshot::GcRef(wrapper)
            }
            _ => GlobalSnapshot::TxnRef(raw),
        };
        write_transaction_global_snapshot_direct(store, instance, global, ty, snapshot)?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .complete_global_recovery_binding(key)?;
    }
    Ok(())
}

/// Persistent root records encode object identities/null, not extern leaves.
/// Validate before admission, undo publication or current-state installation.
fn validate_staged_extern_leaves(store: &mut dyn VMStore, default: InstanceId) -> Result<()> {
    let globals = store
        .store_opaque()
        .transaction_state()
        .staged_persistent_globals()
        .collect::<Vec<_>>();
    for (key, value) in globals {
        let GranuleId::TGlobal {
            instance,
            global_index,
            ..
        } = key
        else {
            unreachable!()
        };
        let owner = instance.map(InstanceId::from_u32).unwrap_or(default);
        let (_, _, ty) = transaction_global(store, owner, global_index)?;
        let WasmValType::Ref(ty) = ty else { continue };
        if !ty.is_transactional_ref() {
            continue;
        }
        match ty.heap_type.top() {
            WasmHeapTopType::Extern => validate_extern_root_capability(store, value)?,
            WasmHeapTopType::Any => {
                let raw = match value {
                    GlobalSnapshot::TxnRef(raw) => raw,
                    GlobalSnapshot::GcRef(raw) if !SELECTED_IS_OFFSET => {
                        validate_native_gc_extern_root_capability(store, raw)?;
                        continue;
                    }
                    _ => continue,
                };
                validate_selected_extern_root_capability(store, raw)?;
            }
            _ => {}
        }
    }
    // Every staged transactional table element is a persistent root entry.
    // Ordinary tables and function references do not enter this extern gate.
    let tables = store
        .store_opaque()
        .transaction_state()
        .staged_persistent_table_snapshots()
        .collect::<Vec<_>>();
    for (key, value) in tables {
        let (owner, table, _) = key.coordinates();
        let owner = owner.map(InstanceId::from_u32).unwrap_or(default);
        let kind = {
            let instance = store.instance(owner);
            let module = instance.env_module();
            let table = module
                .defined_ttable_index_from_runtime(DefinedTableIndex::from_u32(table))
                .context("staged root targets a nontransactional table")?;
            module.ttables[module.ttable_index(table)]
                .ref_type
                .heap_type
                .top()
        };
        if kind == WasmHeapTopType::Any {
            let raw = match value {
                TableElementSnapshot::TxnRef(raw) => raw,
                TableElementSnapshot::GcRef(raw) if !SELECTED_IS_OFFSET => {
                    validate_native_gc_extern_root_capability(store, raw)?;
                    continue;
                }
                _ => continue,
            };
            validate_selected_extern_root_capability(store, raw)?;
            continue;
        }
        if kind != WasmHeapTopType::Extern {
            continue;
        }
        let value = match value {
            TableElementSnapshot::GcRef(raw) => GlobalSnapshot::GcRef(raw),
            TableElementSnapshot::RootedExtern { wrapper, inner } => {
                GlobalSnapshot::RootedExtern { wrapper, inner }
            }
            #[cfg(feature = "transaction-mvcc")]
            TableElementSnapshot::ExternalizedObjectRoot { wrapper, inner } => {
                GlobalSnapshot::ExternalizedObjectRoot { wrapper, inner }
            }
            #[cfg(feature = "transaction-mvcc")]
            TableElementSnapshot::NativeExternRef(identity) => {
                GlobalSnapshot::NativeExternRef(identity)
            }
            _ => continue,
        };
        validate_extern_root_capability(store, value)?;
    }
    Ok(())
}

// Table-addressed GcRef snapshots are normalized native GC words, not selected
// transaction-object handles. Preserve their established ABI discriminator.
// Offset builds keep transactional references out of GcRef slots.
fn validate_native_gc_extern_root_capability(store: &mut dyn VMStore, raw: u32) -> Result<()> {
    let abi = ObjectValueAbi::from_live_parts(
        OBJECT_VALUE_ABI_TAG_REF,
        u64::from(raw),
        OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
    )?;
    if matches!(
        object_value_from_persistent_slot_abi(store.store_opaque_mut(), abi)?,
        ObjectValue::ExternRef(_)
    ) {
        store
            .store_opaque()
            .transaction_state()
            .ensure_persistent_extern_leaf_supported()?;
    }
    Ok(())
}

fn validate_selected_extern_root_capability(
    store: &mut dyn VMStore,
    raw: TransactionRefBits,
) -> Result<()> {
    if matches!(
        transaction_snapshot_value(store.store_opaque_mut(), raw)?,
        ObjectValue::ExternRef(_)
    ) {
        store
            .store_opaque()
            .transaction_state()
            .ensure_persistent_extern_leaf_supported()?;
    }
    Ok(())
}

fn validate_extern_root_capability(store: &mut dyn VMStore, value: GlobalSnapshot) -> Result<()> {
    let raw = match value {
        GlobalSnapshot::GcRef(raw) | GlobalSnapshot::ExternalizedRef { wrapper: raw, .. } => raw,
        GlobalSnapshot::RootedExtern { wrapper, .. } => {
            rooted_extern_word(store.store_opaque_mut(), wrapper)?
        }
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::ExternalizedObjectRoot { wrapper, .. } => {
            rooted_extern_word(store.store_opaque_mut(), wrapper)?
        }
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::NativeExternRef(identity) => {
            SelectedAddressing::extern_native_for_durable_identity(
                store.store_opaque_mut(),
                identity,
            )?
        }
        _ => return Ok(()),
    };
    if raw == 0 {
        return Ok(());
    }
    let object_root = {
        let opaque = store.store_opaque_mut();
        let (state, objects) = opaque.transaction_state_and_object_table_mut();
        state.staged_extern_object_root(objects, value)?
    };
    if object_root.is_some() {
        return Ok(());
    }
    // An externalized immediate is not an object root either. Ordinary
    // externs must additionally retain their existing durable identity.
    #[cfg(all(feature = "gc", feature = "transaction"))]
    let ordinary = transaction_externalized_ref_raw(store.store_opaque(), raw)?.is_none();
    #[cfg(not(all(feature = "gc", feature = "transaction")))]
    let ordinary = true;
    if ordinary {
        let abi = ObjectValueAbi::from_live_parts(
            OBJECT_VALUE_ABI_TAG_REF,
            u64::from(raw),
            OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
        )?;
        object_value_from_persistent_slot_abi(store.store_opaque_mut(), abi)?;
    }
    store
        .store_opaque()
        .transaction_state()
        .ensure_persistent_extern_leaf_supported()?;
    Ok(())
}

#[cfg_attr(not(feature = "transaction-mvcc"), allow(dead_code))]
fn retain_native_extern_root(
    store: &mut StoreOpaque,
    raw: u32,
) -> Result<crate::runtime::transaction::NativeExternRoot> {
    let reference = {
        let mut no_gc = AutoAssertNoGc::new(&mut *store);
        ExternRef::_from_raw(&mut no_gc, raw).context("native extern root cannot be null")?
    };
    let bridge = store.transaction_extern_handle(reference)?;
    Ok(crate::runtime::transaction::NativeExternRoot {
        owner: store.id(),
        bridge: u64::from(bridge),
    })
}

fn rooted_extern_word(
    store: &mut StoreOpaque,
    root: crate::runtime::transaction::NativeExternRoot,
) -> Result<u32> {
    // Check ownership before even refreshing a registry or looking up a handle.
    ensure!(
        root.owner == store.id(),
        "native extern wrapper belongs to another Store"
    );
    let bridge = SelectedRef::from_bits(TransactionRefBits::try_from(root.bridge)?);
    SelectedAddressing::extern_native_raw(store, bridge)
}

fn stage_transaction_global_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global_index: TGlobalIndex,
    wasm_ty: WasmValType,
    snapshot: GlobalSnapshot,
) -> Result<()> {
    ensure_global_snapshot_type(snapshot, wasm_ty)?;
    #[cfg(feature = "transaction")]
    if let (GlobalSnapshot::GcRef(wrapper), WasmValType::Ref(ref_ty)) = (snapshot, wasm_ty)
        && ref_ty.is_transactional_ref()
        && ref_ty.heap_type.top() == WasmHeapTopType::Extern
    {
        let snapshot = if wrapper == 0 {
            GlobalSnapshot::GcRef(0)
        } else {
            let rooted = {
                let mut no_gc = AutoAssertNoGc::new(store.store_opaque_mut());
                ExternRef::_from_raw(&mut no_gc, wrapper)
                    .context("transactional external reference is null")?
            };
            let bridge = store.store_opaque_mut().transaction_extern_handle(rooted)?;
            let inner = transaction_externalized_ref_raw(store.store_opaque(), wrapper)?;
            if let Some(inner) = inner {
                transaction_preserve_tref_result_impl(store.store_opaque_mut(), inner)?;
            }
            if SELECTED_IS_OFFSET {
                if inner.is_none()
                    && store.instance(instance).env_module().tglobals[global_index].persistent
                {
                    let abi = ObjectValueAbi::from_live_parts(
                        OBJECT_VALUE_ABI_TAG_REF,
                        u64::from(wrapper),
                        OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
                    )?;
                    object_value_from_persistent_slot_abi(store.store_opaque_mut(), abi)?;
                }
                GlobalSnapshot::RootedExtern {
                    wrapper: crate::runtime::transaction::NativeExternRoot {
                        owner: store.store_opaque().id(),
                        bridge: u64::from(bridge),
                    },
                    inner,
                }
            } else {
                match inner {
                    Some(inner) => GlobalSnapshot::ExternalizedRef { wrapper, inner },
                    None => GlobalSnapshot::GcRef(wrapper),
                }
            }
        };
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .stage_global_owned(Some(instance), global_index.as_u32(), snapshot)?;
        return Ok(());
    }
    if !store.instance(instance).env_module().tglobals[global_index].persistent {
        if let GlobalSnapshot::TxnRef(raw) = snapshot {
            transaction_preserve_tref_result_impl(store.store_opaque_mut(), raw)?;
        }
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .stage_global_owned(Some(instance), global_index.as_u32(), snapshot)?;
        return Ok(());
    }
    if let GlobalSnapshot::TxnRef(raw) = snapshot {
        if SelectedAddressing::classify_ref(SelectedRef::from_bits(raw))? == RefClass::Persistent {
            transaction_snapshot_value(store.store_opaque_mut(), raw)?;
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .stage_global_owned(Some(instance), global_index.as_u32(), snapshot)?;
            return Ok(());
        }
        let normalized = transaction_snapshot_value(store.store_opaque_mut(), raw)?;
        let promoted_snapshot = GlobalSnapshot::TxnRef(transaction_snapshot_raw_from_object_value(
            store.store_opaque_mut(),
            normalized,
            "transactional global reference",
        )?);
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .stage_global_owned(Some(instance), global_index.as_u32(), promoted_snapshot)?;
        return Ok(());
    }

    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_global_owned(Some(instance), global_index.as_u32(), snapshot)?;
    Ok(())
}

#[cfg(feature = "transaction")]
pub(crate) fn transaction_publish_initialized_pglobals(
    store: &mut dyn VMStore,
    instance: InstanceId,
) -> Result<()> {
    let globals = store
        .instance(instance)
        .env_module()
        .tglobals
        .iter()
        .filter(|(index, _)| {
            store
                .instance(instance)
                .env_module()
                .defined_tglobal_index(*index)
                .is_some()
        })
        .map(|(index, ty)| (index, ty.wasm_ty, ty.persistent))
        .collect::<Vec<_>>();
    let mut pending = Vec::new();
    for (global, ty, persistent) in globals {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .register_global_persistence(instance, global.as_u32(), persistent);
        if !persistent {
            continue;
        }
        if store
            .store_opaque()
            .transaction_state()
            .global_has_persistent_binding(instance, global.as_u32())
        {
            continue;
        }
        let snapshot = read_global_snapshot(store, instance, global, ty)?;
        if matches!(snapshot, GlobalSnapshot::TxnRef(raw) if raw != 0)
            || matches!(snapshot, GlobalSnapshot::GcRef(raw) if raw != 0)
        {
            pending.push((global, ty, snapshot));
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let owns_transaction = store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_none();
    if owns_transaction {
        transaction_begin(store, instance)?;
    }
    let result = (|| {
        for (global, ty, snapshot) in pending {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .register_global_persistence(instance, global.as_u32(), true);
            stage_transaction_global_snapshot(store, instance, global, ty, snapshot)?;
        }
        if owns_transaction {
            transaction_commit(store, instance)?;
        }
        Ok(())
    })();
    let cleanup = abort_active_transaction_on_error(store, &result);
    combine_operation_and_cleanup_results(result, cleanup, "failed to publish initialized pglobals")
}

fn write_or_stage_transaction_global_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global_index: TGlobalIndex,
    wasm_ty: WasmValType,
    snapshot: GlobalSnapshot,
) -> Result<()> {
    let recovered = store
        .store_opaque()
        .transaction_state()
        .recovered_global_bindings
        .keys()
        .any(|key| {
            matches!(
                key,
                crate::runtime::transaction::PersistentRootKey::Global {
                    instance: owner, global_index: index,
                } if *owner == Some(instance.as_u32()) && *index == global_index.as_u32()
            )
        });
    if recovered {
        return Ok(());
    }
    if store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_some()
    {
        return stage_transaction_global_snapshot(store, instance, global_index, wasm_ty, snapshot);
    }
    write_transaction_global_snapshot_direct(store, instance, global_index, wasm_ty, snapshot)
}

fn write_transaction_global_snapshot_direct(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global_index: TGlobalIndex,
    wasm_ty: WasmValType,
    snapshot: GlobalSnapshot,
) -> Result<()> {
    ensure_global_snapshot_type(snapshot, wasm_ty)?;
    let mut global = global_definition_ptr(store, instance, global_index)?;
    write_transaction_global_snapshot(
        store.store_opaque_mut(),
        unsafe { global.as_mut() },
        wasm_ty,
        snapshot,
    )
}

fn transaction_tglobal_set_v128_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    value: *mut u8,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;

    let (owner, global_index, wasm_ty) = transaction_global(store, instance, global)?;
    let snapshot = GlobalSnapshot::V128(unsafe { *value.cast::<[u8; 16]>() });
    ensure_active_transaction(store, instance)?;
    stage_transaction_global_snapshot(store, owner, global_index, wasm_ty, snapshot)
}

fn transaction_tglobal_startup_set_v128(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    value: *mut u8,
) -> Result<()> {
    let result = transaction_tglobal_startup_set_v128_impl(store, instance, global, value);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tglobal_startup_set_v128_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
    value: *mut u8,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;

    let (owner, global_index, wasm_ty) = transaction_global(store, instance, global)?;
    let snapshot = GlobalSnapshot::V128(unsafe { *value.cast::<[u8; 16]>() });
    write_or_stage_transaction_global_snapshot(store, owner, global_index, wasm_ty, snapshot)
}

fn transaction_global(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: u32,
) -> Result<(InstanceId, TGlobalIndex, WasmValType)> {
    let global = TGlobalIndex::from_u32(global);
    let import = {
        let instance_ref = store.instance_mut(instance);
        let instance_ref = instance_ref.as_ref();
        let module = instance_ref.env_module();
        if module.defined_tglobal_index(global).is_some() {
            let ty = module.tglobals[global].clone();
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .register_global_persistence(instance, global.as_u32(), ty.persistent);
            return Ok((instance, global, ty.wasm_ty));
        }
        *instance_ref.imported_tglobal(global)
    };

    let vm::VMGlobalKind::Instance(physical_index) = import.kind else {
        bail!("transactional globals must be backed by a core Wasm instance")
    };
    let vmctx = import
        .vmctx
        .context("transactional global import is missing its owning VMContext")?;
    // SAFETY: validated instance imports contain the live VMContext of their
    // provider in the same store.
    let owner =
        unsafe { vm::Instance::vmctx_instance_id(vm::VMContext::from_opaque(vmctx.as_non_null())) };
    let owner_instance = store.instance(owner);
    let owner_module = owner_instance.env_module();
    let defined = owner_module
        .defined_tglobal_index_from_runtime(physical_index)
        .context("transactional global import refers to an ordinary global slot")?;
    let global = owner_module.tglobal_index(defined);
    let ty = owner_module.tglobals[global].clone();
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .register_global_persistence(owner, global.as_u32(), ty.persistent);
    Ok((owner, global, ty.wasm_ty))
}

fn global_snapshot_from_tag(tag: u32, value: u64) -> Result<GlobalSnapshot> {
    match tag {
        0 => Ok(GlobalSnapshot::I32(value as u32 as i32)),
        1 => Ok(GlobalSnapshot::I64(value as i64)),
        2 => Ok(GlobalSnapshot::F32(value as u32)),
        3 => Ok(GlobalSnapshot::F64(value)),
        4 => Ok(GlobalSnapshot::GcRef(u32::try_from(value)?)),
        5 => Ok(GlobalSnapshot::FuncRef(usize::try_from(value)?)),
        6 => Ok(GlobalSnapshot::TxnRef(TransactionRefBits::try_from(value)?)),
        _ => bail!("unknown transactional global value tag: {tag}"),
    }
}

fn materialize_transaction_global_snapshot(
    store: &mut StoreOpaque,
    snapshot: GlobalSnapshot,
) -> Result<GlobalSnapshot> {
    let snapshot = match snapshot {
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::SelectedExternRef(identity) => {
            SelectedAddressing::extern_native_for_durable_identity(store, identity)?;
            return Ok(GlobalSnapshot::TxnRef(
                SelectedAddressing::extern_raw_for_identity(
                    store,
                    identity,
                    "MVCC transactional global",
                )?
                .bits(),
            ));
        }

        GlobalSnapshot::RootedExtern { wrapper, inner } => {
            let raw = rooted_extern_word(store, wrapper)?;
            return Ok(match inner {
                Some(inner) => GlobalSnapshot::ExternalizedRef {
                    wrapper: raw,
                    inner,
                },
                None => GlobalSnapshot::GcRef(raw),
            });
        }
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::ExternalizedObjectRoot { wrapper, inner } => {
            let raw = rooted_extern_word(store, wrapper)?;
            GlobalSnapshot::ExternalizedObjectRef {
                wrapper: raw,
                inner,
            }
        }
        other => other,
    };
    #[cfg(feature = "transaction-mvcc")]
    {
        if let GlobalSnapshot::NativeExternRef(identity) = snapshot {
            return Ok(GlobalSnapshot::GcRef(
                SelectedAddressing::extern_native_for_durable_identity(store, identity)?,
            ));
        }
        let (object, wrapper) = match snapshot {
            GlobalSnapshot::PersistentObjectRef(object) => (object, None),
            GlobalSnapshot::ExternalizedObjectRef { wrapper, inner } => (inner, Some(wrapper)),
            other => return Ok(other),
        };
        let raw = transaction_snapshot_raw_from_object_value(
            store,
            ObjectValue::Ref(Some(object)),
            "MVCC transactional global object reference",
        )?;
        Ok(match wrapper {
            Some(wrapper) => GlobalSnapshot::ExternalizedRef {
                wrapper,
                inner: raw,
            },
            None => GlobalSnapshot::TxnRef(raw),
        })
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    Ok(snapshot)
}

/// The value a `tglobal.get` hands to Wasm. A stored reference word is
/// resolved back to its object to validate it. A version that names its
/// object by identity (`Visibility::global_version_is_identity`: an MVCC
/// pglobal version) is materialised here into that object's word, which then
/// names the object by construction (offsets: the word of the record at the
/// object's current record offset, from a frame the live segment
/// authenticated for that object or from a fresh resolution; object table:
/// the object's handle). Its identity is not looked up again. A word is a
/// name, not an access: every later use (cast, field read) checks admission
/// and resolves or authenticates the word itself.
fn live_transaction_global_snapshot_for_read(
    store: &mut dyn VMStore,
    snapshot: GlobalSnapshot,
    wasm_ty: WasmValType,
) -> Result<GlobalSnapshot> {
    // Only a multiversion visibility keeps identities. The constant guard
    // folds the check away before code generation in single-version builds,
    // which then compile exactly as before.
    let names_identity = <SelectedVisibility as Visibility>::MULTIVERSION
        && SelectedVisibility::global_version_is_identity(&snapshot);
    let snapshot = materialize_transaction_global_snapshot(store.store_opaque_mut(), snapshot)?;
    if names_identity {
        return Ok(snapshot);
    }
    if let WasmValType::Ref(ref_ty) = wasm_ty
        && ref_ty.is_transactional_ref()
        && ref_ty.heap_type.top() == WasmHeapTopType::Extern
    {
        return Ok(snapshot);
    }
    match snapshot {
        GlobalSnapshot::TxnRef(raw) => {
            transaction_snapshot_value(store.store_opaque_mut(), raw)?;
            Ok(GlobalSnapshot::TxnRef(raw))
        }
        other => Ok(other),
    }
}

fn transaction_externalized_global_snapshot(
    store: &StoreOpaque,
    wrapper: u32,
) -> Result<GlobalSnapshot> {
    if wrapper == 0 {
        return Ok(GlobalSnapshot::GcRef(0));
    }
    #[cfg(not(all(feature = "gc", feature = "transaction")))]
    {
        let _ = store;
        bail!("transactional external conversion requires GC support")
    }
    #[cfg(all(feature = "gc", feature = "transaction"))]
    {
        Ok(match transaction_externalized_ref_raw(store, wrapper)? {
            Some(inner) => GlobalSnapshot::ExternalizedRef { wrapper, inner },
            None => GlobalSnapshot::GcRef(wrapper),
        })
    }
}

fn live_transaction_gc_ref_for_read(store: &mut dyn VMStore, gc_ref: u32) -> Result<u32> {
    if gc_ref == 0 || ObjectTable::is_raw_i31_ref(u64::from(gc_ref)) {
        return Ok(gc_ref);
    }

    let store = store.store_opaque_mut();
    let (engine, gc_store, durable_refs, state, object_table) =
        store.transaction_promotion_context_mut();
    if state
        .known_object_id_for_volatile_handle(object_table, gc_ref)
        .is_some()
    {
        return Ok(gc_ref);
    }
    let promoted = {
        let mut adapter =
            StoreBackedOrdinaryGcPromotionAdapter::new(engine, gc_store, durable_refs);
        state.promote_gc_ref_for_live_transaction_ref_with_adapter(
            object_table,
            gc_ref,
            &mut adapter,
        )?
    };
    let Some(object_id) = promoted else {
        return Ok(gc_ref);
    };
    u32::try_from(state.transaction_ref_handle_for_object_id_avoiding(
        object_table,
        object_id,
        |raw| live_ref_raw_is_registered(&*durable_refs, raw),
    )?)
    .context("transaction reference cannot be returned through a native GC slot")
}

fn read_global_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: TGlobalIndex,
    ty: WasmValType,
) -> Result<GlobalSnapshot> {
    let global = global_definition_ptr(store, instance, global)?;
    let global = unsafe { global.as_ref() };
    match ty {
        WasmValType::I32 => Ok(GlobalSnapshot::I32(unsafe { *global.as_i32() })),
        WasmValType::I64 => Ok(GlobalSnapshot::I64(unsafe { *global.as_i64() })),
        WasmValType::F32 => Ok(GlobalSnapshot::F32(unsafe { *global.as_f32_bits() })),
        WasmValType::F64 => Ok(GlobalSnapshot::F64(unsafe { *global.as_f64_bits() })),
        WasmValType::V128 => Ok(GlobalSnapshot::V128(unsafe { *global.as_u128_bits() })),
        WasmValType::Ref(ref_ty) => match ref_ty.heap_type.top() {
            WasmHeapTopType::Func => Ok(GlobalSnapshot::FuncRef(unsafe {
                global.as_func_ref() as usize
            })),
            WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn => {
                if ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Any {
                    let raw = unsafe { *global.as_transaction_ref() };
                    return Ok(GlobalSnapshot::TxnRef(raw));
                }
                let raw = unsafe { global.as_gc_ref().map_or(0, VMGcRef::as_raw_u32) };
                if ref_ty.is_transactional_ref()
                    && ref_ty.heap_type.top() == WasmHeapTopType::Extern
                {
                    transaction_externalized_global_snapshot(store.store_opaque(), raw)
                } else {
                    Ok(GlobalSnapshot::GcRef(raw))
                }
            }
            WasmHeapTopType::Cont => bail!("transactional contref global is not implemented yet"),
        },
    }
}

fn global_definition_ptr(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: TGlobalIndex,
) -> Result<NonNull<vm::VMGlobalDefinition>> {
    let instance_ref = store.instance_mut(instance);
    let instance_ref = instance_ref.as_ref();
    let module = instance_ref.env_module();
    if let Some(defined) = module.defined_tglobal_index(global) {
        return Ok(instance_ref.global_ptr(module.runtime_defined_tglobal_index(defined)));
    }
    Ok(instance_ref.imported_tglobal(global).from.as_non_null())
}

fn write_global_snapshot(
    store: &mut StoreOpaque,
    global: &mut vm::VMGlobalDefinition,
    value: GlobalSnapshot,
) -> Result<()> {
    unsafe {
        match value {
            GlobalSnapshot::I32(value) => *global.as_i32_mut() = value,
            GlobalSnapshot::I64(value) => *global.as_i64_mut() = value,
            GlobalSnapshot::F32(value) => *global.as_f32_bits_mut() = value,
            GlobalSnapshot::F64(value) => *global.as_f64_bits_mut() = value,
            GlobalSnapshot::V128(value) => global.as_u128_bits_mut().copy_from_slice(&value),
            GlobalSnapshot::TxnRef(value) => *global.as_transaction_ref_mut() = value,
            GlobalSnapshot::GcRef(value) => {
                let value = VMGcRef::from_raw_u32(value);
                global.write_gc_ref(store, value.as_ref())?;
            }
            GlobalSnapshot::RootedExtern { .. } => {
                bail!("native extern root requires live materialization")
            }
            #[cfg(feature = "transaction-mvcc")]
            GlobalSnapshot::ExternalizedObjectRoot { .. } => {
                bail!("native extern root requires live materialization")
            }
            GlobalSnapshot::ExternalizedRef { wrapper, .. } => {
                let value = VMGcRef::from_raw_u32(wrapper);
                global.write_gc_ref(store, value.as_ref())?;
            }
            #[cfg(feature = "transaction-mvcc")]
            GlobalSnapshot::NativeExternRef(_) | GlobalSnapshot::SelectedExternRef(_) => {
                bail!("native extern snapshot requires live materialization")
            }
            GlobalSnapshot::FuncRef(value) => {
                *global.as_func_ref_mut() = core::ptr::with_exposed_provenance_mut(value);
            }
            #[cfg(feature = "transaction-mvcc")]
            GlobalSnapshot::PersistentObjectRef(_)
            | GlobalSnapshot::ExternalizedObjectRef { .. } => {
                bail!("persistent object snapshot requires transactional global rebinding")
            }
        }
    }
    Ok(())
}

fn write_transaction_global_snapshot(
    store: &mut StoreOpaque,
    global: &mut vm::VMGlobalDefinition,
    wasm_ty: WasmValType,
    value: GlobalSnapshot,
) -> Result<()> {
    let value = materialize_transaction_global_snapshot(store, value)?;
    ensure_global_snapshot_type(value, wasm_ty)?;
    write_global_snapshot(store, global, value)
}

fn ensure_global_snapshot_type(value: GlobalSnapshot, ty: WasmValType) -> Result<()> {
    let matches = match (value, ty) {
        (GlobalSnapshot::I32(_), WasmValType::I32)
        | (GlobalSnapshot::I64(_), WasmValType::I64)
        | (GlobalSnapshot::F32(_), WasmValType::F32)
        | (GlobalSnapshot::F64(_), WasmValType::F64)
        | (GlobalSnapshot::V128(_), WasmValType::V128) => true,
        (GlobalSnapshot::FuncRef(_), WasmValType::Ref(ref_ty)) => {
            matches!(ref_ty.heap_type.top(), WasmHeapTopType::Func)
        }
        (GlobalSnapshot::RootedExtern { .. }, WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Extern
        }
        #[cfg(feature = "transaction-mvcc")]
        (GlobalSnapshot::ExternalizedObjectRoot { .. }, WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Extern
        }
        (GlobalSnapshot::TxnRef(_), WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Any
        }
        #[cfg(feature = "transaction-mvcc")]
        (GlobalSnapshot::SelectedExternRef(_), WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Any
        }
        #[cfg(feature = "transaction-mvcc")]
        (GlobalSnapshot::NativeExternRef(_), WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Extern
        }
        (GlobalSnapshot::GcRef(_), WasmValType::Ref(ref_ty)) => {
            matches!(
                ref_ty.heap_type.top(),
                WasmHeapTopType::Any | WasmHeapTopType::Extern | WasmHeapTopType::Exn
            ) && !(ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Any)
        }
        (GlobalSnapshot::ExternalizedRef { .. }, WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Extern
        }
        #[cfg(feature = "transaction-mvcc")]
        (GlobalSnapshot::ExternalizedObjectRef { .. }, WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Extern
        }
        #[cfg(feature = "transaction-mvcc")]
        (GlobalSnapshot::PersistentObjectRef(_), WasmValType::Ref(ref_ty)) => {
            ref_ty.is_transactional_ref() && ref_ty.heap_type.top() == WasmHeapTopType::Any
        }
        _ => false,
    };
    ensure!(
        matches,
        "transactional global value tag does not match global type"
    );
    Ok(())
}

fn global_snapshot_bytes(value: GlobalSnapshot) -> Result<Vec<u8>> {
    Ok(match value {
        GlobalSnapshot::RootedExtern { .. } => {
            bail!("native extern root requires live materialization")
        }
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::ExternalizedObjectRoot { .. } => {
            bail!("native extern root requires live materialization")
        }
        GlobalSnapshot::I32(value) => value.to_ne_bytes().to_vec(),
        GlobalSnapshot::I64(value) => value.to_ne_bytes().to_vec(),
        GlobalSnapshot::F32(value) => value.to_ne_bytes().to_vec(),
        GlobalSnapshot::F64(value) => value.to_ne_bytes().to_vec(),
        GlobalSnapshot::V128(value) => value.to_vec(),
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::NativeExternRef(_) | GlobalSnapshot::SelectedExternRef(_) => {
            bail!("native extern snapshot requires live materialization")
        }
        GlobalSnapshot::GcRef(value) => value.to_ne_bytes().to_vec(),
        GlobalSnapshot::TxnRef(value) => value.to_ne_bytes().to_vec(),
        GlobalSnapshot::ExternalizedRef { wrapper, .. } => wrapper.to_ne_bytes().to_vec(),
        GlobalSnapshot::FuncRef(value) => value.to_ne_bytes().to_vec(),
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::PersistentObjectRef(_) | GlobalSnapshot::ExternalizedObjectRef { .. } => {
            bail!("persistent object snapshot requires transactional global rebinding")
        }
    })
}

fn transaction_tmemory_load(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    addr: u64,
    offset: u64,
    len: u32,
) -> Result<*mut u8> {
    let result = transaction_tmemory_load_impl(store, instance, memory, addr, offset, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_load_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    addr: u64,
    offset: u64,
    len: u32,
) -> Result<*mut u8> {
    let effective = checked_tmemory_effective_address(addr, offset)?;
    let len = usize::try_from(len).context("tmemory access length overflow")?;
    flush_pending_tmemory_store(store, instance)?;
    let (memory_index, snapshot) =
        collect_defined_tmemory_snapshot(store, instance, memory, effective, len)?;
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;

    let bytes = store
        .store_opaque_mut()
        .transaction_state_mut()
        .read_tmemory_owned_from_snapshot(
            owner_instance_key,
            memory_index.as_u32(),
            effective,
            len,
            &snapshot,
        )?;
    let bytes = reread_registered_tmemory(
        store,
        instance,
        memory,
        effective,
        len,
        owner_instance_key,
        bytes,
    )?;
    Ok(store
        .store_opaque_mut()
        .transaction_state_mut()
        .set_scratch(bytes))
}

/// See `TransactionState::rereads_tmemory_after_registration`.
fn reread_registered_tmemory(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    effective: u64,
    len: usize,
    owner_instance_key: Option<InstanceId>,
    bytes: Vec<u8>,
) -> Result<Vec<u8>> {
    if !store
        .store_opaque()
        .transaction_state()
        .rereads_tmemory_after_registration()
    {
        return Ok(bytes);
    }
    let (memory_index, fresh) =
        collect_defined_tmemory_snapshot(store, instance, memory, effective, len)?;
    store.store_opaque().transaction_state().tmemory_bytes_from_snapshot(
        owner_instance_key,
        memory_index.as_u32(),
        effective,
        len,
        &fresh,
    )
}

fn transaction_tmemory_store(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    addr: u64,
    offset: u64,
    len: u32,
) -> Result<*mut u8> {
    let result = transaction_tmemory_store_impl(store, instance, memory, addr, offset, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_store_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    addr: u64,
    offset: u64,
    len: u32,
) -> Result<*mut u8> {
    let effective = checked_tmemory_effective_address(addr, offset)?;
    let len = usize::try_from(len).context("tmemory access length overflow")?;
    flush_pending_tmemory_store(store, instance)?;
    let (memory_index, snapshot) =
        collect_defined_tmemory_snapshot(store, instance, memory, effective, len)?;
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;

    let bytes = store
        .store_opaque_mut()
        .transaction_state_mut()
        .read_tmemory_owned_from_snapshot(
            owner_instance_key,
            memory_index.as_u32(),
            effective,
            len,
            &snapshot,
        )?;
    let bytes = reread_registered_tmemory(
        store,
        instance,
        memory,
        effective,
        len,
        owner_instance_key,
        bytes,
    )?;
    let state = store.store_opaque_mut().transaction_state_mut();
    state.set_tmemory_store_scratch(
        instance,
        owner_instance_key,
        memory_index.as_u32(),
        effective,
        bytes,
    )
}

fn transaction_tmemory_size(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
) -> Result<*mut u8> {
    let result = transaction_tmemory_size_impl(store, instance, memory);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_size_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
) -> Result<*mut u8> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let memory_index = resolve_defined_tmemory_index(store, instance, memory)?;
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;
    let pages = visible_tmemory_pages(store, instance, owner_instance_key, memory_index)?;
    Ok(usize::try_from(pages).context("transactional memory size overflow")? as *mut u8)
}

fn transaction_tmemory_grow(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    delta: u64,
) -> Result<Option<AllocationSize>> {
    let result = transaction_tmemory_grow_impl(store, instance, memory, delta);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_grow_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    delta: u64,
) -> Result<Option<AllocationSize>> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let memory_index = resolve_defined_tmemory_index(store, instance, memory)?;
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;
    let previous_pages = visible_tmemory_pages(store, instance, owner_instance_key, memory_index)?;
    let Some(new_pages) = previous_pages.checked_add(delta) else {
        return Ok(None);
    };
    let can_grow = {
        let instance_ref = store.instance_mut(instance);
        let instance_ref = instance_ref.as_ref();
        let tmemory = instance_ref
            .get_tmemory(memory_index)
            .context("transactional memory operation targeted non-transactional memory")?;
        tmemory.can_grow_to_pages(new_pages)
    };
    if !can_grow {
        return Ok(None);
    }
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_memory_size_owned(owner_instance_key, memory_index.as_u32(), new_pages)?;
    Ok(Some(AllocationSize(
        usize::try_from(previous_pages).context("tmemory previous size overflow")?,
    )))
}

fn transaction_tmemory_fill(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    dst: u64,
    val: u32,
    len: u64,
) -> Result<()> {
    let result = transaction_tmemory_fill_impl(store, instance, memory, dst, val, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_fill_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    dst: u64,
    val: u32,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let len = usize::try_from(len).context("tmemory fill length overflow")?;
    let (memory_index, snapshot) =
        collect_defined_tmemory_snapshot(store, instance, memory, dst, len)?;
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;
    let bytes = alloc::vec![val as u8; len];
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_tmemory_write_owned_from_snapshot(
            owner_instance_key,
            memory_index.as_u32(),
            dst,
            &bytes,
            &snapshot,
        )
}

fn transaction_tmemory_copy(
    store: &mut dyn VMStore,
    dst_instance: InstanceId,
    dst_memory: u32,
    src_vmctx: *mut u8,
    src_memory: u32,
    dst: u64,
    src: u64,
    len: u64,
) -> Result<()> {
    let result = transaction_tmemory_copy_impl(
        store,
        dst_instance,
        dst_memory,
        src_vmctx,
        src_memory,
        dst,
        src,
        len,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_copy_impl(
    store: &mut dyn VMStore,
    dst_instance: InstanceId,
    dst_memory: u32,
    src_vmctx: *mut u8,
    src_memory: u32,
    dst: u64,
    src: u64,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, dst_instance)?;
    ensure_active_transaction(store, dst_instance)?;
    let src_vmctx = NonNull::new(src_vmctx.cast::<vm::VMContext>())
        .context("tmemory.copy source VMContext is null")?;
    // SAFETY: compiled Wasm passes the live VMContext selected by the source
    // transactional-memory operand.
    let src_instance = unsafe { vm::Instance::vmctx_instance_id(src_vmctx) };
    let len = usize::try_from(len).context("tmemory copy length overflow")?;
    let (src_memory_index, src_snapshot) =
        collect_defined_tmemory_snapshot(store, src_instance, src_memory, src, len)?;
    let src_owner_instance_key =
        tmemory_transaction_owner_key(store, src_instance, src_memory_index)?;
    let bytes = store
        .store_opaque_mut()
        .transaction_state_mut()
        .read_tmemory_owned_from_snapshot(
            src_owner_instance_key,
            src_memory_index.as_u32(),
            src,
            len,
            &src_snapshot,
        )?;
    let bytes = reread_registered_tmemory(
        store,
        src_instance,
        src_memory,
        src,
        len,
        src_owner_instance_key,
        bytes,
    )?;
    let (dst_memory_index, dst_snapshot) =
        collect_defined_tmemory_snapshot(store, dst_instance, dst_memory, dst, len)?;
    let dst_owner_instance_key =
        tmemory_transaction_owner_key(store, dst_instance, dst_memory_index)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_tmemory_write_owned_from_snapshot(
            dst_owner_instance_key,
            dst_memory_index.as_u32(),
            dst,
            &bytes,
            &dst_snapshot,
        )
}

fn transaction_tmemory_init(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    dst: u64,
    src: u64,
    len: u64,
    data: *mut u8,
    data_len: u64,
    data_index: u32,
) -> Result<()> {
    let result = transaction_tmemory_init_impl(
        store, instance, memory, dst, src, len, data, data_len, data_index,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tmemory_init_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    dst: u64,
    src: u64,
    len: u64,
    data: *mut u8,
    data_len: u64,
    data_index: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let len = usize::try_from(len).context("tmemory init length overflow")?;
    let (memory_index, snapshot) =
        collect_defined_tmemory_snapshot(store, instance, memory, dst, len)?;
    let data_len = visible_tdata_len(store, instance, data_index, data_len)?;
    let src = usize::try_from(src).context("tmemory init source offset overflow")?;
    let src_end = src
        .checked_add(len)
        .context("tmemory init source range overflow")?;
    ensure!(
        src <= data_len && src_end <= data_len,
        "out of bounds tmemory access: data source range {src}..{src_end} exceeds segment length {data_len}"
    );
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;
    let data = unsafe { data.add(src) };
    let bytes = unsafe { core::slice::from_raw_parts(data.cast_const(), len) };
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_tmemory_write_owned_from_snapshot(
            owner_instance_key,
            memory_index.as_u32(),
            dst,
            bytes,
            &snapshot,
        )
}

fn transaction_tmemory_static_init(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    dst: u64,
    len: u64,
    data: *mut u8,
    data_len: u64,
) -> Result<()> {
    if store
        .store_opaque()
        .transaction_config()
        .has_existing_tmemory_backing()
    {
        return Ok(());
    }
    let len = usize::try_from(len).context("tmemory static init length overflow")?;
    let data_len = usize::try_from(data_len).context("tmemory static init data length overflow")?;
    ensure!(
        len <= data_len,
        "out of bounds tmemory access: data range 0..{len} exceeds segment length {data_len}"
    );
    let dst = usize::try_from(dst).context("tmemory static init destination offset overflow")?;
    let memory_index = resolve_defined_tmemory_index(store, instance, memory)?;
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(data.cast_const(), len) }
    };
    let mut instance_ref = store.instance_mut(instance);
    let Some(tmemory) = instance_ref.as_mut().get_tmemory_mut(memory_index) else {
        bail!("transactional memory operation targeted non-transactional memory");
    };
    tmemory.commit_range(dst, bytes)
}

/// Copies committed transactional-memory bytes for host APIs and diagnostics.
pub(crate) fn transactional_memory_host_read(
    store: &StoreOpaque,
    instance: InstanceId,
    memory: DefinedMemoryIndex,
    range: core::ops::Range<usize>,
) -> Result<Vec<u8>> {
    let instance_ref = store.instance(instance);
    let module = instance_ref.env_module();
    let defined = module
        .defined_tmemory_index_from_runtime(memory)
        .context("transactional memory handle refers to an ordinary memory slot")?;
    let memory = module.tmemory_index(defined);
    let tmemory = instance_ref
        .get_tmemory(memory)
        .context("transactional memory handle has no sidecar storage")?;
    tmemory.read_committed(range)
}

/// Applies a host write through the same staging and commit path as `tstore`.
pub(crate) fn transactional_memory_host_write(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: DefinedMemoryIndex,
    dst: u64,
    bytes: &[u8],
) -> Result<()> {
    let began = begin_transaction_constructor_boundary(store)?;
    let operation = (|| {
        let (memory_index, snapshot) =
            collect_defined_tmemory_snapshot(store, instance, memory.as_u32(), dst, bytes.len())?;
        let owner = tmemory_transaction_owner_key(store, instance, memory_index)?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .stage_tmemory_write_owned_from_snapshot(
                owner,
                memory_index.as_u32(),
                dst,
                bytes,
                &snapshot,
            )
    })();
    if operation.is_err() {
        let _ = abort_active_transaction_on_error(store, &operation);
    }
    operation?;
    if began {
        let result = transaction_commit_impl(store, instance);
        let _ = abort_active_transaction_on_error(store, &result);
        result?;
    }
    Ok(())
}

/// Applies a host grow through the same staged size and commit path as
/// `tmemory.grow`.
pub(crate) fn transactional_memory_host_grow(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: DefinedMemoryIndex,
    delta: u64,
) -> Result<Option<u64>> {
    let began = begin_transaction_constructor_boundary(store)?;
    let operation = transaction_tmemory_grow_impl(store, instance, memory.as_u32(), delta)
        .and_then(|size| {
            size.map(|size| {
                u64::try_from(size.0).context("transactional memory page count overflow")
            })
            .transpose()
        });
    if operation.is_err() {
        let _ = abort_active_transaction_on_error(store, &operation);
    }
    let previous = operation?;
    if began {
        let result = transaction_commit_impl(store, instance);
        let _ = abort_active_transaction_on_error(store, &result);
        result?;
    }
    Ok(previous)
}

fn transaction_tdata_drop(store: &mut dyn VMStore, instance: InstanceId, data: u32) -> Result<()> {
    let result = transaction_tdata_drop_impl(store, instance, data);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tdata_drop_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    data: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_tdata_drop_owned(Some(instance), data)?;
    Ok(())
}

fn visible_tdata_len(
    store: &mut dyn VMStore,
    instance: InstanceId,
    data: u32,
    physical_len: u64,
) -> Result<usize> {
    let physical_len = usize::try_from(physical_len).context("tdata length overflow")?;
    let dropped = store
        .store_opaque_mut()
        .transaction_state_mut()
        .acquire_tdata_read_owned(Some(instance), data)?;
    Ok(if dropped { 0 } else { physical_len })
}

fn visible_telem_len(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem: u32,
    physical_len: u64,
) -> Result<usize> {
    let physical_len = usize::try_from(physical_len).context("telem length overflow")?;
    let dropped = store
        .store_opaque_mut()
        .transaction_state_mut()
        .acquire_telem_read_owned(Some(instance), elem)?;
    Ok(if dropped { 0 } else { physical_len })
}

fn transaction_telem_drop(store: &mut dyn VMStore, instance: InstanceId, elem: u32) -> Result<()> {
    let result = transaction_telem_drop_impl(store, instance, elem);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_telem_drop_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_telem_drop_owned(Some(instance), elem)?;
    Ok(())
}

fn transaction_ttable_get(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
) -> Result<*mut u8> {
    let result = transaction_ttable_get_impl(store, instance, table, index);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn table_element_snapshot_from_raw(
    element_type: TableElementType,
    value: *mut u8,
) -> Result<TableElementSnapshot> {
    Ok(match element_type {
        TableElementType::Func => TableElementSnapshot::FuncRef(value.addr()),
        TableElementType::GcRef => TableElementSnapshot::GcRef(
            u32::try_from(value.addr())
                .context("transactional table GC reference does not fit u32")?,
        ),
        #[cfg(feature = "transaction-address-offset")]
        TableElementType::TransactionRef => {
            TableElementSnapshot::TxnRef(value.addr() as TransactionRefBits)
        }
        TableElementType::Cont => bail!("transactional contref table is not implemented yet"),
    })
}

fn transaction_table_snapshot_from_raw(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    value: *mut u8,
) -> Result<TableElementSnapshot> {
    let table_index = DefinedTableIndex::from_u32(table);
    let mut store_no_gc = AutoAssertNoGc::new(store.store_opaque_mut());
    let (_gc_store, _registry, instance_ref) =
        store_no_gc.optional_gc_store_and_registry_and_instance_mut(instance);
    let table_ref = instance_ref.get_defined_table(table_index);
    table_element_snapshot_from_raw(table_ref.element_type(), value)
}

fn normalize_persistent_table_snapshot(
    store: &mut StoreOpaque,
    snapshot: TableElementSnapshot,
) -> Result<TableElementSnapshot> {
    SelectedAddressing::refresh_extern_bindings(store)?;
    if let TableElementSnapshot::TxnRef(raw) = snapshot {
        // Validation resolves Store extern bridge IDs to native externs, but
        // the table retains the original selected word across calls.
        transaction_snapshot_value(store, raw)?;
        return Ok(snapshot);
    }
    let TableElementSnapshot::GcRef(gc_ref) = snapshot else {
        return Ok(snapshot);
    };
    if SELECTED_IS_OFFSET {
        if gc_ref == 0 {
            return Ok(snapshot);
        }
        let inner = transaction_externalized_ref_raw(store, gc_ref)?;
        if let Some(inner) = inner {
            transaction_preserve_tref_result_impl(store, inner)?;
        } else {
            let abi = ObjectValueAbi::from_live_parts(
                OBJECT_VALUE_ABI_TAG_REF,
                u64::from(gc_ref),
                OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
            )?;
            object_value_from_persistent_slot_abi(store, abi)?;
        }
        let reference = {
            let mut no_gc = AutoAssertNoGc::new(&mut *store);
            ExternRef::_from_raw(&mut no_gc, gc_ref).context("native extern table root is null")?
        };
        let bridge = store.transaction_extern_handle(reference)?;
        return Ok(TableElementSnapshot::RootedExtern {
            wrapper: crate::runtime::transaction::NativeExternRoot {
                owner: store.id(),
                bridge: u64::from(bridge),
            },
            inner,
        });
    }
    {
        #[cfg(feature = "transaction")]
        let gc_ref = {
            let mut gc_ref = gc_ref;
            if let Some(reference) = store.transaction_extern_for_handle(gc_ref.into()) {
                let mut no_gc = AutoAssertNoGc::new(store);
                gc_ref = reference._to_raw(&mut no_gc)?;
            }
            if gc_ref != 0 && !ObjectTable::is_raw_i31_ref(u64::from(gc_ref)) {
                let is_native_transaction_ref = {
                    let (durable_refs, state, object_table) =
                        store.transaction_durable_refs_state_and_object_table_mut();
                    durable_refs.resolve_extern_ref(gc_ref).is_some()
                        || state
                            .known_object_id_for_volatile_handle(object_table, gc_ref)
                            .is_some()
                };
                if !is_native_transaction_ref
                    && let Some(inner) = transaction_externalized_ref_raw(store, gc_ref)?
                {
                    gc_ref = u32::try_from(inner)
                        .context("wide transaction reference requires a transaction table slot")?;
                }
            }
            gc_ref
        };
        let abi = ObjectValueAbi::from_live_parts(
            OBJECT_VALUE_ABI_TAG_REF,
            u64::from(gc_ref),
            OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
        )?;
        let value = object_value_from_persistent_slot_abi(store, abi)?;
        Ok(TableElementSnapshot::GcRef(
            u32::try_from(transaction_snapshot_raw_from_object_value(
                store,
                value,
                "transactional table GC reference",
            )?)
            .context("native GC table reference does not fit u32")?,
        ))
    }
}

fn transaction_snapshot_value(
    store: &mut StoreOpaque,
    raw: TransactionRefBits,
) -> Result<ObjectValue> {
    match SelectedAddressing::classify_ref(SelectedRef::from_bits(raw))? {
        RefClass::Null => return Ok(ObjectValue::Ref(None)),
        RefClass::I31(value) => return Ok(ObjectValue::I31(value)),
        RefClass::Extern(_) => {
            return SelectedAddressing::extern_ref_value(store, SelectedRef::from_bits(raw));
        }
        RefClass::Persistent | RefClass::Volatile(_) => {}
    }
    let (state, objects) = store.transaction_state_and_object_table_mut();
    Ok(ObjectValue::Ref(Some(
        state.object_id_for_transaction_ref_handle(objects, raw)?,
    )))
}

fn transaction_snapshot_raw_from_object_value(
    store: &mut StoreOpaque,
    value: ObjectValue,
    context: &str,
) -> Result<TransactionRefBits> {
    if let ObjectValue::ExternRef(identity) = value {
        return SelectedAddressing::extern_raw_for_identity(store, identity, context)
            .map(RefWord::bits);
    }
    let (durable_refs, state, objects) =
        store.transaction_durable_refs_state_and_object_table_mut();
    match value {
        ObjectValue::Ref(Some(object)) => {
            state.transaction_ref_handle_for_object_id_avoiding(objects, object, |raw| {
                live_ref_raw_is_registered(durable_refs, raw)
            })
        }
        ObjectValue::Ref(None) => Ok(0),
        ObjectValue::I31(value) => TransactionRefBits::try_from(ObjectTable::encode_raw_i31_ref(
            value,
        ))
        .with_context(|| format!("{context} i31 reference does not fit the transaction ABI")),
        _ => bail!("{context} did not normalize to a transaction reference"),
    }
}

fn materialize_transaction_table_snapshot(
    store: &mut StoreOpaque,
    snapshot: TableElementSnapshot,
) -> Result<TableElementSnapshot> {
    let snapshot = match snapshot {
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::SelectedExternRef(identity) => {
            SelectedAddressing::extern_native_for_durable_identity(store, identity)?;
            return Ok(TableElementSnapshot::TxnRef(
                SelectedAddressing::extern_raw_for_identity(
                    store,
                    identity,
                    "MVCC transactional table",
                )?
                .bits(),
            ));
        }

        TableElementSnapshot::RootedExtern { wrapper, .. } => {
            return Ok(TableElementSnapshot::GcRef(rooted_extern_word(
                store, wrapper,
            )?));
        }
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::ExternalizedObjectRoot { wrapper, .. } => {
            return Ok(TableElementSnapshot::GcRef(rooted_extern_word(
                store, wrapper,
            )?));
        }
        other => other,
    };
    #[cfg(feature = "transaction-mvcc")]
    {
        if let TableElementSnapshot::NativeExternRef(identity) = snapshot {
            return Ok(TableElementSnapshot::GcRef(
                SelectedAddressing::extern_native_for_durable_identity(store, identity)?,
            ));
        }
        let TableElementSnapshot::PersistentObjectRef(object) = snapshot else {
            return Ok(snapshot);
        };
        let raw = transaction_snapshot_raw_from_object_value(
            store,
            ObjectValue::Ref(Some(object)),
            "MVCC transactional table object reference",
        )?;
        // Object-table elements are handles in GcRef slots.
        if SELECTED_IS_OFFSET {
            Ok(TableElementSnapshot::TxnRef(raw))
        } else {
            Ok(TableElementSnapshot::GcRef(
                u32::try_from(raw).context("transactional table handle does not fit u32")?,
            ))
        }
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    Ok(snapshot)
}

fn table_element_snapshot_to_raw(value: TableElementSnapshot) -> *mut u8 {
    match value {
        TableElementSnapshot::RootedExtern { .. } => {
            unreachable!("native extern root requires materialization")
        }
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::ExternalizedObjectRoot { .. } => {
            unreachable!("native extern root requires materialization")
        }
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::NativeExternRef(_) | TableElementSnapshot::SelectedExternRef(_) => {
            unreachable!("native extern snapshot requires live materialization")
        }
        TableElementSnapshot::FuncRef(value) => core::ptr::with_exposed_provenance_mut(value),
        TableElementSnapshot::GcRef(value) => {
            core::ptr::with_exposed_provenance_mut(usize::try_from(value).unwrap())
        }
        TableElementSnapshot::TxnRef(value) => core::ptr::with_exposed_provenance_mut(
            usize::try_from(value).expect("transaction table reference requires a 64-bit host"),
        ),
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::PersistentObjectRef(_) => {
            unreachable!("MVCC table identity requires live materialization")
        }
    }
}

fn live_transaction_table_snapshot_for_read(
    store: &mut dyn VMStore,
    snapshot: TableElementSnapshot,
) -> Result<TableElementSnapshot> {
    let snapshot = materialize_transaction_table_snapshot(store.store_opaque_mut(), snapshot)?;
    if let TableElementSnapshot::TxnRef(raw) = snapshot {
        transaction_snapshot_value(store.store_opaque_mut(), raw)?;
        return Ok(snapshot);
    }
    #[cfg(feature = "transaction-address-offset")]
    return Ok(snapshot);
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        let TableElementSnapshot::GcRef(gc_ref) = snapshot else {
            return Ok(snapshot);
        };
        Ok(TableElementSnapshot::GcRef(
            live_transaction_gc_ref_for_read(store, gc_ref)?,
        ))
    }
}

fn stage_transaction_table_element_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    snapshot: TableElementSnapshot,
) -> Result<()> {
    ensure_transaction_table_index_in_bounds(store, instance, table, index)?;
    let snapshot = normalize_persistent_table_snapshot(store.store_opaque_mut(), snapshot)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .stage_table_element_owned(Some(instance), table, index, snapshot)?;
    Ok(())
}

fn write_or_stage_transaction_table_element_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    snapshot: TableElementSnapshot,
    publish: bool,
) -> Result<()> {
    if store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_some()
    {
        return stage_transaction_table_element_snapshot(store, instance, table, index, snapshot);
    }
    // Under MVCC a published write outside a transaction is its own commit,
    // so snapshots see it at a commit timestamp.
    if <SelectedVisibility as Visibility>::MULTIVERSION && publish {
        begin_transaction_constructor_boundary(store)?;
        stage_transaction_table_element_snapshot(store, instance, table, index, snapshot)?;
        return <SelectedVisibility as CommitDriver>::commit(store, instance);
    }
    write_table_element_snapshot(store, instance, table, index, snapshot)
}

fn write_table_element_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    value: TableElementSnapshot,
) -> Result<()> {
    let value = materialize_transaction_table_snapshot(store.store_opaque_mut(), value)?;
    ensure_defined_table_index_in_bounds(store, instance, table, index)?;
    let table_index = DefinedTableIndex::from_u32(table);
    let mut store = AutoAssertNoGc::new(store.store_opaque_mut());
    let (gc_store, _registry, instance_ref) =
        store.optional_gc_store_and_registry_and_instance_mut(instance);
    let table_ref = instance_ref.get_defined_table(table_index);
    match (table_ref.element_type(), value) {
        (TableElementType::Func, TableElementSnapshot::FuncRef(value)) => {
            let ptr = core::ptr::with_exposed_provenance_mut::<vm::VMFuncRef>(value);
            table_ref.set_func(index, NonNull::new(ptr))?;
        }
        (TableElementType::GcRef, TableElementSnapshot::GcRef(value)) => {
            if SELECTED_IS_OFFSET {
                table_ref.set_gc_ref(gc_store, index, VMGcRef::from_raw_u32(value).as_ref())?;
            } else {
                table_ref.set_transaction_ref_raw(index, TransactionRefBits::from(value))?;
            }
        }
        #[cfg(feature = "transaction-address-offset")]
        (TableElementType::TransactionRef, TableElementSnapshot::TxnRef(value)) => {
            table_ref.set_transaction_ref_raw(index, value)?;
        }
        (TableElementType::Cont, _) => bail!("transactional contref table is not implemented yet"),
        _ => bail!("transactional table element kind does not match table element type"),
    }
    Ok(())
}

fn transaction_ttable_get_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
) -> Result<*mut u8> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let visible_size = transaction_table_size_for_bounds(store, instance, table)?;
    if index >= visible_size {
        bail!(Trap::TableOutOfBounds);
    }
    let (staged, visibility) = {
        let state = store.store_opaque_mut().transaction_state_mut();
        state.acquire_table_granule_read_owned(Some(instance), table, index, 0)?;
        (
            state.staged_table_element_owned(Some(instance), table, index),
            state.active_visibility_read_context()?,
        )
    };
    if let Some(value) = staged {
        let value = live_transaction_table_snapshot_for_read(store, value)?;
        return Ok(table_element_snapshot_to_raw(value));
    }
    let snapshot_visible_size = snapshot_visible_ttable_size(store, instance, table)?;
    ensure!(
        index < snapshot_visible_size,
        "transactional table overlay is missing staged element {index} in grown table"
    );
    let granule_index = index / TableGranuleSnapshot::ELEMENT_CAPACITY;
    let granule = GranuleId::TTable {
        instance: Some(instance.as_u32()),
        table_index: table,
        granule_index,
    };
    let visible = visibility.read_table(granule, || {
        collect_current_table_granule(store, instance, table, granule_index, snapshot_visible_size)
    })?;
    let mut elements = visible.into_elements();
    let granule_start = granule_index
        .checked_mul(TableGranuleSnapshot::ELEMENT_CAPACITY)
        .context("ttable granule start overflow")?;
    let remaining = snapshot_visible_size
        .checked_sub(granule_start)
        .context("snapshot-visible table granule starts beyond table size")?;
    let expected_len = usize::try_from(remaining.min(TableGranuleSnapshot::ELEMENT_CAPACITY))
        .context("snapshot-visible table granule length does not fit host usize")?;
    ensure!(
        elements.len() == expected_len,
        "snapshot-visible table granule length mismatch: expected {expected_len} elements, got {}",
        elements.len()
    );
    {
        let state = store.store_opaque_mut().transaction_state_mut();
        for (offset, element) in elements.iter_mut().enumerate() {
            let element_index = granule_start
                .checked_add(u64::try_from(offset).unwrap())
                .context("ttable element index overflow")?;
            if let Some(staged) =
                state.staged_table_element_owned(Some(instance), table, element_index)
            {
                *element = staged;
            }
        }
    }
    let offset = usize::try_from(index - granule_start).unwrap();
    let value = elements
        .get(offset)
        .copied()
        .context("snapshot-visible table granule is missing an in-bounds element")?;
    let value = live_transaction_table_snapshot_for_read(store, value)?;
    Ok(table_element_snapshot_to_raw(value))
}

fn transaction_ttable_set(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    value: *mut u8,
) -> Result<()> {
    let result = transaction_ttable_set_impl(store, instance, table, index, value);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_set_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    value: *mut u8,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let snapshot = transaction_table_snapshot_from_raw(store, instance, table, value)?;
    stage_transaction_table_element_snapshot(store, instance, table, index, snapshot)
}

fn transaction_ttable_startup_set(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    value: *mut u8,
    imported: u32,
) -> Result<()> {
    let result =
        transaction_ttable_startup_set_impl(store, instance, table, index, value, imported);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_startup_set_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
    value: *mut u8,
    imported: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    let snapshot = transaction_table_snapshot_from_raw(store, instance, table, value)?;
    write_or_stage_transaction_table_element_snapshot(
        store,
        instance,
        table,
        index,
        snapshot,
        imported != 0,
    )
}

fn transaction_ttable_startup_fill(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
    value: *mut u8,
    imported: u32,
) -> Result<()> {
    let result =
        transaction_ttable_startup_fill_impl(store, instance, table, start, len, value, imported);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_startup_fill_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
    value: *mut u8,
    imported: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_transaction_table_range_in_bounds(store, instance, table, start, len)?;
    let snapshot = transaction_table_snapshot_from_raw(store, instance, table, value)?;
    if store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_some()
    {
        let snapshot = normalize_persistent_table_snapshot(store.store_opaque_mut(), snapshot)?;
        for element_index in start..start + len {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .stage_table_element_owned(Some(instance), table, element_index, snapshot)?;
        }
        return Ok(());
    }
    for element_index in start..start + len {
        write_or_stage_transaction_table_element_snapshot(
            store,
            instance,
            table,
            element_index,
            snapshot,
            imported != 0,
        )?;
    }
    Ok(())
}

fn transaction_ttable_startup_check_range(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    let result = transaction_ttable_startup_check_range_impl(store, instance, table, start, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_startup_check_range_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_transaction_table_range_in_bounds(store, instance, table, start, len)
}

fn transaction_ttable_read_range(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    let result = transaction_ttable_read_range_impl(store, instance, table, start, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_read_range_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure_transaction_table_range_in_bounds(store, instance, table, start, len)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .acquire_table_granule_read_range_owned(Some(instance), table, start, len, 0)?;
    Ok(())
}

fn transaction_ttable_write_range(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    let result = transaction_ttable_write_range_impl(store, instance, table, start, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_write_range_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure_transaction_table_range_in_bounds(store, instance, table, start, len)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .acquire_table_granule_write_range_owned(Some(instance), table, start, len, 0)?;
    Ok(())
}

fn transaction_ttable_copy(
    store: &mut dyn VMStore,
    instance: InstanceId,
    dst_table: u32,
    src_table: u32,
    dst: u64,
    src: u64,
    len: u64,
) -> Result<()> {
    let result = transaction_ttable_copy_impl(store, instance, dst_table, src_table, dst, src, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_copy_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    dst_table: u32,
    src_table: u32,
    dst: u64,
    src: u64,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure_transaction_table_range_in_bounds(store, instance, src_table, src, len)?;
    ensure_transaction_table_range_in_bounds(store, instance, dst_table, dst, len)?;
    let mut values = Vec::with_capacity(usize::try_from(len)?);
    for offset in 0..len {
        values.push(transaction_ttable_get_impl(
            store,
            instance,
            src_table,
            src.checked_add(offset)
                .context("ttable.copy source overflow")?,
        )?);
    }
    for (offset, value) in values.into_iter().enumerate() {
        transaction_ttable_set_impl(
            store,
            instance,
            dst_table,
            dst.checked_add(u64::try_from(offset)?)
                .context("ttable.copy destination overflow")?,
            value,
        )?;
    }
    Ok(())
}

fn transaction_ttable_init(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    elem: u32,
    elem_index: u32,
    dst: u64,
    src: u64,
    len: u64,
) -> Result<()> {
    let result =
        transaction_ttable_init_impl(store, instance, table, elem, elem_index, dst, src, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_init_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    elem: u32,
    elem_index: u32,
    dst: u64,
    src: u64,
    len: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure_transaction_table_range_in_bounds(store, instance, table, dst, len)?;
    let src = usize::try_from(src).context("ttable.init source does not fit host usize")?;
    let len = usize::try_from(len).context("ttable.init length does not fit host usize")?;
    if elem == u32::MAX {
        let _ = visible_telem_len(store, instance, elem_index, 0)?;
        ensure!(src == 0 && len == 0, "out of bounds table access");
        return Ok(());
    }
    let physical_len = {
        let mut instance_ref = store.instance_mut(instance);
        instance_ref
            .as_mut()
            .passive_telement_segment(PassiveTElemIndex::from_u32(elem))
            .len()
    };
    let visible_len = visible_telem_len(store, instance, elem_index, u64::try_from(physical_len)?)?;
    let values = {
        let mut instance_ref = store.instance_mut(instance);
        let segment = instance_ref
            .as_mut()
            .passive_telement_segment(PassiveTElemIndex::from_u32(elem));
        let end = src
            .checked_add(len)
            .context("ttable.init element range overflow")?;
        ensure!(end <= visible_len, "out of bounds table access");
        segment[src..end]
            .iter()
            .map(|value| value.get_funcref().cast::<u8>())
            .collect::<Vec<_>>()
    };
    for (offset, value) in values.into_iter().enumerate() {
        transaction_ttable_set_impl(
            store,
            instance,
            table,
            dst.checked_add(u64::try_from(offset)?)
                .context("ttable.init destination overflow")?,
            value,
        )?;
    }
    Ok(())
}

fn transaction_ttable_size(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
) -> Result<*mut u8> {
    let result = transaction_ttable_size_impl(store, instance, table);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_size_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
) -> Result<*mut u8> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let size = visible_ttable_size(store, instance, table)?;
    Ok(usize::try_from(size).context("transactional table size overflow")? as *mut u8)
}

fn transaction_ttable_grow(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    delta: u64,
    init: *mut u8,
) -> Result<Option<AllocationSize>> {
    let result = transaction_ttable_grow_impl(store, instance, table, delta, init);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_ttable_grow_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    delta: u64,
    init: *mut u8,
) -> Result<Option<AllocationSize>> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;

    let table_index = DefinedTableIndex::from_u32(table);
    let (maximum, element_type) = {
        let mut store = AutoAssertNoGc::new(store.store_opaque_mut());
        let (_gc_store, _registry, instance_ref) =
            store.optional_gc_store_and_registry_and_instance_mut(instance);
        let table_ref = instance_ref.get_defined_table(table_index);
        (
            table_ref.maximum().map(u64::try_from).transpose()?,
            table_ref.element_type(),
        )
    };
    let init = table_element_snapshot_from_raw(element_type, init)?;
    let init = normalize_persistent_table_snapshot(store.store_opaque_mut(), init)?;
    let current_size = visible_ttable_size(store, instance, table)?;
    let new_size = current_size
        .checked_add(delta)
        .context("transactional table grow size overflow")?;
    if new_size > u64::from(u32::MAX) || maximum.is_some_and(|maximum| new_size > maximum) {
        return Ok(None);
    }

    let state = store.store_opaque_mut().transaction_state_mut();
    state.stage_table_size_owned(Some(instance), table, new_size)?;
    for element_index in current_size..new_size {
        state.stage_table_element_owned(Some(instance), table, element_index, init)?;
    }

    Ok(Some(AllocationSize(
        usize::try_from(current_size).context("transactional table size overflow")?,
    )))
}

fn transaction_tstruct_new(
    store: &mut dyn VMStore,
    instance: InstanceId,
    struct_type: u32,
    field_count: u32,
    fields: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tstruct_new_impl(store, instance, struct_type, field_count, fields);
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )
}

fn transaction_tstruct_new_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    struct_type: u32,
    field_count: u32,
    fields: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, struct_type)?;
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let field_count =
        usize::try_from(field_count).context("transactional struct field count overflow")?;
    ensure!(
        field_count == 0 || !fields.is_null(),
        "transactional struct fields pointer is null"
    );
    let fields = if field_count == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(fields.cast::<ObjectValueAbi>(), field_count) }
    };

    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    let mut values = Vec::with_capacity(field_count);
    for abi in fields {
        values.push(object_value_from_transaction_abi(
            durable_refs,
            Some(&*state),
            object_table,
            *abi,
        )?);
    }
    let object_id = state.allocate_transaction_local_struct(values, Some(runtime_type_index))?;
    transaction_object_ref_handle_for_object_id(durable_refs, state, object_table, object_id)
}

fn transaction_tstruct_static_new(
    store: &mut dyn VMStore,
    instance: InstanceId,
    struct_type: u32,
    field_count: u32,
    fields: *mut u8,
    layout_fields: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let result = transaction_tstruct_static_new_impl(
        store,
        instance,
        struct_type,
        field_count,
        fields,
        layout_fields,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tstruct_static_new_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    struct_type: u32,
    field_count: u32,
    fields: *mut u8,
    layout_fields: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, struct_type)?;
    let field_count =
        usize::try_from(field_count).context("transactional struct field count overflow")?;
    ensure!(
        field_count == 0 || !fields.is_null(),
        "transactional struct fields pointer is null"
    );
    ensure!(
        field_count == 0 || !layout_fields.is_null(),
        "transactional struct layout fields pointer is null"
    );
    let fields = if field_count == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(fields.cast::<ObjectValueAbi>(), field_count) }
    };
    let layout_fields = if field_count == 0 {
        &[][..]
    } else {
        unsafe {
            core::slice::from_raw_parts(
                layout_fields.cast::<WasmtimePersistentFieldLayoutAbi>(),
                field_count,
            )
        }
    };

    let active_transaction = store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_some();
    if active_transaction {
        let store = store.store_opaque_mut();
        let (durable_refs, state, object_table) =
            store.transaction_durable_refs_state_and_object_table_mut();
        let mut values = Vec::with_capacity(field_count);
        for abi in fields {
            values.push(object_value_from_transaction_abi(
                durable_refs,
                Some(&*state),
                object_table,
                *abi,
            )?);
        }
        for abi in layout_fields {
            abi.to_field_layout()?;
        }
        let object_id =
            state.allocate_transaction_local_struct(values, Some(runtime_type_index))?;
        return transaction_object_ref_handle_for_object_id(
            durable_refs,
            state,
            object_table,
            object_id,
        );
    }

    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    let mut values = Vec::with_capacity(field_count);
    for abi in fields {
        values.push(object_value_from_transaction_abi(
            durable_refs,
            Some(&*state),
            object_table,
            *abi,
        )?);
    }
    let mut field_layouts = Vec::with_capacity(field_count);
    for abi in layout_fields {
        field_layouts.push(abi.to_field_layout()?);
    }
    let object_id = object_table.allocate_persistent_struct_with_wasmtime_type_layout(
        Some(instance),
        struct_type,
        field_layouts,
        values,
    )?;
    object_table.set_runtime_type_index(object_id, runtime_type_index)?;
    transaction_object_ref_handle_for_shared_object_id(durable_refs, object_table, object_id)
}

fn transaction_tstruct_set(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    field: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<()> {
    let result = transaction_tstruct_set_impl(store, instance, gc_ref, field, tag, low, high);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tstruct_set_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    field: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let abi = ObjectValueAbi::from_live_parts(tag, low, high)?;
    let field = usize::try_from(field).context("transactional struct field index overflow")?;
    let value = object_value_from_persistent_slot_abi(store.store_opaque_mut(), abi)?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    SelectedAddressing::prepare_write_source(state, object_table, SelectedRef::from_bits(gc_ref))?;
    let object_id = state.object_id_for_transaction_ref_handle(object_table, gc_ref)?;
    state.stage_struct_field(object_table, object_id, field, value)
}

fn transaction_tstruct_get(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    field: u32,
) -> Result<*mut u8> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tstruct_get_abi_impl(store, instance, gc_ref, field);
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    let abi = combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )?;
    Ok(store
        .store_opaque_mut()
        .transaction_state_mut()
        .set_scratch_slice(&object_value_abi_array(abi)))
}

fn transaction_tstruct_get_abi_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    field: u32,
) -> Result<ObjectValueAbi> {
    crate::runtime::transaction::read_cost_event!(StructGet);
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let field = usize::try_from(field).context("transactional struct field index overflow")?;
    let value = {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        match SelectedAddressing::read_field(
            state,
            object_table,
            SelectedRef::from_bits(gc_ref),
            crate::runtime::transaction::ObjectRead::StructField(field),
        )? {
            ObjectFieldRead::Abi(abi) => return Ok(abi),
            ObjectFieldRead::Value(value) => value,
        }
    };
    let abi = {
        let store = store.store_opaque_mut();
        let (durable_refs, state, object_table) =
            store.transaction_durable_refs_state_and_object_table_mut();
        live_transaction_abi_from_object_value(durable_refs, state, object_table, &value)?
    };
    Ok(abi)
}

fn transaction_tarray_new(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    len: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<NonZeroTransactionRef> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tarray_new_impl(store, instance, array_type, len, tag, low, high);
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )
}

fn transaction_tarray_new_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    len: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, array_type)?;
    let len = usize::try_from(len).context("transactional array length overflow")?;
    let mut values = reserve_transaction_array_values(store, len)?;
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let abi = ObjectValueAbi::from_live_parts(tag, low, high)?;
    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    let value = object_value_from_transaction_abi(durable_refs, Some(&*state), object_table, abi)?;
    values.resize(len, value);
    allocate_transaction_array_record(
        durable_refs,
        state,
        object_table,
        values,
        Some(runtime_type_index),
    )
}

fn transaction_tarray_static_new(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    element_size: u32,
    element_is_object_ref: u32,
    len: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<NonZeroTransactionRef> {
    let result = transaction_tarray_static_new_impl(
        store,
        instance,
        array_type,
        element_size,
        element_is_object_ref,
        len,
        tag,
        low,
        high,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_static_new_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    element_size: u32,
    element_is_object_ref: u32,
    len: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, array_type)?;
    ensure!(
        element_is_object_ref <= 1,
        "transactional array element kind flag must be 0 or 1"
    );
    let len = usize::try_from(len).context("transactional array length overflow")?;
    let mut values = reserve_transaction_array_values(store, len)?;
    let abi = ObjectValueAbi::from_live_parts(tag, low, high)?;
    let active_transaction = store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_some();
    if active_transaction {
        let store = store.store_opaque_mut();
        let (durable_refs, state, object_table) =
            store.transaction_durable_refs_state_and_object_table_mut();
        let value =
            object_value_from_transaction_abi(durable_refs, Some(&*state), object_table, abi)?;
        values.resize(len, value);
        return allocate_transaction_array_record(
            durable_refs,
            state,
            object_table,
            values,
            Some(runtime_type_index),
        );
    }

    let store = store.store_opaque_mut();
    let (durable_refs, _, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    let value = object_value_from_transaction_abi(durable_refs, None, object_table, abi)?;
    values.resize(len, value);
    let namespace = instance
        .as_u32()
        .checked_add(1)
        .context("transactional instance namespace overflow")?;
    let object_id = object_table.allocate_persistent_array_with_wasmtime_fixed_type_namespace(
        namespace,
        array_type,
        element_size,
        element_is_object_ref != 0,
        values,
    )?;
    object_table.set_runtime_type_index(object_id, runtime_type_index)?;
    transaction_object_ref_handle_for_shared_object_id(durable_refs, object_table, object_id)
}

fn transaction_tarray_new_fixed(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    element_count: u32,
    elements: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result =
        transaction_tarray_new_fixed_impl(store, instance, array_type, element_count, elements);
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )
}

fn transaction_tarray_new_fixed_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    element_count: u32,
    elements: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, array_type)?;
    let element_count =
        usize::try_from(element_count).context("transactional array element count overflow")?;
    let mut values = reserve_transaction_array_values(store, element_count)?;
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure!(
        element_count == 0 || !elements.is_null(),
        "transactional array elements pointer is null"
    );
    let elements = if element_count == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(elements.cast::<ObjectValueAbi>(), element_count) }
    };

    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    for abi in elements {
        values.push(object_value_from_transaction_abi(
            durable_refs,
            Some(&*state),
            object_table,
            *abi,
        )?);
    }
    allocate_transaction_array_record(
        durable_refs,
        state,
        object_table,
        values,
        Some(runtime_type_index),
    )
}

fn transaction_tarray_static_new_fixed(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    element_size: u32,
    element_is_object_ref: u32,
    element_count: u32,
    elements: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let result = transaction_tarray_static_new_fixed_impl(
        store,
        instance,
        array_type,
        element_size,
        element_is_object_ref,
        element_count,
        elements,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_static_new_fixed_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    element_size: u32,
    element_is_object_ref: u32,
    element_count: u32,
    elements: *mut u8,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, array_type)?;
    ensure!(
        element_is_object_ref <= 1,
        "transactional array fixed element kind flag must be 0 or 1"
    );
    let element_count =
        usize::try_from(element_count).context("transactional array element count overflow")?;
    let mut values = reserve_transaction_array_values(store, element_count)?;
    ensure!(
        element_count == 0 || !elements.is_null(),
        "transactional array elements pointer is null"
    );
    let elements = if element_count == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(elements.cast::<ObjectValueAbi>(), element_count) }
    };

    let active_transaction = store
        .store_opaque()
        .transaction_state()
        .active_transaction()
        .is_some();
    if active_transaction {
        let store = store.store_opaque_mut();
        let (durable_refs, state, object_table) =
            store.transaction_durable_refs_state_and_object_table_mut();
        for abi in elements {
            values.push(object_value_from_transaction_abi(
                durable_refs,
                Some(&*state),
                object_table,
                *abi,
            )?);
        }
        return allocate_transaction_array_record(
            durable_refs,
            state,
            object_table,
            values,
            Some(runtime_type_index),
        );
    }

    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    for abi in elements {
        values.push(object_value_from_transaction_abi(
            durable_refs,
            Some(&*state),
            object_table,
            *abi,
        )?);
    }
    let namespace = instance
        .as_u32()
        .checked_add(1)
        .context("transactional instance namespace overflow")?;
    let object_id = object_table.allocate_persistent_array_with_wasmtime_fixed_type_namespace(
        namespace,
        array_type,
        element_size,
        element_is_object_ref != 0,
        values,
    )?;
    object_table.set_runtime_type_index(object_id, runtime_type_index)?;
    transaction_object_ref_handle_for_shared_object_id(durable_refs, object_table, object_id)
}

fn transaction_tarray_new_data(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    src: u32,
    len: u32,
    data: *mut u8,
    data_len: u64,
    tag: u32,
    element_size: u32,
    data_index: u32,
) -> Result<NonZeroTransactionRef> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tarray_new_data_impl(
        store,
        instance,
        array_type,
        src,
        len,
        data,
        data_len,
        tag,
        element_size,
        data_index,
    );
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )
}

fn transaction_tarray_new_data_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    src: u32,
    len: u32,
    data: *mut u8,
    data_len: u64,
    tag: u32,
    element_size: u32,
    data_index: u32,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, array_type)?;
    let len = usize::try_from(len).context("transactional array data length overflow")?;
    let values = reserve_transaction_array_values(store, len)?;
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let src = usize::try_from(src).context("transactional array data source offset overflow")?;
    let data_len = visible_tdata_len(store, instance, data_index, data_len)?;
    let element_size =
        usize::try_from(element_size).context("transactional array element size overflow")?;
    ensure!(element_size > 0, "transactional array element size is zero");
    let byte_start = src;
    let byte_len = len
        .checked_mul(element_size)
        .context("transactional array data byte length overflow")?;
    let byte_end = byte_start
        .checked_add(byte_len)
        .context("transactional array data source range overflow")?;
    ensure!(
        byte_start <= data_len && byte_end <= data_len,
        "out of bounds tarray access: data source range {byte_start}..{byte_end} exceeds segment length {data_len}"
    );
    if len != 0 {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .acquire_tdata_write_owned(Some(instance), data_index)?;
    }
    let bytes = unsafe { core::slice::from_raw_parts(data.add(byte_start).cast_const(), byte_len) };
    let values = decode_transaction_array_data_values(values, bytes, tag, element_size)?;
    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    allocate_transaction_array_record(
        durable_refs,
        state,
        object_table,
        values,
        Some(runtime_type_index),
    )
}

fn transaction_tarray_new_elem(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    src: u32,
    len: u32,
    elem: *mut u8,
    elem_len: u64,
    elem_index: u32,
) -> Result<NonZeroTransactionRef> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tarray_new_elem_impl(
        store, instance, array_type, src, len, elem, elem_len, elem_index,
    );
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )
}

fn transaction_tarray_new_elem_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    array_type: u32,
    src: u32,
    len: u32,
    elem: *mut u8,
    elem_len: u64,
    elem_index: u32,
) -> Result<NonZeroTransactionRef> {
    let runtime_type_index = transaction_module_type_index_to_shared(store, instance, array_type)?;
    let len = usize::try_from(len).context("transactional array elem length overflow")?;
    let values = reserve_transaction_array_values(store, len)?;
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let src = usize::try_from(src).context("transactional array elem source offset overflow")?;
    let elem_len = visible_telem_len(store, instance, elem_index, elem_len)?;
    ensure!(
        len == 0 || !elem.is_null(),
        "transactional elem segment pointer is null"
    );
    let elem_end = src
        .checked_add(len)
        .context("transactional array elem source range overflow")?;
    ensure!(
        src <= elem_len && elem_end <= elem_len,
        "out of bounds tarray access: elem source range {src}..{elem_end} exceeds segment length {elem_len}"
    );

    let byte_start = src
        .checked_mul(16)
        .context("transactional array elem byte offset overflow")?;
    let byte_len = len
        .checked_mul(16)
        .context("transactional array elem byte length overflow")?;
    let bytes = if byte_len == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(elem.add(byte_start).cast_const(), byte_len) }
    };
    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    let values =
        decode_transaction_array_elem_values(values, durable_refs, &*state, object_table, bytes)?;
    allocate_transaction_array_record(
        durable_refs,
        state,
        object_table,
        values,
        Some(runtime_type_index),
    )
}

/// Decode `bytes` into `values` (each chunk of `element_size` bytes one
/// element) and return them.
fn decode_transaction_array_data_values(
    mut values: Vec<ObjectValue>,
    bytes: &[u8],
    tag: u32,
    element_size: usize,
) -> Result<Vec<ObjectValue>> {
    ensure!(
        bytes.len() % element_size == 0,
        "transactional array data bytes are not element aligned"
    );
    use crate::runtime::transaction::{
        OBJECT_VALUE_ABI_TAG_F32, OBJECT_VALUE_ABI_TAG_F64, OBJECT_VALUE_ABI_TAG_I32,
        OBJECT_VALUE_ABI_TAG_I64, OBJECT_VALUE_ABI_TAG_V128,
    };
    for chunk in bytes.chunks_exact(element_size) {
        values.push(match (tag, element_size) {
            (OBJECT_VALUE_ABI_TAG_I32, 1) => ObjectValue::I32(i32::from(chunk[0])),
            (OBJECT_VALUE_ABI_TAG_I32, 2) => {
                ObjectValue::I32(i32::from(u16::from_le_bytes(chunk.try_into().unwrap())))
            }
            (OBJECT_VALUE_ABI_TAG_I32, 4) => {
                ObjectValue::I32(i32::from_le_bytes(chunk.try_into().unwrap()))
            }
            (OBJECT_VALUE_ABI_TAG_I64, 8) => {
                ObjectValue::I64(i64::from_le_bytes(chunk.try_into().unwrap()))
            }
            (OBJECT_VALUE_ABI_TAG_F32, 4) => {
                ObjectValue::F32(u32::from_le_bytes(chunk.try_into().unwrap()))
            }
            (OBJECT_VALUE_ABI_TAG_F64, 8) => {
                ObjectValue::F64(u64::from_le_bytes(chunk.try_into().unwrap()))
            }
            (OBJECT_VALUE_ABI_TAG_V128, 16) => {
                let mut value = [0; 16];
                value.copy_from_slice(chunk);
                ObjectValue::V128(value)
            }
            _ => bail!("transactional array data type is not numeric or vector"),
        });
    }
    Ok(values)
}

/// Decode the 16-byte `ValRaw` slots of `bytes` into `values` and return
/// them.
fn decode_transaction_array_elem_values(
    mut values: Vec<ObjectValue>,
    durable_refs: &mut DurableReferenceRegistry,
    state: &TransactionState,
    object_table: &mut ObjectTable,
    bytes: &[u8],
) -> Result<Vec<ObjectValue>> {
    ensure!(
        bytes.len() % 16 == 0,
        "transactional elem segment bytes are not ValRaw aligned"
    );
    for chunk in bytes.chunks_exact(16) {
        let raw = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
        values.push(live_ref_value_from_raw(
            durable_refs,
            Some(state),
            object_table,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED,
            raw,
        )?);
    }
    Ok(values)
}

/// The values of a new transactional array of `len` elements: room reserved
/// for all of them and nothing else built yet. Every tarray constructor
/// (`tarray.new` and `tarray.new_default`, their static variants,
/// `new_fixed` and its static variant, `new_data`, `new_elem`) calls it
/// first, so a guest length whose array record the object heap can never
/// hold traps here, before any allocation, and an allocator refusal is an
/// error rather than an abort (`ObjectTable::reserve_array_values`).
fn reserve_transaction_array_values(
    store: &mut dyn VMStore,
    len: usize,
) -> Result<Vec<ObjectValue>> {
    store
        .store_opaque()
        .transaction_object_table()
        .reserve_array_values(len)
}

fn allocate_transaction_array_record(
    durable_refs: &DurableReferenceRegistry,
    state: &mut TransactionState,
    object_table: &mut ObjectTable,
    values: Vec<ObjectValue>,
    runtime_type_index: Option<VMSharedTypeIndex>,
) -> Result<NonZeroTransactionRef> {
    let object_id = state.allocate_transaction_local_array(values, runtime_type_index)?;
    transaction_object_ref_handle_for_object_id(durable_refs, state, object_table, object_id)
}

fn transaction_object_ref_handle_for_object_id(
    durable_refs: &DurableReferenceRegistry,
    state: &mut TransactionState,
    object_table: &mut ObjectTable,
    object_id: crate::runtime::transaction::ObjectId,
) -> Result<NonZeroTransactionRef> {
    let handle =
        state.transaction_ref_handle_for_object_id_avoiding(object_table, object_id, |raw| {
            live_ref_raw_is_registered(durable_refs, raw)
        })?;
    NonZeroTransactionRef::new(handle).context("transaction object ref handle cannot be zero")
}

fn transaction_object_ref_handle_for_shared_object_id(
    durable_refs: &DurableReferenceRegistry,
    object_table: &mut ObjectTable,
    object_id: crate::runtime::transaction::ObjectId,
) -> Result<NonZeroTransactionRef> {
    let handle = object_table.transaction_ref_handle_for_object_id_avoiding(object_id, |raw| {
        live_ref_raw_is_registered(durable_refs, raw)
    })?;
    let handle = SelectedAddressing::encode_volatile(handle)?.bits();
    NonZeroTransactionRef::new(handle).context("transaction object ref handle cannot be zero")
}

fn transaction_tarray_set(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    index: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<()> {
    let result = transaction_tarray_set_impl(store, instance, gc_ref, index, tag, low, high);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_set_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    index: u32,
    tag: u32,
    low: u64,
    high: u64,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure!(gc_ref != 0, "null tarray reference");
    let abi = ObjectValueAbi::from_live_parts(tag, low, high)?;
    let index = usize::try_from(index).context("transactional array index overflow")?;
    let value = object_value_from_persistent_slot_abi(store.store_opaque_mut(), abi)?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    SelectedAddressing::prepare_write_source(state, object_table, SelectedRef::from_bits(gc_ref))?;
    let object_id = state.object_id_for_transaction_ref_handle(object_table, gc_ref)?;
    state.stage_array_element(object_table, object_id, index, value)
}

fn transaction_tarray_fill(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    index: u32,
    tag: u32,
    low: u64,
    high: u64,
    len: u32,
) -> Result<()> {
    let result = transaction_tarray_fill_impl(store, instance, gc_ref, index, tag, low, high, len);
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_fill_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    index: u32,
    tag: u32,
    low: u64,
    high: u64,
    len: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let abi = ObjectValueAbi::from_live_parts(tag, low, high)?;
    let index = usize::try_from(index).context("transactional array index overflow")?;
    let len = usize::try_from(len).context("transactional array length overflow")?;
    let value = object_value_from_persistent_slot_abi(store.store_opaque_mut(), abi)?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    ensure!(gc_ref != 0, "null tarray reference");
    SelectedAddressing::prepare_write_source(state, object_table, SelectedRef::from_bits(gc_ref))?;
    let object_id = state.object_id_for_transaction_ref_handle(object_table, gc_ref)?;
    state.fill_array_range(object_table, object_id, index, len, value)
}

fn transaction_tarray_copy(
    store: &mut dyn VMStore,
    instance: InstanceId,
    dst_gc_ref: TransactionRefBits,
    dst_index: u32,
    src_gc_ref: TransactionRefBits,
    src_index: u32,
    len: u32,
) -> Result<()> {
    let result = transaction_tarray_copy_impl(
        store, instance, dst_gc_ref, dst_index, src_gc_ref, src_index, len,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_copy_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    dst_gc_ref: TransactionRefBits,
    dst_index: u32,
    src_gc_ref: TransactionRefBits,
    src_index: u32,
    len: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure!(dst_gc_ref != 0, "null tarray reference");
    ensure!(src_gc_ref != 0, "null tarray reference");
    let dst_index = usize::try_from(dst_index).context("transactional array index overflow")?;
    let src_index = usize::try_from(src_index).context("transactional array index overflow")?;
    let len = usize::try_from(len).context("transactional array length overflow")?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    let dst_object_id = state.object_id_for_transaction_ref_handle(object_table, dst_gc_ref)?;
    SelectedAddressing::copy_array_range(
        state,
        object_table,
        SelectedRef::from_bits(dst_gc_ref),
        dst_object_id,
        dst_index,
        SelectedRef::from_bits(src_gc_ref),
        src_index,
        len,
    )
}

fn transaction_tarray_init_data(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    dst: u32,
    src: u32,
    len: u32,
    data: *mut u8,
    data_len: u64,
    tag: u32,
    element_size: u32,
    data_index: u32,
) -> Result<()> {
    let result = transaction_tarray_init_data_impl(
        store,
        instance,
        gc_ref,
        dst,
        src,
        len,
        data,
        data_len,
        tag,
        element_size,
        data_index,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_init_data_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    dst: u32,
    src: u32,
    len: u32,
    data: *mut u8,
    data_len: u64,
    tag: u32,
    element_size: u32,
    data_index: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure!(gc_ref != 0, "null tarray reference");
    let dst = usize::try_from(dst).context("transactional array destination offset overflow")?;
    let src = usize::try_from(src).context("transactional array data source offset overflow")?;
    let len = usize::try_from(len).context("transactional array data length overflow")?;
    let element_size =
        usize::try_from(element_size).context("transactional array element size overflow")?;
    ensure!(element_size > 0, "transactional array element size is zero");
    let dst_end = dst
        .checked_add(len)
        .context("transactional array destination range overflow")?;
    let object_id = {
        let store_opaque = store.store_opaque_mut();
        let (state, object_table) = store_opaque.transaction_state_and_object_table_mut();
        SelectedAddressing::prepare_write_source(
            state,
            object_table,
            SelectedRef::from_bits(gc_ref),
        )?;
        let object_id = state.object_id_for_transaction_ref_handle(object_table, gc_ref)?;
        ensure!(
            dst_end <= state.read_array_len(object_table, object_id)?,
            "out of bounds array access"
        );
        object_id
    };
    let data_len = visible_tdata_len(store, instance, data_index, data_len)?;
    let byte_start = src;
    let byte_len = len
        .checked_mul(element_size)
        .context("transactional array data byte length overflow")?;
    let byte_end = byte_start
        .checked_add(byte_len)
        .context("transactional array data source range overflow")?;
    ensure!(
        byte_start <= data_len && byte_end <= data_len,
        "out of bounds tmemory access"
    );
    if len != 0 {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .acquire_tdata_write_owned(Some(instance), data_index)?;
    }
    let bytes = if byte_len == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(data.add(byte_start).cast_const(), byte_len) }
    };
    // `len` is within the existing array (checked above).
    let values =
        decode_transaction_array_data_values(Vec::with_capacity(len), bytes, tag, element_size)?;
    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    state.write_array_range(object_table, object_id, dst, values)
}

fn transaction_tarray_init_elem(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    dst: u32,
    src: u32,
    len: u32,
    elem: *mut u8,
    elem_len: u64,
    elem_index: u32,
) -> Result<()> {
    let result = transaction_tarray_init_elem_impl(
        store, instance, gc_ref, dst, src, len, elem, elem_len, elem_index,
    );
    let _ = abort_active_transaction_on_error(store, &result);
    result
}

fn transaction_tarray_init_elem_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    dst: u32,
    src: u32,
    len: u32,
    elem: *mut u8,
    elem_len: u64,
    elem_index: u32,
) -> Result<()> {
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    ensure!(gc_ref != 0, "null tarray reference");
    let dst = usize::try_from(dst).context("transactional array destination offset overflow")?;
    let src = usize::try_from(src).context("transactional array elem source offset overflow")?;
    let len = usize::try_from(len).context("transactional array elem length overflow")?;

    let dst_end = dst
        .checked_add(len)
        .context("transactional array destination range overflow")?;
    let object_id = {
        let store_opaque = store.store_opaque_mut();
        let (state, object_table) = store_opaque.transaction_state_and_object_table_mut();
        SelectedAddressing::prepare_write_source(
            state,
            object_table,
            SelectedRef::from_bits(gc_ref),
        )?;
        let object_id = state.object_id_for_transaction_ref_handle(object_table, gc_ref)?;
        ensure!(
            dst_end <= state.read_array_len(object_table, object_id)?,
            "out of bounds array access"
        );
        object_id
    };
    let elem_len = visible_telem_len(store, instance, elem_index, elem_len)?;
    ensure!(
        len == 0 || !elem.is_null(),
        "transactional elem segment pointer is null"
    );
    let elem_end = src
        .checked_add(len)
        .context("transactional array elem source range overflow")?;
    ensure!(
        src <= elem_len && elem_end <= elem_len,
        "out of bounds table access"
    );

    let byte_start = src
        .checked_mul(16)
        .context("transactional array elem byte offset overflow")?;
    let byte_len = len
        .checked_mul(16)
        .context("transactional array elem byte length overflow")?;
    let bytes = if byte_len == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(elem.add(byte_start).cast_const(), byte_len) }
    };
    let store = store.store_opaque_mut();
    let (durable_refs, state, object_table) =
        store.transaction_durable_refs_state_and_object_table_mut();
    // `len` is within the existing array (checked above).
    let values = decode_transaction_array_elem_values(
        Vec::with_capacity(len),
        durable_refs,
        &*state,
        object_table,
        bytes,
    )?;
    state.write_array_range(object_table, object_id, dst, values)
}

fn transaction_tarray_get(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    index: u32,
) -> Result<*mut u8> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tarray_get_abi_impl(store, instance, gc_ref, index);
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    let abi = combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )?;
    Ok(store
        .store_opaque_mut()
        .transaction_state_mut()
        .set_scratch_slice(&object_value_abi_array(abi)))
}

fn transaction_tarray_get_abi_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
    index: u32,
) -> Result<ObjectValueAbi> {
    crate::runtime::transaction::read_cost_event!(ArrayGet);
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let index = usize::try_from(index).context("transactional array index overflow")?;
    let value = {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        match SelectedAddressing::read_field(
            state,
            object_table,
            SelectedRef::from_bits(gc_ref),
            crate::runtime::transaction::ObjectRead::ArrayElement(index),
        )? {
            ObjectFieldRead::Abi(abi) => return Ok(abi),
            ObjectFieldRead::Value(value) => value,
        }
    };
    let abi = {
        let store = store.store_opaque_mut();
        let (durable_refs, state, object_table) =
            store.transaction_durable_refs_state_and_object_table_mut();
        live_transaction_abi_from_object_value(durable_refs, state, object_table, &value)?
    };
    Ok(abi)
}

fn transaction_tarray_len(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
) -> Result<*mut u8> {
    let began = begin_transaction_constructor_boundary(store)?;
    let result = transaction_tarray_len_bytes_impl(store, instance, gc_ref);
    let finish = finish_transaction_constructor_boundary(store, began, &result);
    let bytes = combine_operation_and_cleanup_results(
        result,
        finish,
        "failed to finish transaction constructor boundary",
    )?;
    Ok(store
        .store_opaque_mut()
        .transaction_state_mut()
        .set_scratch(bytes))
}

fn transaction_tarray_len_bytes_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
    gc_ref: TransactionRefBits,
) -> Result<Vec<u8>> {
    crate::runtime::transaction::read_cost_event!(ArrayLen);
    flush_pending_tmemory_store(store, instance)?;
    ensure_active_transaction(store, instance)?;
    let len = {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        SelectedAddressing::read_array_len(state, object_table, SelectedRef::from_bits(gc_ref))?
    };
    let len = u32::try_from(len).context("transactional array length does not fit i32")?;
    let abi = ObjectValueAbi::from_object_value(&ObjectValue::I32(i32::from_ne_bytes(
        len.to_ne_bytes(),
    )))?;
    Ok(object_value_abi_bytes(abi))
}

fn object_value_from_transaction_abi(
    durable_refs: &mut DurableReferenceRegistry,
    state: Option<&TransactionState>,
    object_table: &mut ObjectTable,
    abi: ObjectValueAbi,
) -> Result<ObjectValue> {
    let (tag, low, high) = abi.as_parts();
    if tag != OBJECT_VALUE_ABI_TAG_REF {
        return abi.to_object_value();
    }
    live_ref_value_from_raw(durable_refs, state, object_table, high, low)
}

fn object_value_from_persistent_slot_abi(
    store: &mut StoreOpaque,
    abi: ObjectValueAbi,
) -> Result<ObjectValue> {
    let (tag, low, high) = abi.as_parts();
    if tag != OBJECT_VALUE_ABI_TAG_REF {
        return abi.to_object_value();
    }

    #[allow(unused_variables)]
    let (engine, gc_store, durable_refs, state, object_table) =
        store.transaction_promotion_context_mut();

    if high != OBJECT_VALUE_ABI_LIVE_REF_KIND_GC {
        return live_ref_value_from_raw(durable_refs, Some(&*state), object_table, high, low);
    }

    if SelectedAddressing::KIND == TransactionAddressingMode::PersistentOffset {
        return live_ref_value_from_raw(durable_refs, Some(&*state), object_table, high, low);
    }
    {
        if low == 0 {
            return Ok(ObjectValue::Ref(None));
        }
        if ObjectTable::is_raw_i31_ref(low) {
            return Ok(ObjectValue::I31(ObjectTable::decode_raw_i31_ref(low)?));
        }

        let gc_ref = u32::try_from(low).context("live GC reference does not fit u32")?;
        if let Some(value) = live_object_ref_value_from_ambiguous_raw(
            durable_refs,
            Some(&*state),
            object_table,
            gc_ref,
            false,
        )? {
            return Ok(value);
        }

        let promoted = {
            let mut adapter =
                StoreBackedOrdinaryGcPromotionAdapter::new(engine, gc_store, durable_refs);
            state.promote_gc_ref_for_live_transaction_ref_with_adapter(
                object_table,
                gc_ref,
                &mut adapter,
            )?
        };

        if let Some(object_id) = promoted {
            return Ok(ObjectValue::Ref(Some(object_id)));
        }
        if let Some(value) = live_object_ref_value_from_ambiguous_raw(
            durable_refs,
            Some(&*state),
            object_table,
            gc_ref,
            false,
        )? {
            return Ok(value);
        }
        bail!(
            "ordinary live GC reference {gc_ref:#x} did not promote to a persistent object or durable leaf"
        )
    }
}

fn live_transaction_abi_from_object_value(
    durable_refs: &DurableReferenceRegistry,
    state: &mut TransactionState,
    object_table: &mut ObjectTable,
    value: &ObjectValue,
) -> Result<ObjectValueAbi> {
    if let ObjectValue::I31(value) = value {
        return ObjectValueAbi::from_live_parts(
            OBJECT_VALUE_ABI_TAG_REF,
            ObjectTable::encode_raw_i31_ref(*value),
            OBJECT_VALUE_ABI_LIVE_REF_KIND_I31,
        );
    }
    let (raw, kind) = match value {
        ObjectValue::Ref(Some(object_id)) => {
            let handle =
                state.transaction_ref_handle_for_object_id_avoiding(
                    object_table,
                    *object_id,
                    |raw| live_ref_raw_is_registered(durable_refs, raw),
                )?;
            (
                u64::from(handle),
                OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
            )
        }
        ObjectValue::Ref(None) => (0, OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED),
        ObjectValue::FuncRef(identity) => {
            let vm_func_ref_addr = durable_refs.resolve_func_identity(*identity).with_context(|| {
                format!(
                    "durable function identity is not registered in this store: module={:#x} function={} layout={}",
                    identity.module_fingerprint,
                    identity.function_index,
                    identity.type_layout_id.get()
                )
            })?;
            (
                u64::try_from(vm_func_ref_addr)
                    .context("durable function reference address does not fit u64")?,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC,
            )
        }
        ObjectValue::ExternRef(identity) => {
            (
                u64::from(durable_refs.resolve_extern_identity(*identity).with_context(|| {
                    format!(
                        "durable external identity is not registered in this store: namespace={} handle={:#x} layout={}",
                        identity.namespace,
                        identity.handle,
                        identity.type_layout_id.get()
                    )
                })?),
                OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
            )
        }
        _ => return ObjectValueAbi::from_object_value(value),
    };
    ObjectValueAbi::from_live_parts(OBJECT_VALUE_ABI_TAG_REF, raw, kind)
}

fn live_ref_raw_is_registered(durable_refs: &DurableReferenceRegistry, raw: u32) -> bool {
    durable_refs.names_registered_live_ref(raw)
}

fn ensure_live_ref_raw_does_not_collide_with_transaction_handle(
    state: Option<&TransactionState>,
    object_table: &ObjectTable,
    raw: u32,
    live_ref_kind: &str,
) -> Result<()> {
    ensure!(
        state
            .and_then(|state| state.known_object_id_for_volatile_handle(object_table, raw))
            .is_none(),
        "live {live_ref_kind} reference raw collides with transaction object handle"
    );
    ensure!(
        object_table
            .known_object_id_for_transaction_ref_handle(raw)
            .is_none(),
        "live {live_ref_kind} reference raw collides with transaction object handle"
    );
    Ok(())
}

fn live_object_ref_value_from_ambiguous_raw(
    durable_refs: &DurableReferenceRegistry,
    state: Option<&TransactionState>,
    object_table: &ObjectTable,
    raw: u32,
    include_func_refs: bool,
) -> Result<Option<ObjectValue>> {
    let func = include_func_refs
        .then(|| durable_refs.resolve_func_ref(raw as usize))
        .flatten();
    let extern_ = durable_refs.resolve_extern_ref(raw);
    let bridge_object = object_table.known_object_id_for_live_gc_ref_bridge(raw);
    let handle_object = state
        .and_then(|state| state.known_object_id_for_volatile_handle(object_table, raw))
        .or_else(|| object_table.known_object_id_for_transaction_ref_handle(raw));
    let matches = usize::from(func.is_some())
        + usize::from(extern_.is_some())
        + usize::from(bridge_object.is_some())
        + usize::from(handle_object.is_some());
    ensure!(
        matches <= 1,
        "live reference raw collides with multiple transaction reference namespaces"
    );
    if let Some(identity) = func {
        return Ok(Some(ObjectValue::FuncRef(identity)));
    }
    if let Some(identity) = extern_ {
        return Ok(Some(ObjectValue::ExternRef(identity)));
    }
    if let Some(object_id) = bridge_object.or(handle_object) {
        return Ok(Some(ObjectValue::Ref(Some(object_id))));
    }
    Ok(None)
}

fn live_ref_value_from_raw(
    durable_refs: &mut DurableReferenceRegistry,
    state: Option<&TransactionState>,
    object_table: &mut ObjectTable,
    live_ref_kind: u64,
    raw: u64,
) -> Result<ObjectValue> {
    if live_ref_kind == OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT {
        let handle =
            TransactionRefBits::try_from(raw).context("invalid transactional reference width")?;
        let object_id = match state {
            Some(state) => state.object_id_for_transaction_ref_handle(object_table, handle)?,
            None => {
                let handle =
                    SelectedAddressing::detached_volatile_handle(SelectedRef::from_bits(handle))?;
                object_table.object_id_for_transaction_ref_handle(handle)?
            }
        };
        return Ok(ObjectValue::Ref(Some(object_id)));
    }
    if matches!(
        live_ref_kind,
        OBJECT_VALUE_ABI_LIVE_REF_KIND_GC | OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED
    ) && let Ok(word) = TransactionRefBits::try_from(raw)
        && let Some(value) =
            SelectedAddressing::live_ref_value(state, object_table, SelectedRef::from_bits(word))?
    {
        return Ok(value);
    }
    if raw == 0 {
        return Ok(ObjectValue::Ref(None));
    }
    match live_ref_kind {
        OBJECT_VALUE_ABI_LIVE_REF_KIND_I31 => {
            return Ok(ObjectValue::I31(ObjectTable::decode_raw_i31_ref(raw)?));
        }
        OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC => {
            let vm_func_ref_addr =
                usize::try_from(raw).context("live function reference does not fit usize")?;
            if let Ok(raw) = u32::try_from(raw) {
                ensure_live_ref_raw_does_not_collide_with_transaction_handle(
                    state,
                    object_table,
                    raw,
                    "function",
                )?;
            }
            let identity = durable_refs.resolve_or_register_live_func_ref(vm_func_ref_addr)?;
            return Ok(ObjectValue::FuncRef(identity));
        }
        OBJECT_VALUE_ABI_LIVE_REF_KIND_GC => {
            if let Ok(gc_ref) = u32::try_from(raw)
                && let Some(value) = live_object_ref_value_from_ambiguous_raw(
                    durable_refs,
                    state,
                    object_table,
                    gc_ref,
                    false,
                )?
            {
                return Ok(value);
            }
            if ObjectTable::is_raw_i31_ref(raw) {
                return Ok(ObjectValue::I31(ObjectTable::decode_raw_i31_ref(raw)?));
            }
        }
        OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN => {
            let raw_gc_ref =
                u32::try_from(raw).context("live external reference does not fit u32")?;
            ensure_live_ref_raw_does_not_collide_with_transaction_handle(
                state,
                object_table,
                raw_gc_ref,
                "external",
            )?;
            let identity = durable_refs.resolve_or_register_live_extern_ref(raw_gc_ref)?;
            return Ok(ObjectValue::ExternRef(identity));
        }
        OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED => {
            if let Ok(gc_ref) = u32::try_from(raw)
                && let Some(value) = live_object_ref_value_from_ambiguous_raw(
                    durable_refs,
                    state,
                    object_table,
                    gc_ref,
                    true,
                )?
            {
                return Ok(value);
            }
            if ObjectTable::is_raw_i31_ref(raw) {
                return Ok(ObjectValue::I31(ObjectTable::decode_raw_i31_ref(raw)?));
            }
            if u32::try_from(raw).is_err() {
                let vm_func_ref_addr =
                    usize::try_from(raw).context("live function reference does not fit usize")?;
                let identity = durable_refs.resolve_or_register_live_func_ref(vm_func_ref_addr)?;
                return Ok(ObjectValue::FuncRef(identity));
            }
        }
        _ => bail!("unknown live ref object value ABI kind"),
    }
    let gc_ref = u32::try_from(raw).context("live GC reference does not fit u32")?;
    Ok(ObjectValue::Ref(Some(
        object_table.object_id_for_live_gc_ref_bridge(gc_ref)?,
    )))
}

fn object_value_abi_array(abi: ObjectValueAbi) -> [u8; core::mem::size_of::<ObjectValueAbi>()] {
    crate::runtime::transaction::read_cost_event!(ScratchValue);
    let (tag, low, high) = abi.as_parts();
    let mut bytes = [0; core::mem::size_of::<ObjectValueAbi>()];
    bytes[0..4].copy_from_slice(&tag.to_ne_bytes());
    bytes[8..16].copy_from_slice(&low.to_ne_bytes());
    bytes[16..24].copy_from_slice(&high.to_ne_bytes());
    bytes
}

fn object_value_abi_bytes(abi: ObjectValueAbi) -> Vec<u8> {
    object_value_abi_array(abi).to_vec()
}

fn checked_tmemory_effective_address(addr: u64, offset: u64) -> Result<u64> {
    addr.checked_add(offset).with_context(|| {
        format!("out of bounds tmemory access: address {addr} plus offset {offset} overflows")
    })
}

fn flush_pending_tmemory_store(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    let Some((owner, owner_instance_key, memory, addr, len)) = store
        .store_opaque_mut()
        .transaction_state_mut()
        .pending_memory_store()
    else {
        return Ok(());
    };
    crate::runtime::transaction::read_cost_event!(PendingMemoryFlush);
    let memory_index = TMemoryIndex::from_u32(memory);
    let snapshot =
        collect_tmemory_snapshot(store, owner, owner_instance_key, memory_index, addr, len)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .flush_tmemory_store_scratch_from_snapshot(&snapshot)?;
    Ok(())
}

fn abort_active_transaction_on_error<T>(store: &mut dyn VMStore, result: &Result<T>) -> Result<()> {
    if result.is_ok() {
        return Ok(());
    }
    // Neither an uncertain/accepted publication nor a failed rollback is an
    // ordinary abort. Keep its allocations and workspace until cold recovery.
    if store
        .store_opaque_mut()
        .transaction_state_mut()
        .publication_requires_recovery()
    {
        return Ok(());
    }

    if <SelectedVisibility as CommitDriver>::terminal_commit_pending(store) {
        return Ok(());
    }

    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    if state.active_transaction().is_some() {
        if result
            .as_ref()
            .is_err_and(crate::runtime::transaction::transaction_error_is_conflict)
        {
            state.note_conflict_restart();
        }
        return state.abort_allocated_objects(object_table);
    }
    Ok(())
}

fn begin_transaction_constructor_boundary(store: &mut dyn VMStore) -> Result<bool> {
    let store = store.store_opaque_mut();
    if store.transaction_state_mut().active_transaction().is_some() {
        return Ok(false);
    }
    let region = store.transaction_region_runtime().clone();
    let state = store.transaction_state_mut();
    state.begin_with_region_runtime(&region)?;
    Ok(true)
}

fn finish_transaction_constructor_boundary<T>(
    store: &mut dyn VMStore,
    began: bool,
    result: &Result<T>,
) -> Result<()> {
    if !began {
        return abort_active_transaction_on_error(store, result);
    }

    if result.is_ok() {
        let commit = {
            let store = store.store_opaque_mut();
            let (state, object_table) = store.transaction_state_and_object_table_mut();
            state
                .begin_terminal_commit_with_object_cleanup(object_table)
                .and_then(|()| state.complete_commit())
        };
        let cleanup = abort_active_transaction_on_error(store, &commit);
        combine_operation_and_cleanup_results(
            commit,
            cleanup,
            "failed to abort transaction after constructor commit failure",
        )
    } else {
        abort_active_transaction_on_error(store, result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TMemoryParticipant {
    owner: InstanceId,
    owner_instance_key: Option<InstanceId>,
    memory_index: u32,
}

impl Ord for TMemoryParticipant {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        (
            self.owner.as_u32(),
            self.owner_instance_key.map(InstanceId::as_u32),
            self.memory_index,
        )
            .cmp(&(
                other.owner.as_u32(),
                other.owner_instance_key.map(InstanceId::as_u32),
                other.memory_index,
            ))
    }
}

impl PartialOrd for TMemoryParticipant {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn collect_tmemory_participants(
    instance: InstanceId,
    records: &[StagedRecord],
) -> BTreeMap<TMemoryParticipant, Vec<(u64, Vec<u8>)>> {
    let mut participants = BTreeMap::new();

    for record in records {
        let StagedRecord::MemoryGranule {
            owner_instance,
            memory_index,
            granule_index,
            bytes,
        } = record
        else {
            continue;
        };
        let participant = TMemoryParticipant {
            owner: owner_instance.unwrap_or(instance),
            owner_instance_key: *owner_instance,
            memory_index: *memory_index,
        };
        participants
            .entry(participant)
            .or_insert_with(Vec::new)
            .push((*granule_index, bytes.clone()));
    }

    participants
}

fn ensure_active_transaction(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
    if <SelectedVisibility as CommitDriver>::finish_terminal_commit(store, instance)? {
        let store = store.store_opaque_mut();
        let region = store.transaction_region_runtime().clone();
        store
            .transaction_state_mut()
            .begin_with_region_runtime(&region)?;
    }

    ensure!(
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .active_transaction()
            .is_some(),
        "transaction operation requires an active transaction"
    );
    Ok(())
}

fn resolve_defined_tmemory_index(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
) -> Result<TMemoryIndex> {
    let defined = DefinedMemoryIndex::from_u32(memory);
    let instance_ref = store.instance_mut(instance);
    let instance_ref = instance_ref.as_ref();
    let module = instance_ref.env_module();
    let defined = module
        .defined_tmemory_index_from_runtime(defined)
        .context("transactional memory builtin received an ordinary memory slot")?;
    let memory_index = module.tmemory_index(defined);
    ensure!(
        instance_ref.get_tmemory(memory_index).is_some(),
        "transactional memory operation targeted non-transactional memory"
    );
    Ok(memory_index)
}

fn tmemory_transaction_owner_key(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: TMemoryIndex,
) -> Result<Option<InstanceId>> {
    let instance_ref = store.instance_mut(instance);
    let instance_ref = instance_ref.as_ref();
    let tmemory = instance_ref
        .get_tmemory(memory_index)
        .context("transactional memory operation targeted non-transactional memory")?;
    Ok(match tmemory.backend() {
        TMemoryBackend::FileBackedMemory => None,
        TMemoryBackend::VMemory | TMemoryBackend::DaxPmem => Some(instance),
    })
}

fn grow_tmemory_to_pages(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    new_pages: u64,
) -> Result<()> {
    let runtime = store.store_opaque().transaction_region_runtime().clone();
    runtime.with_shared_file_backed_tmemory_commit_write_lock(|| {
        let memory = TMemoryIndex::from_u32(memory);
        let mut instance_ref = store.instance_mut(instance);
        let Some(tmemory) = instance_ref.as_mut().get_tmemory_mut(memory) else {
            bail!("transactional memory operation targeted non-transactional memory");
        };
        let current_pages =
            u64::try_from(tmemory.byte_len() / crate::runtime::vm::memory::tmemory::WASM_PAGE_SIZE)
                .context("tmemory current size overflow")?;
        if new_pages <= current_pages {
            return Ok(());
        }
        tmemory
            .grow_to_pages(new_pages)
            .context("transactional memory grow failed during commit")?;
        runtime.record_file_backed_tmemory_pages(new_pages)?;
        Ok(())
    })
}

fn defined_table_size(store: &mut dyn VMStore, instance: InstanceId, table: u32) -> Result<usize> {
    let table = DefinedTableIndex::from_u32(table);
    let mut instance_ref = store.instance_mut(instance);
    Ok(instance_ref.as_mut().get_defined_table(table).size())
}

fn grow_defined_table_to(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    new_size: u64,
) -> Result<()> {
    let current_size = u64::try_from(defined_table_size(store, instance, table)?)
        .context("defined table size overflow")?;
    if new_size <= current_size {
        return Ok(());
    }

    let delta = new_size - current_size;
    let table = DefinedTableIndex::from_u32(table);
    let (mut limiter, store) = store.resource_limiter_and_store_opaque();
    let limiter = limiter.as_mut();
    block_on!(store, async |store, _| unsafe {
        ensure!(
            store
                .instance_mut(instance)
                .defined_table_grow(table, limiter, delta)
                .await?
                .is_some(),
            "transactional table grow failed during commit"
        );
        Ok(())
    })?
}

fn ensure_defined_table_index_in_bounds(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
) -> Result<()> {
    let index = usize::try_from(index).map_err(|_| Trap::TableOutOfBounds)?;
    let size = defined_table_size(store, instance, table)?;
    if index >= size {
        bail!(Trap::TableOutOfBounds);
    }
    Ok(())
}

fn transaction_table_size_for_bounds(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
) -> Result<u64> {
    if store
        .store_opaque_mut()
        .transaction_state_mut()
        .active_transaction()
        .is_none()
    {
        return u64::try_from(defined_table_size(store, instance, table)?)
            .context("defined table size does not fit u64");
    }
    visible_ttable_size(store, instance, table)
}

fn visible_ttable_size(store: &mut dyn VMStore, instance: InstanceId, table: u32) -> Result<u64> {
    let staged = store
        .store_opaque_mut()
        .transaction_state_mut()
        .staged_table_size_owned(Some(instance), table);
    if let Some(size) = staged {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .acquire_table_size_read_owned(Some(instance), table, 0)?;
        return Ok(size);
    }
    snapshot_visible_ttable_size(store, instance, table)
}

fn snapshot_visible_ttable_size(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
) -> Result<u64> {
    let visibility = {
        let state = store.store_opaque_mut().transaction_state_mut();
        state.acquire_table_size_read_owned(Some(instance), table, 0)?;
        state.active_visibility_read_context()?
    };
    visibility.read_table_size(
        GranuleId::TTableSize {
            instance: Some(instance.as_u32()),
            table_index: table,
        },
        || {
            u64::try_from(defined_table_size(store, instance, table)?)
                .context("defined table size does not fit u64")
        },
    )
}

fn collect_current_table_granule(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    granule_index: u64,
    visible_size: u64,
) -> Result<TableGranuleSnapshot> {
    let granule_start = granule_index
        .checked_mul(TableGranuleSnapshot::ELEMENT_CAPACITY)
        .context("ttable granule start overflow")?;
    let granule_end = granule_start
        .checked_add(TableGranuleSnapshot::ELEMENT_CAPACITY)
        .context("ttable granule end overflow")?
        .min(visible_size);
    let table_index = DefinedTableIndex::from_u32(table);
    let mut store = AutoAssertNoGc::new(store.store_opaque_mut());
    let (_gc_store, registry, instance_ref) =
        store.optional_gc_store_and_registry_and_instance_mut(instance);
    let table_ref = instance_ref.get_defined_table_with_lazy_init(
        registry,
        table_index,
        granule_start..granule_end,
    );
    let mut elements = Vec::with_capacity(usize::try_from(granule_end - granule_start).unwrap());
    for element_index in granule_start..granule_end {
        elements.push(match table_ref.element_type() {
            TableElementType::Func => TableElementSnapshot::FuncRef(
                table_ref
                    .get_func(element_index)?
                    .map_or(0, |ptr| ptr.as_ptr().addr()),
            ),
            TableElementType::GcRef => TableElementSnapshot::GcRef(u32::try_from(
                table_ref.get_transaction_ref_raw(element_index)?,
            )?),
            #[cfg(feature = "transaction-address-offset")]
            TableElementType::TransactionRef => {
                TableElementSnapshot::TxnRef(table_ref.get_transaction_ref_raw(element_index)?)
            }
            TableElementType::Cont => {
                bail!("transactional contref table is not implemented yet")
            }
        });
    }
    TableGranuleSnapshot::new(elements)
}

fn ensure_transaction_table_index_in_bounds(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    index: u64,
) -> Result<()> {
    let size = transaction_table_size_for_bounds(store, instance, table)?;
    if index >= size {
        bail!(Trap::TableOutOfBounds);
    }
    Ok(())
}

fn ensure_transaction_table_range_in_bounds(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table: u32,
    start: u64,
    len: u64,
) -> Result<()> {
    let size = transaction_table_size_for_bounds(store, instance, table)?;
    let end = start.checked_add(len).ok_or(Trap::TableOutOfBounds)?;
    if start > size || end > size {
        bail!(Trap::TableOutOfBounds);
    }
    Ok(())
}

fn collect_defined_tmemory_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory: u32,
    addr: u64,
    len: usize,
) -> Result<(TMemoryIndex, TMemoryAccessSnapshot)> {
    let memory_index = resolve_defined_tmemory_index(store, instance, memory)?;
    let owner_instance_key = tmemory_transaction_owner_key(store, instance, memory_index)?;
    let snapshot =
        collect_tmemory_snapshot(store, instance, owner_instance_key, memory_index, addr, len)?;
    Ok((memory_index, snapshot))
}

fn current_tmemory_pages(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: TMemoryIndex,
) -> Result<u64> {
    let instance_ref = store.instance_mut(instance);
    let instance_ref = instance_ref.as_ref();
    let tmemory = instance_ref
        .get_tmemory(memory_index)
        .context("transactional memory operation targeted non-transactional memory")?;
    u64::try_from(tmemory.byte_len() / crate::runtime::vm::memory::tmemory::WASM_PAGE_SIZE)
        .context("tmemory size overflow")
}

fn current_tmemory_granule_version(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: TMemoryIndex,
    granule_index: u64,
) -> Result<u64> {
    let granule_index =
        usize::try_from(granule_index).context("tmemory granule index does not fit host usize")?;
    let granule_start = granule_index
        .checked_mul(crate::runtime::transaction::TMEMORY_GRANULE_SIZE)
        .context("tmemory granule start overflow")?;
    let instance_ref = store.instance_mut(instance);
    let instance_ref = instance_ref.as_ref();
    let tmemory = instance_ref
        .get_tmemory(memory_index)
        .context("transactional memory operation targeted non-transactional memory")?;
    if granule_start >= tmemory.byte_len() {
        return Ok(0);
    }
    tmemory.granule_version(granule_index)
}

fn snapshot_visible_tmemory_pages(
    store: &mut dyn VMStore,
    instance: InstanceId,
    owner_instance_key: Option<InstanceId>,
    memory_index: TMemoryIndex,
) -> Result<u64> {
    let (visibility, granule) = {
        let state = store.store_opaque_mut().transaction_state_mut();
        state.acquire_memory_size_read_owned(owner_instance_key, memory_index.as_u32())?;
        (
            state.active_visibility_read_context()?,
            GranuleId::TMemorySize {
                instance: owner_instance_key.map(InstanceId::as_u32),
                memory_index: memory_index.as_u32(),
            },
        )
    };
    visibility.read_memory_size(granule, || {
        current_tmemory_pages(store, instance, memory_index)
    })
}

fn visible_tmemory_pages(
    store: &mut dyn VMStore,
    instance: InstanceId,
    owner_instance_key: Option<InstanceId>,
    memory_index: TMemoryIndex,
) -> Result<u64> {
    let staged = store
        .store_opaque_mut()
        .transaction_state_mut()
        .staged_memory_size_owned(owner_instance_key, memory_index.as_u32());
    match staged {
        Some(pages) => {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .acquire_memory_size_read_owned(owner_instance_key, memory_index.as_u32())?;
            Ok(pages)
        }
        None => snapshot_visible_tmemory_pages(store, instance, owner_instance_key, memory_index),
    }
}

fn collect_tmemory_snapshot(
    store: &mut dyn VMStore,
    instance: InstanceId,
    _owner_instance_key: Option<InstanceId>,
    memory_index: TMemoryIndex,
    addr: u64,
    len: usize,
) -> Result<TMemoryAccessSnapshot> {
    // Single-version: the current bytes, with the versions read registered
    // for validation. MVCC: the bytes visible at the transaction's snapshot.
    if !<SelectedVisibility as Visibility>::MULTIVERSION {
        let committed_pages = current_tmemory_pages(store, instance, memory_index)?;
        let visible_pages = store
            .store_opaque_mut()
            .transaction_state_mut()
            .staged_memory_size_owned(_owner_instance_key, memory_index.as_u32())
            .unwrap_or(committed_pages);
        if visible_pages > committed_pages {
            let page_size = crate::runtime::vm::memory::tmemory::WASM_PAGE_SIZE;
            let committed_len = usize::try_from(committed_pages)
                .ok()
                .and_then(|pages| pages.checked_mul(page_size))
                .context("committed tmemory size overflow")?;
            let visible_len = usize::try_from(visible_pages)
                .ok()
                .and_then(|pages| pages.checked_mul(page_size))
                .context("transactional tmemory size overflow")?;
            let start = usize::try_from(addr).context("tmemory address overflow")?;
            let end = start.checked_add(len).context("tmemory address overflow")?;
            ensure!(end <= visible_len, "out of bounds tmemory access");
            let mut versions = Vec::new();
            let mut current = start;
            while current < end {
                let granule_index = current / crate::runtime::transaction::TMEMORY_GRANULE_SIZE;
                versions.push((
                    granule_index,
                    current_tmemory_granule_version(
                        store,
                        instance,
                        memory_index,
                        granule_index as u64,
                    )?,
                ));
                current = (granule_index + 1)
                    .checked_mul(crate::runtime::transaction::TMEMORY_GRANULE_SIZE)
                    .context("tmemory granule end overflow")?
                    .min(end);
            }
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .register_tmemory_access_versions(
                    _owner_instance_key,
                    memory_index.as_u32(),
                    &versions,
                )?;
            let instance_ref = store.instance_mut(instance);
            let instance_ref = instance_ref.as_ref();
            let tmemory = instance_ref
                .get_tmemory(memory_index)
                .context("transactional memory operation targeted non-transactional memory")?;
            let mut bytes = vec![0; len];
            if start < committed_len {
                let committed_end = end.min(committed_len);
                bytes[..committed_end - start]
                    .copy_from_slice(&tmemory.read_committed(start..committed_end)?);
            }
            let mut granules = Vec::new();
            for (granule_index, version) in versions {
                let granule_start =
                    granule_index * crate::runtime::transaction::TMEMORY_GRANULE_SIZE;
                let granule_end = (granule_start
                    + crate::runtime::transaction::TMEMORY_GRANULE_SIZE)
                    .min(visible_len);
                let contents = if granule_start < committed_len {
                    tmemory.read_committed(granule_start..granule_end)?
                } else {
                    vec![0; granule_end - granule_start]
                };
                granules.push(crate::runtime::transaction::TMemoryGranuleSnapshot::new(
                    granule_index,
                    granule_start..granule_end,
                    version,
                    contents,
                )?);
            }
            return TMemoryAccessSnapshot::new(addr, bytes, visible_len, granules);
        }
        // Register the observed versions before copying the bytes. A writer
        // can otherwise publish between the copy and registration, making an
        // old snapshot appear to have the writer's new shared version.
        let versions = {
            let instance_ref = store.instance_mut(instance);
            let instance_ref = instance_ref.as_ref();
            let tmemory = instance_ref
                .get_tmemory(memory_index)
                .context("transactional memory operation targeted non-transactional memory")?;
            collect_tmemory_access_versions(tmemory, addr, len)?
        };
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .register_tmemory_access_versions(
                _owner_instance_key,
                memory_index.as_u32(),
                &versions,
            )?;
        let instance_ref = store.instance_mut(instance);
        let instance_ref = instance_ref.as_ref();
        let tmemory = instance_ref
            .get_tmemory(memory_index)
            .context("transactional memory operation targeted non-transactional memory")?;
        return collect_tmemory_access_snapshot(tmemory, addr, len);
    }

    {
        let snapshot_pages =
            snapshot_visible_tmemory_pages(store, instance, _owner_instance_key, memory_index)?;
        let access_pages = store
            .store_opaque_mut()
            .transaction_state_mut()
            .staged_memory_size_owned(_owner_instance_key, memory_index.as_u32())
            .unwrap_or(snapshot_pages);
        let page_size = crate::runtime::vm::memory::tmemory::WASM_PAGE_SIZE;
        let snapshot_byte_len = usize::try_from(snapshot_pages)
            .ok()
            .and_then(|pages| pages.checked_mul(page_size))
            .context("snapshot-visible tmemory size overflow")?;
        let access_byte_len = usize::try_from(access_pages)
            .ok()
            .and_then(|pages| pages.checked_mul(page_size))
            .context("transactional tmemory size overflow")?;
        let range_start =
            usize::try_from(addr).context("tmemory address does not fit host usize")?;
        let range_end = range_start
            .checked_add(len)
            .context("tmemory address overflow")?;
        ensure!(
            range_end <= access_byte_len,
            "out of bounds tmemory access: range {range_start}..{range_end} exceeds backing length {access_byte_len}"
        );
        let range = range_start..range_end;
        let visibility = store
            .store_opaque_mut()
            .transaction_state_mut()
            .active_visibility_read_context()?;
        let mut granules = Vec::new();
        let mut bytes = Vec::with_capacity(len);
        let mut current = range.start;

        while current < range.end {
            let granule_index = current / crate::runtime::transaction::TMEMORY_GRANULE_SIZE;
            let granule_start = granule_index
                .checked_mul(crate::runtime::transaction::TMEMORY_GRANULE_SIZE)
                .context("tmemory granule start overflow")?;
            let granule_end = granule_start
                .checked_add(crate::runtime::transaction::TMEMORY_GRANULE_SIZE)
                .context("tmemory granule end overflow")?
                .min(access_byte_len);
            let granule_range = granule_start..granule_end;
            let visible_bytes = if granule_start < snapshot_byte_len {
                let visible_end = granule_end.min(snapshot_byte_len);
                let current_len = visible_end - granule_start;
                let granule = GranuleId::TMemory {
                    instance: _owner_instance_key.map(InstanceId::as_u32),
                    memory_index: memory_index.as_u32(),
                    granule_index: u64::try_from(granule_index)
                        .context("tmemory granule index does not fit u64")?,
                };
                visibility.read_memory(granule, || {
                    let instance_ref = store.instance_mut(instance);
                    let instance_ref = instance_ref.as_ref();
                    let tmemory = instance_ref.get_tmemory(memory_index).context(
                        "transactional memory operation targeted non-transactional memory",
                    )?;
                    let snapshot = collect_tmemory_access_snapshot(
                        tmemory,
                        u64::try_from(granule_start)
                            .context("tmemory granule address does not fit u64")?,
                        current_len,
                    )?;
                    Ok(snapshot
                        .into_granules()
                        .into_iter()
                        .next()
                        .context("current tmemory snapshot is missing its granule")?
                        .into_bytes())
                })?
            } else {
                vec![0; granule_range.len()]
            };
            ensure!(
                visible_bytes.len() == granule_range.len(),
                "visible tmemory granule length mismatch"
            );
            let overlap_start = current - granule_start;
            let overlap_end = (range.end.min(granule_end)) - granule_start;
            bytes.extend_from_slice(&visible_bytes[overlap_start..overlap_end]);
            let current_version = current_tmemory_granule_version(
                store,
                instance,
                memory_index,
                u64::try_from(granule_index).context("tmemory granule index does not fit u64")?,
            )?;
            granules.push(TMemoryGranuleSnapshot::new(
                granule_index,
                granule_range,
                current_version,
                visible_bytes,
            )?);
            current = range.end.min(granule_end);
        }

        TMemoryAccessSnapshot::new(addr, bytes, access_byte_len, granules)
    }
}

fn current_granule_version(
    store: &mut dyn VMStore,
    instance: InstanceId,
    granule: GranuleId,
) -> Result<u64> {
    match granule {
        GranuleId::TMemory {
            instance: owner_instance,
            memory_index,
            granule_index,
        } => {
            let owner = owner_instance.map(InstanceId::from_u32).unwrap_or(instance);
            let memory_index = TMemoryIndex::from_u32(memory_index);
            current_tmemory_granule_version(store, owner, memory_index, granule_index)
        }
        GranuleId::Object { .. } | GranuleId::VolatileObject { .. } => {
            let store = store.store_opaque_mut();
            let (state, object_table) = store.transaction_state_and_object_table_mut();
            state.current_object_version_for_granule(granule, &*object_table)
        }
        GranuleId::TMemorySize { .. }
        | GranuleId::TGlobal { .. }
        | GranuleId::TTable { .. }
        | GranuleId::TTableSize { .. }
        | GranuleId::TData { .. }
        | GranuleId::TElem { .. } => Ok(store
            .store_opaque_mut()
            .transaction_state_mut()
            .versioned_granule_version(granule)),
    }
}

/// A helper structure to represent the return value of a memory or table growth
/// call.
///
/// This represents a byte or element-based count of the size of an item on the
/// host. For example a memory is how many bytes large the memory is, or a table
/// is how many elements large it is. It's assumed that the value here is never
/// -1 or -2 as that would mean the entire host address space is allocated which
/// is not possible.
struct AllocationSize(usize);

/// Special implementation for growth-related libcalls.
///
/// Here the optional return value means:
///
/// * `Some(val)` - the growth succeeded and the previous size of the item was
///   `val`.
/// * `None` - the growth failed.
///
/// The failure case returns -1 (or `usize::MAX` as an unsigned integer) and the
/// successful case returns the `val` itself. Note that -2 (`usize::MAX - 1`
/// when unsigned) is unwind as a sentinel to indicate an unwind as no valid
/// allocation can be that large.
unsafe impl HostResultHasUnwindSentinel for Option<AllocationSize> {
    type Abi = *mut u8;
    const SENTINEL: *mut u8 = (usize::MAX - 1) as *mut u8;

    fn into_abi(self) -> *mut u8 {
        match self {
            Some(size) => {
                debug_assert!(size.0 < (usize::MAX - 1));
                size.0 as *mut u8
            }
            None => usize::MAX as *mut u8,
        }
    }
}

/// Implementation of `table.grow`.
unsafe fn table_grow(
    store: &mut dyn VMStore,
    instance: InstanceId,
    defined_table_index: u32,
    delta: u64,
) -> Result<Option<AllocationSize>> {
    let defined_table_index = DefinedTableIndex::from_u32(defined_table_index);
    let (mut limiter, store) = store.resource_limiter_and_store_opaque();
    let limiter = limiter.as_mut();
    block_on!(store, async |store, _| unsafe {
        let result = store
            .instance_mut(instance)
            .defined_table_grow(defined_table_index, limiter, delta)
            .await?
            .map(AllocationSize);
        Ok(result)
    })?
}

fn passive_elem_segment_len(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem_index: u32,
) -> usize {
    let elem_index = PassiveElemIndex::from_u32(elem_index);
    store
        .instance_mut(instance)
        .passive_element_segment(elem_index)
        .len()
}

fn passive_elem_segment_base(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem_index: u32,
) -> *mut u8 {
    let elem_index = PassiveElemIndex::from_u32(elem_index);
    store
        .instance_mut(instance)
        .passive_element_segment(elem_index)
        .as_mut_ptr()
        .cast()
}

// Implementation of `elem.drop`.
fn passive_elem_segment_drop(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem_index: u32,
) -> Result<()> {
    let elem_index = PassiveElemIndex::from_u32(elem_index);
    let (gc_store, instance) = store.optional_gc_store_and_instance_mut(instance);
    instance.passive_elem_drop(gc_store, elem_index)?;
    Ok(())
}

fn passive_telem_segment_len(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem_index: u32,
) -> usize {
    let elem_index = PassiveTElemIndex::from_u32(elem_index);
    store
        .instance_mut(instance)
        .passive_telement_segment(elem_index)
        .len()
}

fn passive_telem_segment_base(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem_index: u32,
) -> *mut u8 {
    let elem_index = PassiveTElemIndex::from_u32(elem_index);
    store
        .instance_mut(instance)
        .passive_telement_segment(elem_index)
        .as_mut_ptr()
        .cast()
}

fn passive_telem_segment_drop(
    store: &mut dyn VMStore,
    instance: InstanceId,
    elem_index: u32,
) -> Result<()> {
    let elem_index = PassiveTElemIndex::from_u32(elem_index);
    let (gc_store, instance) = store.optional_gc_store_and_instance_mut(instance);
    instance.passive_telem_drop(gc_store, elem_index)?;
    Ok(())
}

// Implementation of `memory.copy`.
unsafe fn memory_copy(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    dst: *mut u8,
    src: *mut u8,
    len: usize,
) {
    let src = src.cast_const();
    // FIXME(#4203): this is known to not be sound in the presence of shared
    // memories.
    unsafe { src.copy_to(dst, len) }
}

unsafe fn memory_fill(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    dst: *mut u8,
    val: u32,
    len: usize,
) {
    // FIXME(#4203): this is known to not be sound in the presence of shared
    // memories.
    unsafe {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the libcall intentionally takes the raw 32-bit value, \
                      and semantically that's intentionally truncated"
        )]
        dst.write_bytes(val as u8, len);
    }
}

// Implementation of `ref.func`.
fn ref_func(store: &mut dyn VMStore, instance: InstanceId, func_index: u32) -> NonNull<u8> {
    let (instance, registry) = store.instance_and_module_registry_mut(instance);
    instance
        .get_func_ref(registry, FuncIndex::from_u32(func_index))
        .expect("ref_func: funcref should always be available for given func index")
        .cast()
}

// Returns a table entry after lazily initializing it.
fn table_get_lazy_init_func_ref(
    store: &mut dyn VMStore,
    instance: InstanceId,
    table_index: u32,
    index: u64,
) -> *mut u8 {
    let table_index = TableIndex::from_u32(table_index);
    let (instance, registry) = store.instance_and_module_registry_mut(instance);
    let table = instance.get_table_with_lazy_init(registry, table_index, core::iter::once(index));
    let elem = table
        .get_func(index)
        .expect("table access already bounds-checked");

    match elem {
        Some(ptr) => ptr.as_ptr().cast(),
        None => core::ptr::null_mut(),
    }
}

/// Drop a GC reference.
#[cfg(feature = "gc-drc")]
fn drop_gc_ref(store: &mut dyn VMStore, _instance: InstanceId, gc_ref: u32) {
    log::trace!("libcalls::drop_gc_ref({gc_ref:#x})");
    let gc_ref = VMGcRef::from_raw_u32(gc_ref).expect("non-null VMGcRef");
    store
        .store_opaque_mut()
        .unwrap_gc_store_mut()
        .drop_gc_ref(gc_ref);
}

/// Force a DRC GC cycle.
#[cfg(feature = "gc-drc")]
fn force_gc(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    let store = store.store_opaque_mut();
    block_on!(store, async |store, asyncness| {
        store.gc(None, None, None, asyncness).await?;
        Ok::<(), Error>(())
    })??;
    Ok(())
}

/// Grow the GC heap.
#[cfg(feature = "gc-null")]
fn grow_gc_heap(store: &mut dyn VMStore, _instance: InstanceId, bytes_needed: u64) -> Result<()> {
    let orig_len = u64::try_from(
        store
            .require_gc_store()?
            .gc_heap
            .vmmemory()
            .current_length(),
    )
    .unwrap();

    let (mut limiter, store) = store.resource_limiter_and_store_opaque();
    block_on!(store, async |store, asyncness| {
        // We error below if there's still not enough space; swallow
        // any growth failures here.
        let _ = store
            .grow_gc_heap(limiter.as_mut(), bytes_needed, asyncness)
            .await;
    })?;

    // JIT code relies on the memory having grown by `bytes_needed` bytes if
    // this libcall returns successfully, so trap if we didn't grow that much.
    let new_len = u64::try_from(
        store
            .require_gc_store()?
            .gc_heap
            .vmmemory()
            .current_length(),
    )
    .unwrap();
    if orig_len
        .checked_add(bytes_needed)
        .is_none_or(|expected_len| new_len < expected_len)
    {
        return Err(crate::Trap::AllocationTooLarge.into());
    }

    Ok(())
}

/// Allocate a raw, unininitialized GC object for Wasm code.
///
/// The Wasm code is responsible for initializing the object.
#[cfg(any(feature = "gc-drc", feature = "gc-copying"))]
fn gc_alloc_raw(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    kind_and_reserved: u32,
    shared_type_index: u32,
    size: u32,
    align: u32,
) -> Result<core::num::NonZeroU32> {
    use crate::vm::VMGcHeader;
    use core::alloc::Layout;
    use wasmtime_environ::{VMGcKind, VMSharedTypeIndex};

    let kind = VMGcKind::from_high_bits_of_u32(kind_and_reserved);
    log::trace!("gc_alloc_raw(kind={kind:?}, size={size}, align={align})");

    let shared_type_index = VMSharedTypeIndex::from_u32(shared_type_index);
    let mut header = VMGcHeader::from_kind_and_index(kind, shared_type_index);
    header.set_reserved_u26(kind_and_reserved & VMGcKind::UNUSED_MASK);

    let size = usize::try_from(size).unwrap();
    let align = usize::try_from(align).unwrap();
    assert!(align.is_power_of_two());
    let layout = Layout::from_size_align(size, align).map_err(|e| {
        let err = Error::from(crate::Trap::AllocationTooLarge);
        err.context(e)
    })?;

    // Fast path: when the GC store already exists, try to allocate directly to
    // skip the async/fiber machinery.
    let opaque = store.store_opaque_mut();
    if let Some(gc_store) = opaque.try_gc_store_mut() {
        if let Ok(gc_ref) = gc_store.alloc_raw(header, layout)? {
            let raw = gc_store.expose_gc_ref_to_wasm(gc_ref)?;
            return Ok(raw);
        }
    }

    let (mut limiter, store) = store.resource_limiter_and_store_opaque();
    block_on!(store, async |store, asyncness| {
        let gc_ref = store
            .retry_after_gc_async(limiter.as_mut(), (), asyncness, |store, ()| {
                store
                    .unwrap_gc_store_mut()
                    .alloc_raw(header, layout)?
                    .map_err(|bytes_needed| crate::GcHeapOutOfMemory::new((), bytes_needed).into())
            })
            .await?;

        store.unwrap_gc_store_mut().expose_gc_ref_to_wasm(gc_ref)
    })?
}

// Intern a `funcref` into the GC heap, returning its `FuncRefTableId`.
//
// This libcall may not GC.
#[cfg(feature = "gc")]
unsafe fn intern_func_ref_for_gc_heap(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    func_ref: *mut u8,
) -> Result<u32> {
    use crate::runtime::vm::vmcontext::VMFuncRef;
    use crate::{store::AutoAssertNoGc, vm::SendSyncPtr};
    use core::ptr::NonNull;

    let mut store = AutoAssertNoGc::new(store.store_opaque_mut());

    let func_ref = func_ref.cast::<VMFuncRef>();
    let func_ref = NonNull::new(func_ref).map(SendSyncPtr::new);

    let func_ref_id = unsafe {
        store
            .require_gc_store_mut()?
            .func_ref_table
            .intern(func_ref)
    };
    Ok(func_ref_id.into_raw())
}

// Get the raw `VMFuncRef` pointer associated with a `FuncRefTableId` from an
// earlier `intern_func_ref_for_gc_heap` call.
//
// This libcall may not GC.
#[cfg(feature = "gc")]
fn get_interned_func_ref(
    store: &mut dyn VMStore,
    instance: InstanceId,
    func_ref_id: u32,
    module_interned_type_index: u32,
) -> Result<*mut u8> {
    use super::FuncRefTableId;
    use crate::store::AutoAssertNoGc;
    use wasmtime_environ::{ModuleInternedTypeIndex, packed_option::ReservedValue};

    let store = AutoAssertNoGc::new(store.store_opaque_mut());

    let func_ref_id = FuncRefTableId::from_raw(func_ref_id);
    let module_interned_type_index = ModuleInternedTypeIndex::from_bits(module_interned_type_index);

    let func_ref = if module_interned_type_index.is_reserved_value() {
        store
            .unwrap_gc_store()
            .func_ref_table
            .get_untyped(func_ref_id)?
    } else {
        let types = store.engine().signatures();
        let engine_ty = store
            .instance(instance)
            .engine_type_index(module_interned_type_index);
        store
            .unwrap_gc_store()
            .func_ref_table
            .get_typed(types, func_ref_id, engine_ty)?
    };

    Ok(func_ref.map_or(core::ptr::null_mut(), |f| f.as_ptr().cast()))
}

#[cfg(feature = "gc")]
fn is_subtype(
    store: &mut dyn VMStore,
    _instance: InstanceId,
    actual_engine_type: u32,
    expected_engine_type: u32,
) -> u32 {
    use wasmtime_environ::VMSharedTypeIndex;

    let actual = VMSharedTypeIndex::from_u32(actual_engine_type);
    let expected = VMSharedTypeIndex::from_u32(expected_engine_type);
    let is_subtype = store.is_subtype_cached(actual, expected);

    log::trace!("is_subtype(actual={actual:?}, expected={expected:?}) -> {is_subtype}",);
    u32::from(is_subtype)
}

// Implementation of `memory.atomic.notify` for locally defined memories.
#[cfg(feature = "threads")]
fn memory_atomic_notify(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: u32,
    addr_index: u64,
    count: u32,
) -> Result<u32, Trap> {
    let memory = DefinedMemoryIndex::from_u32(memory_index);
    store
        .instance_mut(instance)
        .get_defined_memory_mut(memory)
        .atomic_notify(addr_index, count)
}

// Implementation of `memory.atomic.wait32` for locally defined memories.
#[cfg(feature = "threads")]
fn memory_atomic_wait32(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: u32,
    addr_index: u64,
    expected: u32,
    timeout: u64,
) -> Result<u32, Trap> {
    // Scalar-only boundary: release admission before any blocking or callback.
    #[cfg(feature = "transaction")]
    store
        .store_opaque()
        .transaction_state()
        .set_mutator_enabled(false);
    let timeout = (timeout as i64 >= 0).then(|| Duration::from_nanos(timeout));
    let memory = DefinedMemoryIndex::from_u32(memory_index);
    Ok(store
        .instance_mut(instance)
        .get_defined_memory_mut(memory)
        .atomic_wait32(addr_index, expected, timeout)? as u32)
}

// Implementation of `memory.atomic.wait64` for locally defined memories.
#[cfg(feature = "threads")]
fn memory_atomic_wait64(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: u32,
    addr_index: u64,
    expected: u64,
    timeout: u64,
) -> Result<u32, Trap> {
    // Scalar-only boundary: release admission before any blocking or callback.
    #[cfg(feature = "transaction")]
    store
        .store_opaque()
        .transaction_state()
        .set_mutator_enabled(false);
    let timeout = (timeout as i64 >= 0).then(|| Duration::from_nanos(timeout));
    let memory = DefinedMemoryIndex::from_u32(memory_index);
    Ok(store
        .instance_mut(instance)
        .get_defined_memory_mut(memory)
        .atomic_wait64(addr_index, expected, timeout)? as u32)
}

// Hook for when an instance runs out of fuel.
fn out_of_gas(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    // Scalar-only boundary: release admission before any blocking or callback.
    #[cfg(feature = "transaction")]
    store
        .store_opaque()
        .transaction_state()
        .set_mutator_enabled(false);
    block_on!(store, async |store, _| {
        if !store.refuel() {
            return Err(Trap::OutOfFuel.into());
        }
        #[cfg(feature = "async")]
        if store.fuel_yield_interval.is_some() {
            store.yield_now().await;
        }
        Ok(())
    })?
}

// Hook for when an instance observes that the epoch has changed.
#[cfg(target_has_atomic = "64")]
fn new_epoch(store: &mut dyn VMStore, _instance: InstanceId) -> Result<NextEpoch> {
    // Scalar-only boundary: release admission before any blocking or callback.
    #[cfg(feature = "transaction")]
    store
        .store_opaque()
        .transaction_state()
        .set_mutator_enabled(false);
    use crate::UpdateDeadline;

    #[cfg(feature = "debug")]
    {
        store.block_on_debug_handler(crate::DebugEvent::EpochYield)?;
    }

    let update_deadline = store.new_epoch_updated_deadline()?;
    block_on!(store, async move |store, asyncness| {
        #[cfg(not(feature = "async"))]
        let _ = asyncness;

        let delta = match update_deadline {
            UpdateDeadline::Interrupt => return Err(Trap::Interrupt.into()),
            UpdateDeadline::Continue(delta) => delta,

            // Note that custom errors are used here to avoid tripping up on the
            // `block_on!` message that otherwise assumes
            // async-configuration-after-the-fact.
            #[cfg(feature = "async")]
            UpdateDeadline::Yield(delta) => {
                if asyncness != Asyncness::Yes {
                    bail!(
                        "cannot use `UpdateDeadline::Yield` without using \
                         an async wasm entrypoint",
                    );
                }
                store.yield_now().await;
                delta
            }
            #[cfg(feature = "async")]
            UpdateDeadline::YieldCustom(delta, future) => {
                if asyncness != Asyncness::Yes {
                    bail!(
                        "cannot use `UpdateDeadline::YieldCustom` without using \
                         an async wasm entrypoint",
                    );
                }
                future.await;
                delta
            }
        };

        // Set a new deadline and return the new epoch deadline so
        // the Wasm code doesn't have to reload it.
        store.set_epoch_deadline(delta);
        Ok(NextEpoch(store.get_epoch_deadline()))
    })?
}

struct NextEpoch(u64);

unsafe impl HostResultHasUnwindSentinel for NextEpoch {
    type Abi = u64;
    const SENTINEL: u64 = u64::MAX;
    fn into_abi(self) -> u64 {
        self.0
    }
}

// Hook for validating malloc using wmemcheck_state.
#[cfg(feature = "wmemcheck")]
fn check_malloc(store: &mut dyn VMStore, instance: InstanceId, addr: u32, len: u32) -> Result<()> {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        let result = wmemcheck_state.malloc(addr as usize, len as usize);
        wmemcheck_state.memcheck_on();
        match result {
            Ok(()) => {}
            Err(DoubleMalloc { addr, len }) => {
                bail!("Double malloc at addr {:#x} of size {}", addr, len)
            }
            Err(OutOfBounds { addr, len }) => {
                bail!("Malloc out of bounds at addr {:#x} of size {}", addr, len);
            }
            _ => {
                panic!("unreachable")
            }
        }
    }
    Ok(())
}

// Hook for validating free using wmemcheck_state.
#[cfg(feature = "wmemcheck")]
fn check_free(store: &mut dyn VMStore, instance: InstanceId, addr: u32) -> Result<()> {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        let result = wmemcheck_state.free(addr as usize);
        wmemcheck_state.memcheck_on();
        match result {
            Ok(()) => {}
            Err(InvalidFree { addr }) => {
                bail!("Invalid free at addr {:#x}", addr)
            }
            _ => {
                panic!("unreachable")
            }
        }
    }
    Ok(())
}

// Hook for validating load using wmemcheck_state.
#[cfg(feature = "wmemcheck")]
fn check_load(
    store: &mut dyn VMStore,
    instance: InstanceId,
    num_bytes: u32,
    addr: u32,
    offset: u32,
) -> Result<()> {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        let result = wmemcheck_state.read(addr as usize + offset as usize, num_bytes as usize);
        match result {
            Ok(()) => {}
            Err(InvalidRead { addr, len }) => {
                bail!("Invalid load at addr {:#x} of size {}", addr, len);
            }
            Err(OutOfBounds { addr, len }) => {
                bail!("Load out of bounds at addr {:#x} of size {}", addr, len);
            }
            _ => {
                panic!("unreachable")
            }
        }
    }
    Ok(())
}

// Hook for validating store using wmemcheck_state.
#[cfg(feature = "wmemcheck")]
fn check_store(
    store: &mut dyn VMStore,
    instance: InstanceId,
    num_bytes: u32,
    addr: u32,
    offset: u32,
) -> Result<()> {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        let result = wmemcheck_state.write(addr as usize + offset as usize, num_bytes as usize);
        match result {
            Ok(()) => {}
            Err(InvalidWrite { addr, len }) => {
                bail!("Invalid store at addr {:#x} of size {}", addr, len)
            }
            Err(OutOfBounds { addr, len }) => {
                bail!("Store out of bounds at addr {:#x} of size {}", addr, len)
            }
            _ => {
                panic!("unreachable")
            }
        }
    }
    Ok(())
}

// Hook for turning wmemcheck load/store validation off when entering a malloc function.
#[cfg(feature = "wmemcheck")]
fn malloc_start(store: &mut dyn VMStore, instance: InstanceId) {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        wmemcheck_state.memcheck_off();
    }
}

// Hook for turning wmemcheck load/store validation off when entering a free function.
#[cfg(feature = "wmemcheck")]
fn free_start(store: &mut dyn VMStore, instance: InstanceId) {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        wmemcheck_state.memcheck_off();
    }
}

// Hook for tracking wasm stack updates using wmemcheck_state.
#[cfg(feature = "wmemcheck")]
fn update_stack_pointer(_store: &mut dyn VMStore, _instance: InstanceId, _value: u32) {
    // TODO: stack-tracing has yet to be finalized. All memory below
    // the address of the top of the stack is marked as valid for
    // loads and stores.
    // if let Some(wmemcheck_state) = &mut instance.wmemcheck_state {
    //     instance.wmemcheck_state.update_stack_pointer(value as usize);
    // }
}

// Hook updating wmemcheck_state memory state vector every time memory.grow is called.
#[cfg(feature = "wmemcheck")]
fn update_mem_size(store: &mut dyn VMStore, instance: InstanceId, num_pages: u32) {
    let instance = store.instance_mut(instance);
    if let Some(wmemcheck_state) = instance.wmemcheck_state_mut() {
        const KIB: usize = 1024;
        let num_bytes = num_pages as usize * 64 * KIB;
        wmemcheck_state.update_mem_size(num_bytes);
    }
}

fn floor_f32(_store: &mut dyn VMStore, _instance: InstanceId, val: f32) -> f32 {
    val.wasm_floor()
}

fn floor_f64(_store: &mut dyn VMStore, _instance: InstanceId, val: f64) -> f64 {
    val.wasm_floor()
}

fn ceil_f32(_store: &mut dyn VMStore, _instance: InstanceId, val: f32) -> f32 {
    val.wasm_ceil()
}

fn ceil_f64(_store: &mut dyn VMStore, _instance: InstanceId, val: f64) -> f64 {
    val.wasm_ceil()
}

fn trunc_f32(_store: &mut dyn VMStore, _instance: InstanceId, val: f32) -> f32 {
    val.wasm_trunc()
}

fn trunc_f64(_store: &mut dyn VMStore, _instance: InstanceId, val: f64) -> f64 {
    val.wasm_trunc()
}

fn nearest_f32(_store: &mut dyn VMStore, _instance: InstanceId, val: f32) -> f32 {
    val.wasm_nearest()
}

fn nearest_f64(_store: &mut dyn VMStore, _instance: InstanceId, val: f64) -> f64 {
    val.wasm_nearest()
}

// This intrinsic is only used on x86_64 platforms as an implementation of
// the `i8x16.swizzle` instruction when `pshufb` in SSSE3 is not available.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
fn i8x16_swizzle(_store: &mut dyn VMStore, _instance: InstanceId, a: i8x16, b: i8x16) -> i8x16 {
    union U {
        reg: i8x16,
        mem: [u8; 16],
    }

    unsafe {
        let a = U { reg: a }.mem;
        let b = U { reg: b }.mem;

        // Use the `swizzle` semantics of returning 0 on any out-of-bounds
        // index, rather than the x86 pshufb semantics, since Wasmtime uses
        // this to implement `i8x16.swizzle`.
        let select = |arr: &[u8; 16], byte: u8| {
            if byte >= 16 { 0x00 } else { arr[byte as usize] }
        };

        U {
            mem: [
                select(&a, b[0]),
                select(&a, b[1]),
                select(&a, b[2]),
                select(&a, b[3]),
                select(&a, b[4]),
                select(&a, b[5]),
                select(&a, b[6]),
                select(&a, b[7]),
                select(&a, b[8]),
                select(&a, b[9]),
                select(&a, b[10]),
                select(&a, b[11]),
                select(&a, b[12]),
                select(&a, b[13]),
                select(&a, b[14]),
                select(&a, b[15]),
            ],
        }
        .reg
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "sse")))]
fn i8x16_swizzle(_store: &mut dyn VMStore, _instance: InstanceId, _a: i8x16, _b: i8x16) -> i8x16 {
    unreachable!()
}

// This intrinsic is only used on x86_64 platforms as an implementation of
// the `i8x16.shuffle` instruction when `pshufb` in SSSE3 is not available.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
fn i8x16_shuffle(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    a: i8x16,
    b: i8x16,
    c: i8x16,
) -> i8x16 {
    union U {
        reg: i8x16,
        mem: [u8; 16],
    }

    unsafe {
        let ab = [U { reg: a }.mem, U { reg: b }.mem];
        let c = U { reg: c }.mem;

        // Use the `shuffle` semantics of returning 0 on any out-of-bounds
        // index, rather than the x86 pshufb semantics, since Wasmtime uses
        // this to implement `i8x16.shuffle`.
        let select = |arr: &[[u8; 16]; 2], byte: u8| {
            if byte >= 32 {
                0x00
            } else if byte >= 16 {
                arr[1][byte as usize - 16]
            } else {
                arr[0][byte as usize]
            }
        };

        U {
            mem: [
                select(&ab, c[0]),
                select(&ab, c[1]),
                select(&ab, c[2]),
                select(&ab, c[3]),
                select(&ab, c[4]),
                select(&ab, c[5]),
                select(&ab, c[6]),
                select(&ab, c[7]),
                select(&ab, c[8]),
                select(&ab, c[9]),
                select(&ab, c[10]),
                select(&ab, c[11]),
                select(&ab, c[12]),
                select(&ab, c[13]),
                select(&ab, c[14]),
                select(&ab, c[15]),
            ],
        }
        .reg
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "sse")))]
fn i8x16_shuffle(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    _a: i8x16,
    _b: i8x16,
    _c: i8x16,
) -> i8x16 {
    unreachable!()
}

fn fma_f32x4(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    x: f32x4,
    y: f32x4,
    z: f32x4,
) -> f32x4 {
    union U {
        reg: f32x4,
        mem: [f32; 4],
    }

    unsafe {
        let x = U { reg: x }.mem;
        let y = U { reg: y }.mem;
        let z = U { reg: z }.mem;

        U {
            mem: [
                x[0].wasm_mul_add(y[0], z[0]),
                x[1].wasm_mul_add(y[1], z[1]),
                x[2].wasm_mul_add(y[2], z[2]),
                x[3].wasm_mul_add(y[3], z[3]),
            ],
        }
        .reg
    }
}

fn fma_f64x2(
    _store: &mut dyn VMStore,
    _instance: InstanceId,
    x: f64x2,
    y: f64x2,
    z: f64x2,
) -> f64x2 {
    union U {
        reg: f64x2,
        mem: [f64; 2],
    }

    unsafe {
        let x = U { reg: x }.mem;
        let y = U { reg: y }.mem;
        let z = U { reg: z }.mem;

        U {
            mem: [x[0].wasm_mul_add(y[0], z[0]), x[1].wasm_mul_add(y[1], z[1])],
        }
        .reg
    }
}

/// This intrinsic is just used to record trap information.
///
/// The `Infallible` "ok" type here means that this never returns success, it
/// only ever returns an error, and this hooks into the machinery to handle
/// `Result` values to record such trap information.
fn trap(_store: &mut dyn VMStore, _instance: InstanceId, code: u8) -> Result<Infallible> {
    match CompiledTrap::from_u8(code).unwrap() {
        CompiledTrap::Normal(trap) => Err(trap.into()),
        CompiledTrap::InternalAssert => bail_bug!("internal assert hit in wasm"),
        CompiledTrap::GcHeapCorrupt => bail_bug!("GC heap corruption detected"),
    }
}

fn raise(store: &mut dyn VMStore, _instance: InstanceId) {
    // SAFETY: this is only called from compiled wasm so we know that wasm has
    // already been entered. It's a dynamic safety precondition that the trap
    // information has already been arranged to be present.
    unsafe { crate::runtime::vm::traphandlers::raise_preexisting_trap(store) }
}

// Builtins for continuations. These are thin wrappers around the
// respective definitions in stack_switching.rs.
#[cfg(feature = "stack-switching")]
fn cont_new(
    store: &mut dyn VMStore,
    instance: InstanceId,
    func: *mut u8,
    param_count: u32,
    result_count: u32,
) -> Result<Option<AllocationSize>> {
    let ans =
        crate::vm::stack_switching::cont_new(store, instance, func, param_count, result_count)?;
    Ok(Some(AllocationSize(ans.cast::<u8>() as usize)))
}

#[cfg(feature = "gc")]
fn get_instance_id(_store: &mut dyn VMStore, instance: InstanceId) -> u32 {
    instance.as_u32()
}

#[cfg(feature = "gc")]
fn throw_ref(store: &mut dyn VMStore, _instance: InstanceId, exnref: u32) -> Result<()> {
    let exnref = VMGcRef::from_raw_u32(exnref).ok_or_else(|| Trap::NullReference)?;
    preserve_exception_payload_objects(store.store_opaque_mut(), &exnref)?;
    Err(store.set_pending_exception(&exnref))
}

/// Mark the transaction-local objects an exception's payload names as
/// escaping, before it unwinds. An exception can outlive the transaction that
/// threw it (`catch_all_ref` keeps it in a local or global across the commit,
/// as Kotlin's `finally` does), and a commit retains a local object only when
/// something marks it. Every addressing mode stores the object's transaction
/// ref handle in the payload field (`ExternAddressing::EXCEPTION_PAYLOAD_CONVERTS`),
/// so the mark is the same for all of them. Without a local object nothing can
/// need it, which keeps a throw outside a transaction at one check.
#[cfg(feature = "gc")]
fn preserve_exception_payload_objects(store: &mut StoreOpaque, exnref: &VMGcRef) -> Result<()> {
    if !store.transaction_state().has_transaction_local_objects() {
        return Ok(());
    }
    let index = store
        .require_gc_store()?
        .header(exnref)?
        .ty()
        .context("exception object has no type")?;
    let ty = crate::ExnType::from_shared_type_index(store.engine(), index);
    let layout = match store.engine().signatures().layout(index) {
        Some(wasmtime_environ::GcLayout::Struct(layout)) => layout,
        _ => bail!("exception type has no struct layout"),
    };
    let mut handles = Vec::new();
    for (field, offset) in ty.fields().zip(layout.fields.iter().map(|f| f.offset)) {
        let crate::StorageType::ValType(crate::ValType::Ref(reference)) = field.element_type()
        else {
            continue;
        };
        // Transactional externrefs are native externrefs, never handles.
        if !reference.is_transactional_ref()
            || reference.heap_type().top() == crate::HeapTopType::Extern
        {
            continue;
        }
        handles.push(
            store
                .require_gc_store_mut()?
                .gc_object_data(exnref)?
                .read_u32(offset)?,
        );
    }
    let state = store.transaction_state_mut();
    for handle in handles {
        state.preserve_local_object_for_handle(handle);
    }
    Ok(())
}

fn breakpoint(store: &mut dyn VMStore, _instance: InstanceId) -> Result<()> {
    #[cfg(feature = "debug")]
    {
        store.block_on_debug_handler(crate::DebugEvent::Breakpoint)?;
    }
    // Avoid unused-argument warning in no-debugger builds.
    let _ = store;
    Ok(())
}

#[cfg(all(
    test,
    feature = "transaction-mvcc",
    feature = "transaction-address-offset",
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
#[path = "libcalls/commit_retry_tests.rs"]
mod commit_retry_tests;

#[cfg(all(
    test,
    feature = "transaction-address-offset",
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
#[path = "libcalls/staged_extern_tests.rs"]
mod staged_extern_tests;

#[cfg(all(
    test,
    feature = "transaction-address-offset",
    feature = "transaction-mvcc",
    feature = "cranelift",
    feature = "gc",
    feature = "wat"
))]
#[path = "libcalls/portable_extern_tests.rs"]
mod portable_extern_tests;

#[cfg(test)]
#[path = "libcalls/snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AsContextMut;
    use crate::runtime::transaction::{
        OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT, ObjectId, ObjectKind, ObjectPayload,
        encode_object_record_for_recovery, type_layout::TypeLayoutRegistry,
    };

    #[cfg(all(feature = "gc", feature = "transaction"))]
    #[test]
    fn transaction_externalization_does_not_leak_lifo_roots() {
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        let before = store.as_context_mut().0.gc_roots().enter_lifo_scope();

        for raw in [1, 3, 5, 7] {
            let context = store.as_context_mut();
            transaction_textern_convert_tany(context.0, InstanceId::from_u32(0), raw).unwrap();
        }

        let after = store.as_context_mut().0.gc_roots().enter_lifo_scope();
        assert_eq!(after, before, "externalization leaked hidden LIFO roots");
    }

    #[cfg(all(feature = "gc", feature = "transaction"))]
    #[test]
    fn transaction_external_genuine_conversions_do_not_leak_lifo_roots() {
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        let _transaction_scope = store.as_context_mut().0.transaction_enter_extern_scope();
        let handle = {
            let mut scope = crate::RootScope::new(&mut store);
            let reference = ExternRef::new(&mut scope, 761_u32).unwrap();
            scope
                .as_context_mut()
                .0
                .transaction_extern_handle(reference)
                .unwrap()
        };

        store.gc(None).unwrap();
        let before = store.as_context_mut().0.gc_roots().enter_lifo_scope();
        for _ in 0..4 {
            let context = store.as_context_mut();
            let raw = transaction_textern_convert_tany(context.0, InstanceId::from_u32(0), handle)
                .unwrap();
            assert_ne!(raw, 0);
            let context = store.as_context_mut();
            let recovered =
                transaction_tany_convert_textern(context.0, InstanceId::from_u32(0), raw).unwrap();
            assert_eq!(recovered.0, handle);
            store.gc(None).unwrap();
        }
        let after = store.as_context_mut().0.gc_roots().enter_lifo_scope();

        assert_eq!(
            after, before,
            "genuine external conversion leaked hidden LIFO roots"
        );
    }

    #[cfg(all(feature = "gc", feature = "transaction"))]
    #[test]
    fn malformed_externalized_result_aborts_active_transaction() {
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        store.transaction_state_mut().begin().unwrap();

        let context = store.as_context_mut();
        let error =
            transaction_preserve_textern_result(context.0, InstanceId::from_u32(0), u32::MAX)
                .unwrap_err();

        assert!(error.to_string().contains("GC heap"), "{error:?}");
        assert_eq!(store.transaction_state().active_transaction(), None);
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn transaction_constructor_boundary_existing_operation_and_abort_errors_are_combined() {
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        let context = store.as_context_mut();
        let vm_store = context.0;
        let runtime = vm_store.store_opaque().transaction_region_runtime().clone();
        let visibility = runtime.visibility_for_test();

        assert!(begin_transaction_constructor_boundary(vm_store).unwrap());
        runtime.fail_release_transaction_once_for_test();
        let began = begin_transaction_constructor_boundary(vm_store).unwrap();
        assert!(!began);
        let operation = Err::<u32, _>(crate::format_err!("injected constructor operation failure"));
        let finish = finish_transaction_constructor_boundary(vm_store, began, &operation);
        let error = combine_operation_and_cleanup_results(
            operation,
            finish,
            "failed to finish transaction constructor boundary",
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("injected constructor operation failure"),
            "{message}"
        );
        assert!(
            message.contains("injected release transaction failure"),
            "{message}"
        );
        assert_eq!(
            vm_store
                .store_opaque()
                .transaction_state()
                .active_transaction(),
            None
        );
        assert_eq!(
            visibility.snapshot_lifecycle_counts_for_test().unwrap(),
            (0, 1, 1, 0)
        );
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn transaction_constructor_boundary_commit_start_failure_aborts_auto_started_transaction() {
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        let context = store.as_context_mut();
        let vm_store = context.0;
        let runtime = vm_store.store_opaque().transaction_region_runtime().clone();
        let visibility = runtime.visibility_for_test();

        let began = begin_transaction_constructor_boundary(vm_store).unwrap();
        assert!(began);
        runtime.poison_lock_authority_for_test();
        let operation = Ok(7u32);
        let finish = finish_transaction_constructor_boundary(vm_store, began, &operation);
        let error = combine_operation_and_cleanup_results(
            operation,
            finish,
            "failed to finish transaction constructor boundary",
        )
        .unwrap_err();
        assert!(error.to_string().contains("lock poisoned"), "{error:?}");
        assert_eq!(
            vm_store
                .store_opaque()
                .transaction_state()
                .active_transaction(),
            None
        );
        assert_eq!(
            visibility.snapshot_lifecycle_counts_for_test().unwrap(),
            (0, 1, 1, 0)
        );
    }

    fn recovered_struct_winner(
        source: &crate::runtime::vm::block_region::SyntheticRecoveredWinnerSourceHandle,
        object_id: ObjectId,
        version: u32,
        fields: Vec<ObjectValue>,
    ) -> crate::runtime::vm::RecoveredObjectWinner {
        let record_bytes = encode_object_record_for_recovery(
            object_id.object_index,
            version,
            ObjectKind::Struct as u16,
            crate::runtime::transaction::type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            &ObjectPayload::Struct(fields),
        )
        .unwrap();
        let data_record = crate::runtime::vm::TMemory::encode_publication_data_record(
            crate::runtime::vm::pack_object_granule_id(
                crate::runtime::vm::PackedGranuleDomain::TStruct,
                object_id.object_index,
            )
            .unwrap(),
            version,
            crate::runtime::vm::PackedGranuleDomain::TStruct as u16,
            crate::runtime::transaction::type_layout::TypeLayoutId::DEFAULT_STRUCT.get(),
            &record_bytes,
        )
        .unwrap();
        let data_record_offset =
            crate::runtime::vm::block_region::register_synthetic_recovered_winner_data_record_for_test(
                source,
                &data_record,
            );
        crate::runtime::vm::RecoveredObjectWinner {
            object_id: object_id.object_index,
            version,
            kind: ObjectKind::Struct as u16,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::DEFAULT_STRUCT
                .get(),
            data_block: 0,
            data_offset: 0,
            data_record_offset,
            record_len: record_bytes.len() as u64,
        }
    }

    // A physical direct reference needs both the mapped record and the runtime
    // that owns that mapping. A synthetic winner alone only supplies identity.
    fn recovered_abi_fixture(
        root: ObjectId,
        child: ObjectId,
    ) -> (tempfile::TempDir, TransactionState, ObjectTable) {
        use crate::runtime::transaction::TransactionRegionRuntime;
        use crate::runtime::transaction::persist::{PendingPublication, TxDurableLog};
        use crate::runtime::transaction::type_layout::{
            PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId,
        };
        use crate::runtime::vm::PackedGranuleDomain;

        // Durable fields are serialized as tag:u32 + low:u64 + high:u64,
        // independently of their native scalar/reference width or C padding.
        const VALUE_BYTES: u32 = 4 + 8 + 8;
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::default();
        let mut state = TransactionState::default();
        state.set_shared_region_runtime(Some(runtime.clone()));
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &dir.path().join("abi.log"),
            64,
            None,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap();
        let mut publications = Vec::new();
        for (object, id, value, kind) in [
            (
                root,
                101,
                ObjectValue::Ref(Some(child)),
                TraceSlotKind::ObjectRef,
            ),
            (child, 102, ObjectValue::I32(9), TraceSlotKind::Scalar),
        ] {
            log.ensure_type_layout(&PersistentTypeLayout::Struct {
                id: TypeLayoutId::new(id).unwrap(),
                fingerprint: 0x6162_6900 + u64::from(id),
                body_size: VALUE_BYTES,
                fields: vec![StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: VALUE_BYTES,
                    kind,
                }],
            })
            .unwrap();
            let bytes = encode_object_record_for_recovery(
                object.object_index,
                1,
                ObjectKind::Struct as u16,
                id,
                &ObjectPayload::Struct(vec![value]),
            )
            .unwrap();
            publications.push(
                PendingPublication::persistent_object(
                    PackedGranuleDomain::TStruct,
                    object.object_index,
                    1,
                    id,
                    bytes,
                )
                .unwrap(),
            );
        }
        publications.push(
            PendingPublication::persistent_global_root(0, 1, [Some(root.object_index)]).unwrap(),
        );
        let mut fixture =
            crate::runtime::transaction::persist::test_support::PublicationFixture::with_runtime(
                runtime.clone(),
            );
        crate::runtime::transaction::persist::test_support::publish_bound_publications_for_test(
            &mut log,
            &mut fixture,
            1,
            &publications,
        )
        .unwrap();
        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        let winners = recovered.materialize_reachable_objects().unwrap();
        assert_eq!(winners.len(), 2);
        let mut objects = ObjectTable::default();
        objects
            .rebuild_from_mapped_recovered_object_winners(
                &recovered.type_layouts,
                &winners,
                log.cloned_mapped_region_source().unwrap(),
            )
            .unwrap();
        assert_eq!(
            objects.payload(root).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::Ref(Some(child))])
        );
        assert_eq!(
            objects.payload(child).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(9)])
        );
        state.install_durable_log(log).unwrap();
        (dir, state, objects)
    }

    fn selected_volatile_handle(objects: &mut ObjectTable, object: ObjectId) -> TransactionRefBits {
        let handle = objects
            .transaction_ref_handle_for_object_id(object)
            .unwrap();
        SelectedAddressing::encode_volatile(handle).unwrap().bits()
    }

    fn assert_selected_abi_object(
        state: &TransactionState,
        objects: &ObjectTable,
        raw: u64,
        object: ObjectId,
    ) {
        let handle = TransactionRefBits::try_from(raw).unwrap();
        assert_eq!(
            state
                .object_id_for_transaction_ref_handle(objects, handle)
                .unwrap(),
            object
        );
        if SELECTED_IS_OFFSET {
            use crate::runtime::transaction::direct_address::DirectRef;
            assert_eq!(core::mem::size_of::<TransactionRefBits>(), 8);
            match DirectRef::decode(raw).unwrap() {
                DirectRef::Volatile(_) => assert!(raw > u64::from(u32::MAX)),
                DirectRef::Persistent(_) => {}
                _ => panic!("selected ABI did not name an object"),
            }
        } else {
            assert_eq!(
                objects
                    .object_id_for_transaction_ref_handle(u32::try_from(raw).unwrap())
                    .unwrap(),
                object
            );
        }
    }

    #[test]
    fn object_value_abi_roundtrips_transaction_handle_for_large_object_id() {
        let full_width_object_id = ObjectId {
            object_index: u64::from(u32::MAX) + 1,
        };
        let durable_raw =
            crate::runtime::transaction::PersistentObjectRefRaw::from_optional_object_id(Some(
                full_width_object_id,
            ))
            .unwrap();
        assert!(durable_raw.as_raw() > u64::from(u32::MAX));

        // Sparse object identity is independent of live reference width. Keep
        // the smaller fixture on hosts whose slot indices cannot hold this ID.
        let root = ObjectId { object_index: 41 };
        let child = if usize::BITS > 32 {
            full_width_object_id
        } else {
            ObjectId { object_index: 42 }
        };
        let (_dir, mut state, mut objects) = recovered_abi_fixture(root, child);
        let expected_handle = state
            .transaction_ref_handle_for_object_id_avoiding(&mut objects, child, |_| false)
            .unwrap();
        let mut durable_refs = DurableReferenceRegistry::default();

        let abi = live_transaction_abi_from_object_value(
            &mut durable_refs,
            &mut state,
            &mut objects,
            &ObjectValue::Ref(Some(child)),
        )
        .unwrap();
        let (tag, low, high) = abi.as_parts();
        assert_eq!(tag, OBJECT_VALUE_ABI_TAG_REF);
        assert_eq!(low, u64::from(expected_handle));
        assert_eq!(high, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT);
        assert_selected_abi_object(&state, &objects, low, child);
        assert_eq!(
            object_value_from_transaction_abi(&mut durable_refs, Some(&state), &mut objects, abi)
                .unwrap(),
            ObjectValue::Ref(Some(child))
        );
    }

    #[test]
    fn object_value_abi_roundtrips_recovered_persistent_object_ref_without_gc_ref() {
        let root = ObjectId { object_index: 41 };
        let child = ObjectId { object_index: 42 };
        let (_dir, mut state, mut objects) = recovered_abi_fixture(root, child);
        let expected_handle = state
            .transaction_ref_handle_for_object_id_avoiding(&mut objects, child, |_| false)
            .unwrap();
        let mut durable_refs = DurableReferenceRegistry::default();

        let abi = live_transaction_abi_from_object_value(
            &mut durable_refs,
            &mut state,
            &mut objects,
            &ObjectValue::Ref(Some(child)),
        )
        .unwrap();
        let (tag, low, high) = abi.as_parts();
        assert_eq!(tag, OBJECT_VALUE_ABI_TAG_REF);
        assert_eq!(low, u64::from(expected_handle));
        assert_eq!(high, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT);
        assert_selected_abi_object(&state, &objects, low, child);
        if SELECTED_IS_OFFSET {
            let error =
                object_value_from_transaction_abi(&mut durable_refs, None, &mut objects, abi)
                    .expect_err("physical refs require the admitting transaction runtime");
            assert!(
                error
                    .to_string()
                    .contains("direct persistent reference requires an attached transaction state")
            );
        }
        assert_eq!(
            object_value_from_transaction_abi(&mut durable_refs, Some(&state), &mut objects, abi)
                .unwrap(),
            ObjectValue::Ref(Some(child))
        );
    }

    #[test]
    fn transaction_table_range_bounds_use_staged_size_for_private_grow() {
        let engine = crate::Engine::default();
        let module = crate::Module::new(
            &engine,
            r#"
            (module
              (table $t 1 3 funcref))
            "#,
        )
        .unwrap();
        let mut store = crate::Store::new(&engine, ());
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
        let instance_id = instance.id();
        let context = store.as_context_mut();
        let vm_store = context.0;

        {
            let state = vm_store.store_opaque_mut().transaction_state_mut();
            state.begin().unwrap();
            state
                .stage_table_size_owned(Some(instance_id), 0, 2)
                .unwrap();
        }

        transaction_ttable_read_range_impl(vm_store, instance_id, 0, 1, 1).unwrap();
        transaction_ttable_write_range_impl(vm_store, instance_id, 0, 1, 1).unwrap();
        assert!(transaction_ttable_write_range_impl(vm_store, instance_id, 0, 2, 1).is_err());

        vm_store
            .store_opaque_mut()
            .transaction_state_mut()
            .complete_commit()
            .unwrap();
    }

    #[test]
    fn explicit_persistent_object_live_kind_rejects_i31_overlap_without_object() {
        let raw = ObjectTable::encode_raw_i31_ref(21);
        let abi = ObjectValueAbi::from_live_parts(
            OBJECT_VALUE_ABI_TAG_REF,
            raw,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
        )
        .unwrap();
        let mut durable_refs = DurableReferenceRegistry::default();
        let mut objects = ObjectTable::default();
        let state = TransactionState::default();
        let error =
            object_value_from_transaction_abi(&mut durable_refs, Some(&state), &mut objects, abi)
                .expect_err("explicit persistent object refs must not fall back to i31");
        if SELECTED_IS_OFFSET {
            assert!(
                error
                    .to_string()
                    .contains("transaction reference does not name an object")
            );
        } else {
            assert!(
                error
                    .to_string()
                    .contains("unknown transaction object ref handle")
            );
        }
    }

    #[test]
    fn explicit_persistent_object_live_kind_rejects_null_raw_ref() {
        let abi = ObjectValueAbi::from_live_parts(
            OBJECT_VALUE_ABI_TAG_REF,
            0,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
        )
        .unwrap();
        let mut durable_refs = DurableReferenceRegistry::default();
        let mut objects = ObjectTable::default();
        let state = TransactionState::default();
        let error =
            object_value_from_transaction_abi(&mut durable_refs, Some(&state), &mut objects, abi)
                .expect_err("explicit persistent object refs must not decode null raw refs");
        if SELECTED_IS_OFFSET {
            assert!(
                error
                    .to_string()
                    .contains("transaction reference does not name an object")
            );
        } else {
            assert!(
                error
                    .to_string()
                    .contains("transaction object ref handle cannot be zero")
            );
        }
    }

    #[test]
    fn live_ref_bridge_resolves_transaction_handle_before_i31_fallback() {
        let object = ObjectId { object_index: 2 };
        let mut objects = ObjectTable::default();
        let recovered_fixture_source =
            crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
        let recovered_source =
            crate::runtime::vm::block_region::synthetic_recovered_winner_source_for_test(
                &recovered_fixture_source,
            );
        objects
            .rebuild_reachable_from_recovery_with_source_for_test(
                &TypeLayoutRegistry::default(),
                &[recovered_struct_winner(
                    &recovered_fixture_source,
                    object,
                    1,
                    vec![ObjectValue::I32(7)],
                )],
                &[object.object_index],
                recovered_source.clone(),
            )
            .unwrap();
        let mut durable_refs = DurableReferenceRegistry::default();
        let handle = selected_volatile_handle(&mut objects, object);
        let raw = u64::from(handle);
        assert!(!ObjectTable::is_raw_i31_ref(raw));

        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED,
                raw,
            )
            .unwrap(),
            ObjectValue::Ref(Some(object))
        );
        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
                raw,
            )
            .unwrap(),
            ObjectValue::Ref(Some(object))
        );
        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
                raw,
            )
            .unwrap(),
            ObjectValue::Ref(Some(object))
        );
    }

    #[test]
    fn live_ref_bridge_distinguishes_gc_bridge_refs_from_transaction_handles() {
        let gc_raw = 0x8000_0000;
        let mut objects = ObjectTable::default();
        let gc_object = objects
            .allocate_persistent_struct_for_gc_ref(gc_raw, vec![ObjectValue::I32(1)])
            .unwrap();
        let handle_object = objects
            .allocate_persistent_struct_for_gc_ref(0x716, vec![ObjectValue::I32(2)])
            .unwrap();
        let handle = selected_volatile_handle(&mut objects, handle_object);
        let mut durable_refs = DurableReferenceRegistry::default();

        assert_ne!(u64::from(handle), u64::from(gc_raw));
        if SELECTED_IS_OFFSET {
            // A native GC bridge's old u32 raw is not a selected direct word,
            // even if its bridge entry and object are both still present.
            assert_eq!(
                objects.object_id_for_live_gc_ref_bridge(gc_raw).unwrap(),
                gc_object
            );
            let error = live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
                u64::from(gc_raw),
            )
            .unwrap_err();
            assert!(error.to_string().contains("invalid direct handle tag"));
        } else {
            assert_eq!(
                live_ref_value_from_raw(
                    &mut durable_refs,
                    None,
                    &mut objects,
                    OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
                    u64::from(gc_raw),
                )
                .unwrap(),
                ObjectValue::Ref(Some(gc_object))
            );
        }
        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
                u64::from(handle),
            )
            .unwrap(),
            ObjectValue::Ref(Some(handle_object))
        );
    }

    #[test]
    fn live_ref_bridge_avoids_registered_extern_refs_when_encoding_transaction_handles() {
        let reserved_raw = 0x8000_0000;
        let extern_identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 7,
            handle: 0x700,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let mut durable_refs = DurableReferenceRegistry::default();
        durable_refs
            .register_extern_ref(reserved_raw, extern_identity)
            .unwrap();
        let mut objects = ObjectTable::default();
        let object = objects
            .allocate_persistent_struct_for_gc_ref(0x718, vec![ObjectValue::I32(2)])
            .unwrap();
        let mut state = TransactionState::default();

        let abi = live_transaction_abi_from_object_value(
            &durable_refs,
            &mut state,
            &mut objects,
            &ObjectValue::Ref(Some(object)),
        )
        .unwrap();
        let (tag, low, high) = abi.as_parts();
        assert_eq!(tag, OBJECT_VALUE_ABI_TAG_REF);
        assert_ne!(low, u64::from(reserved_raw));
        assert_eq!(high, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT);
        assert_selected_abi_object(&state, &objects, low, object);
        if SELECTED_IS_OFFSET {
            let crate::runtime::transaction::direct_address::DirectRef::Volatile(handle) =
                crate::runtime::transaction::direct_address::DirectRef::decode(low).unwrap()
            else {
                panic!("owned fixture needs a volatile direct handle")
            };
            assert_ne!(handle, reserved_raw);
        }
    }

    #[test]
    fn transaction_constructor_handle_allocation_avoids_registered_live_ref_raws() {
        let reserved_extern_raw = 0x8000_0000;
        let reserved_func_raw = 0x8000_0002usize;
        let extern_identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 9,
            handle: 0x900,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let func_identity = crate::runtime::transaction::DurableFuncIdentity {
            module_fingerprint: 0x991,
            function_index: 1,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_FUNC,
        };
        let mut durable_refs = DurableReferenceRegistry::default();
        durable_refs
            .register_extern_ref(reserved_extern_raw, extern_identity)
            .unwrap();
        durable_refs
            .register_func_ref(reserved_func_raw, func_identity)
            .unwrap();
        let mut state = TransactionState::default();
        let mut objects = ObjectTable::default();

        state.begin().unwrap();

        let handle = allocate_transaction_array_record(
            &durable_refs,
            &mut state,
            &mut objects,
            vec![ObjectValue::I32(7)],
            None,
        )
        .unwrap()
        .get();
        assert_ne!(handle, TransactionRefBits::from(reserved_extern_raw));
        assert_ne!(usize::try_from(handle).unwrap(), reserved_func_raw);
        assert_eq!(
            state.known_object_id_for_transaction_ref_handle(&objects, handle),
            Some(ObjectId {
                object_index: 1u64 << 63
            })
        );
        assert_eq!(objects.live_count(), 0);
    }

    #[test]
    fn live_ref_bridge_rejects_registered_extern_ref_colliding_with_transaction_handle() {
        let extern_identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 8,
            handle: 0x800,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let mut durable_refs = DurableReferenceRegistry::default();
        let mut objects = ObjectTable::default();
        let object = objects
            .allocate_persistent_struct_for_gc_ref(0x719, vec![ObjectValue::I32(2)])
            .unwrap();
        let handle = objects
            .transaction_ref_handle_for_object_id(object)
            .unwrap();
        durable_refs
            .register_extern_ref(handle, extern_identity)
            .unwrap();

        let error = live_ref_value_from_raw(
            &mut durable_refs,
            None,
            &mut objects,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
            u64::from(handle),
        )
        .unwrap_err();
        if SELECTED_IS_OFFSET {
            assert!(error.to_string().contains("invalid direct handle tag"));
        } else {
            assert!(error.to_string().contains(
                "live reference raw collides with multiple transaction reference namespaces"
            ));
        }

        let error = live_ref_value_from_raw(
            &mut durable_refs,
            None,
            &mut objects,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
            u64::from(handle),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("live external reference raw collides with transaction object handle")
        );
        if SELECTED_IS_OFFSET {
            let selected = selected_volatile_handle(&mut objects, object);
            assert_eq!(
                live_ref_value_from_raw(
                    &mut durable_refs,
                    None,
                    &mut objects,
                    OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
                    u64::from(selected),
                )
                .unwrap(),
                ObjectValue::Ref(Some(object))
            );
        }
    }

    #[test]
    fn durable_func_extern_live_abi_requires_rebind_after_recovery() {
        let func_identity = crate::runtime::transaction::DurableFuncIdentity {
            module_fingerprint: 0x4558_5446_554e_4301,
            function_index: 2,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_FUNC,
        };
        let extern_identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 0x4558,
            handle: 0x4558_5445_5854_0001,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let mut writer_refs = DurableReferenceRegistry::default();
        writer_refs
            .register_func_ref(0x5100, func_identity)
            .unwrap();
        writer_refs
            .register_extern_ref(0x5200, extern_identity)
            .unwrap();
        let mut objects = ObjectTable::default();

        let func_value = object_value_from_transaction_abi(
            &mut writer_refs,
            None,
            &mut objects,
            ObjectValueAbi::from_live_parts(
                OBJECT_VALUE_ABI_TAG_REF,
                0x5100,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC,
            )
            .unwrap(),
        )
        .unwrap();
        let extern_value = object_value_from_transaction_abi(
            &mut writer_refs,
            None,
            &mut objects,
            ObjectValueAbi::from_live_parts(
                OBJECT_VALUE_ABI_TAG_REF,
                0x5200,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(func_value, ObjectValue::FuncRef(func_identity));
        assert_eq!(extern_value, ObjectValue::ExternRef(extern_identity));

        let recovered_func = ObjectValueAbi::from_object_value(&func_value)
            .unwrap()
            .to_object_value()
            .unwrap();
        let recovered_extern = ObjectValueAbi::from_object_value(&extern_value)
            .unwrap()
            .to_object_value()
            .unwrap();
        let mut recovered_objects = ObjectTable::default();
        let empty_refs = DurableReferenceRegistry::default();
        let mut state = TransactionState::default();
        let error = live_transaction_abi_from_object_value(
            &empty_refs,
            &mut state,
            &mut recovered_objects,
            &recovered_func,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("durable function identity is not registered"),
            "{error:?}"
        );
        let error = live_transaction_abi_from_object_value(
            &empty_refs,
            &mut state,
            &mut recovered_objects,
            &recovered_extern,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("durable external identity is not registered"),
            "{error:?}"
        );

        let mut rebound_refs = DurableReferenceRegistry::default();
        rebound_refs
            .register_func_ref(0x6100, func_identity)
            .unwrap();
        rebound_refs
            .register_extern_ref(0x6200, extern_identity)
            .unwrap();
        assert_eq!(
            live_transaction_abi_from_object_value(
                &rebound_refs,
                &mut state,
                &mut recovered_objects,
                &recovered_func,
            )
            .unwrap()
            .as_parts(),
            (
                OBJECT_VALUE_ABI_TAG_REF,
                0x6100,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC
            )
        );
        assert_eq!(
            live_transaction_abi_from_object_value(
                &rebound_refs,
                &mut state,
                &mut recovered_objects,
                &recovered_extern,
            )
            .unwrap()
            .as_parts(),
            (
                OBJECT_VALUE_ABI_TAG_REF,
                0x6200,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN,
            )
        );
    }

    #[cfg(all(feature = "gc", feature = "transaction"))]
    #[test]
    fn persistent_slot_gc_snapshot_preserves_registered_extern_ref() -> Result<()> {
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        let reference = crate::ExternRef::new(&mut store, 93u32)?;
        let identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 0x4558,
            handle: 0x4558_5445_5854_0002,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let _durable = crate::TransactionExternRef::new_durable(
            &mut store,
            reference,
            identity.namespace,
            identity.handle,
        )?;
        let native = reference.to_raw(&mut store)?;
        let raw = transaction_snapshot_raw_from_object_value(
            store.as_context_mut().0,
            ObjectValue::ExternRef(identity),
            "test extern reference",
        )?;
        let word = SelectedRef::from_bits(raw);
        if <SelectedRef as RefWord>::TAGS_EXTERN_BRIDGE {
            // The word tags the bridge, which names the native extern slot.
            assert!(matches!(
                SelectedAddressing::classify_ref(word)?,
                RefClass::Extern(_)
            ));
            assert_eq!(
                SelectedAddressing::extern_native_raw(store.as_context_mut().0, word)?,
                native
            );
        } else {
            // An untagged bridge word is the native extern slot itself.
            assert_eq!(u64::from(raw), u64::from(native));
        }
        Ok(())
    }

    #[test]
    fn persistent_slot_gc_snapshot_rejects_unregistered_extern_ref() {
        let extern_identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 0x4558,
            handle: 0x4558_5445_5854_0003,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());

        let error = transaction_snapshot_raw_from_object_value(
            store.as_context_mut().0,
            ObjectValue::ExternRef(extern_identity),
            "test GC reference",
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("durable external identity is not registered"),
            "{error:?}"
        );
    }

    #[test]
    fn live_ref_bridge_rejects_untyped_gc_raw_that_only_matches_persistent_object_id() {
        let object = ObjectId { object_index: 41 };
        let gc_raw = object.object_index + 1;
        assert!(!ObjectTable::is_raw_i31_ref(gc_raw));

        let mut objects = ObjectTable::default();
        let recovered_fixture_source =
            crate::runtime::vm::block_region::new_synthetic_recovered_winner_source_for_test();
        let recovered_source =
            crate::runtime::vm::block_region::synthetic_recovered_winner_source_for_test(
                &recovered_fixture_source,
            );
        objects
            .rebuild_reachable_from_recovery_with_source_for_test(
                &TypeLayoutRegistry::default(),
                &[recovered_struct_winner(
                    &recovered_fixture_source,
                    object,
                    1,
                    vec![ObjectValue::I32(7)],
                )],
                &[object.object_index],
                recovered_source.clone(),
            )
            .unwrap();
        let mut durable_refs = DurableReferenceRegistry::default();
        let handle = selected_volatile_handle(&mut objects, object);

        let err = live_ref_value_from_raw(
            &mut durable_refs,
            None,
            &mut objects,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
            gc_raw,
        )
        .unwrap_err();
        if SELECTED_IS_OFFSET {
            assert!(
                err.to_string()
                    .contains("direct persistent reference requires attached transaction state"),
                "{err:?}"
            );
        } else {
            assert!(
                err.to_string()
                    .contains("unknown transactional object GC ref"),
                "{err:?}"
            );
        }

        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
                u64::from(handle),
            )
            .unwrap(),
            ObjectValue::Ref(Some(object))
        );
    }

    #[test]
    fn live_ref_bridge_keeps_i31_when_overlap_is_not_live_persistent_object() {
        let i31 = 21;
        let raw = ObjectTable::encode_raw_i31_ref(i31);
        assert_eq!(raw, 43);

        let mut objects = ObjectTable::default();
        let mut durable_refs = DurableReferenceRegistry::default();

        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED,
                raw,
            )
            .unwrap(),
            ObjectValue::I31(i31)
        );
        assert_eq!(
            live_ref_value_from_raw(
                &mut durable_refs,
                None,
                &mut objects,
                OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
                raw,
            )
            .unwrap(),
            ObjectValue::I31(i31)
        );
    }

    #[test]
    fn collect_tmemory_participants_groups_granules_by_memory() {
        let owner = InstanceId::from_u32(3);
        let records = vec![
            StagedRecord::MemoryGranule {
                owner_instance: Some(owner),
                memory_index: 7,
                granule_index: 0,
                bytes: vec![1, 2],
            },
            StagedRecord::MemoryGranule {
                owner_instance: Some(owner),
                memory_index: 7,
                granule_index: 1,
                bytes: vec![3, 4],
            },
        ];

        let participants = collect_tmemory_participants(InstanceId::from_u32(0), &records);

        let participant = TMemoryParticipant {
            owner,
            owner_instance_key: Some(owner),
            memory_index: 7,
        };
        assert_eq!(participants.len(), 1);
        assert_eq!(
            participants.get(&participant).unwrap(),
            &vec![(0, vec![1, 2]), (1, vec![3, 4])]
        );
    }

    #[test]
    fn collect_tmemory_participants_allows_distinct_persistent_memories() {
        let owner = InstanceId::from_u32(3);
        let records = vec![
            StagedRecord::MemoryGranule {
                owner_instance: Some(owner),
                memory_index: 7,
                granule_index: 0,
                bytes: vec![1],
            },
            StagedRecord::MemoryGranule {
                owner_instance: Some(owner),
                memory_index: 8,
                granule_index: 0,
                bytes: vec![2],
            },
        ];

        let participants = collect_tmemory_participants(InstanceId::from_u32(0), &records);

        assert_eq!(participants.len(), 2);
        assert!(participants.contains_key(&TMemoryParticipant {
            owner,
            owner_instance_key: Some(owner),
            memory_index: 7,
        }));
        assert!(participants.contains_key(&TMemoryParticipant {
            owner,
            owner_instance_key: Some(owner),
            memory_index: 8,
        }));
    }

    #[test]
    fn collect_tmemory_participants_preserves_implicit_owner_key() {
        let default_owner = InstanceId::from_u32(9);
        let records = vec![StagedRecord::MemoryGranule {
            owner_instance: None,
            memory_index: 2,
            granule_index: 4,
            bytes: vec![5],
        }];

        let participants = collect_tmemory_participants(default_owner, &records);

        let participant = TMemoryParticipant {
            owner: default_owner,
            owner_instance_key: None,
            memory_index: 2,
        };
        assert_eq!(participants.get(&participant).unwrap(), &vec![(4, vec![5])]);
    }
}
