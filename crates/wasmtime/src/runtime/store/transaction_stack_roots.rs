//! Mutable transaction roots in compiled Wasm frames.
//!
//! This adapter is only for the direct-offset ABI. The object-table collector
//! and native WasmGC tracer do not use it. Stack maps describe the spills of
//! explicitly marked values, including locals and operands otherwise held in
//! registers. Slots, rather than copies of their values, remain owned by an
//! exclusive, thread-bound safepoint until publication and fixup finish.

use super::transaction_host_roots::PreparedTransactionHostRootFixups;
use super::{Executor, ObjectTable, StoreOpaque, TransactionState};
use crate::error::{Context, ensure};
use crate::module::ModuleRegistry;
use crate::prelude::*;
use crate::runtime::transaction::ObjectId;
use crate::vm::{Backtrace, Frame};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use core::marker::PhantomData;
use core::ops::ControlFlow;
use core::ptr::NonNull;
use wasmtime_environ::TransactionStackMap;

/// Successful inventory of the frame stacks covered by this safepoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TransactionStackInventory {
    pub(crate) active_frames: usize,
    pub(crate) suspended_frames: usize,
    pub(crate) suspended_continuations: usize,
    pub(crate) running_continuations: usize,
    pub(crate) parent_continuations: usize,
    pub(crate) slots: usize,
}

/// Keeps the Store exclusively borrowed without exposing any operation that
/// could resume Wasm, yield, invalidate stacks, or transfer them to a thread.
struct Safepoint<'a> {
    store: &'a mut StoreOpaque,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Actual stack-slot addresses, valid only while this safepoint is held.
///
/// No raw addresses or mutable references escape this adapter. Visitors read
/// the live slots, and mutation requires preparing and publishing a fixup plan.
#[must_use]
pub(crate) struct TransactionStackRoots<'a> {
    safepoint: Safepoint<'a>,
    slots: Vec<NonNull<u64>>,
    #[cfg(test)]
    inventory: TransactionStackInventory,
}

struct Fixup {
    slot: NonNull<u64>,
    expected: u64,
    replacement: u64,
}

/// A complete, validated fixup plan which still owns the stopped mutator.
/// Dropping it before publication leaves all stack slots untouched.
#[must_use]
pub(crate) struct PreparedTransactionStackFixups<'a> {
    roots: TransactionStackRoots<'a>,
    fixups: Vec<Fixup>,
    host_fixups: PreparedTransactionHostRootFixups,
}

impl StoreOpaque {
    /// Publishes a direct-reference relocation and then fixes every Store root
    /// while the mutator remains stopped. `targets` must come from this
    /// publication's validated append receipts, before installing its new
    /// mappings; old references must still resolve during preparation.
    ///
    /// All stack, host/instance, and active/suspended workspace replacements
    /// are prepared and checked before `publish` can reach its durable point.
    /// The publisher may update durable state and object mappings but must not
    /// complete/abort transactions, remove workspaces, or change root storage.
    /// Terminal cleanup follows this method, after all root writes finish.
    #[cfg(test)]
    pub(crate) fn publish_direct_reference_relocation<R>(
        &mut self,
        targets: &BTreeMap<ObjectId, u64>,
        publish: impl FnOnce(&mut TransactionState, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        // The permit excludes another attached Store, including attachments
        // racing this publication, without holding locks needed by the LP.
        let _admission = self
            .transaction_region_runtime()
            .begin_direct_reference_relocation()?;
        self.publish_direct_reference_relocation_admitted(targets, publish)
    }

    /// Publishes within the caller's already-held relocation admission.
    ///
    /// Commit entry acquires the owned permit before graph preparation or RAM
    /// installation and retains it through this method's final root write.
    /// Rechecking the flag and sole Store here does not reacquire the permit.
    pub(crate) fn publish_direct_reference_relocation_admitted<R>(
        &mut self,
        targets: &BTreeMap<ObjectId, u64>,
        publish: impl FnOnce(&mut TransactionState, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        self.transaction_region_runtime()
            .ensure_direct_reference_relocation_admitted()?;
        let owner = self.id();
        let mut roots = self.transaction_stack_roots()?;
        let workspaces = roots.with_gc_state(|state, objects| {
            state.prepare_direct_workspace_roots(owner, |raw| {
                state.relocate_direct_reference(objects, raw, targets)
            })
        })?;
        let plan = roots.prepare_fixups(|state, objects, raw| {
            state.relocate_direct_reference(objects, raw, targets)
        })?;
        // `plan` retains the exclusive safepoint for this owned workspace plan
        // too. Workspace validation is the last step before the actual LP;
        // only infallible owned-plan application follows a successful LP.
        plan.publish_and_apply(move |state, objects| {
            workspaces.validate(state)?;
            let result = publish(state, objects)?;
            workspaces.apply(state);
            Ok(result)
        })
    }

    /// Publishes a physical-word transformation under caller-owned sole-Store
    /// admission, retaining the stopped mutator through every root write.
    ///
    /// Unlike the identity-based commit helper, this passes full raw words to
    /// one resolver for all workspace, host/instance, and stack roots. Distinct
    /// physical versions of the same ObjectId are never merged by this adapter.
    /// The caller's graph proof must bind its temporary mapping to the source
    /// generations and storage incarnation, reject unrecognized persistent
    /// words, and leave null, i31, volatile, and extern-bridge words unchanged.
    /// This adapter does not resolve payloads or infer that graph authority.
    ///
    /// All resolution and validation precede `publish`. On success, only
    /// infallible owned-plan application follows it. The publisher may install
    /// its separately prepared ObjectTable mapping plan, but must not change
    /// root storage or remove/complete workspaces. Cleanup and resumption follow
    /// this method; the caller retains its admission permit throughout.
    ///
    /// Only the offset moving epoch (`store/transaction_direct_gc.rs`) and
    /// tests call it, so an offset build without it compiles it unused; the
    /// allow avoids a new feature gate.
    #[allow(dead_code)]
    pub(crate) fn publish_direct_reference_transform_admitted<R>(
        &mut self,
        mut relocate: impl FnMut(u64) -> Result<u64>,
        publish: impl FnOnce(&mut TransactionState, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        self.transaction_region_runtime()
            .ensure_direct_reference_relocation_admitted()?;
        let owner = self.id();
        let mut roots = self.transaction_stack_roots()?;
        let workspaces = roots.with_gc_state(|state, _objects| {
            state.prepare_direct_workspace_roots(owner, &mut relocate)
        })?;
        let plan = roots.prepare_fixups(|_state, _objects, raw| relocate(raw))?;
        plan.publish_and_apply(move |state, objects| {
            workspaces.validate(state)?;
            let result = publish(state, objects)?;
            workspaces.apply(state);
            Ok(result)
        })
    }

    /// Discovers the actual 64-bit spill slots in this Store's live Wasm frames.
    ///
    /// Call at a synchronous Wasm-to-host safepoint, or at a quiescent host
    /// boundary. The exclusive borrow keeps these activations stopped until
    /// the returned guard (or its prepared plan) is dropped. A pending ordinary
    /// async call already holds the exclusive Store borrow; it cannot coexist
    /// with this guard. Active async calls are walked via their current TLS.
    ///
    /// Returns an error, without visiting or writing any root, if execution or
    /// a stack inventory cannot be handled completely. Component async fibers
    /// currently have only a private native-GC visitor, so stores that may own
    /// actual fibers or pending component execution are conservatively deferred.
    /// An empty scheduler does not prevent tracing core Wasm. Untyped
    /// continuation payload buffers are likewise deferred rather than assumed
    /// root-free.
    pub(crate) fn transaction_stack_roots(&mut self) -> Result<TransactionStackRoots<'_>> {
        self.ensure_transaction_stack_root_capability()?;
        self.collect_transaction_stack_roots()
    }

    /// The configuration preconditions of `transaction_stack_roots`, without
    /// walking frames. A caller that proves it would visit no slot to any
    /// effect still runs these, so an unsupported Store fails identically.
    pub(crate) fn ensure_transaction_stack_root_capability(&mut self) -> Result<()> {
        ensure!(
            !matches!(self.executor, Executor::Interpreter(_)),
            "transaction stack roots require compiled native Wasm frames"
        );
        ensure!(
            !self.engine().tunables().debug_guest,
            "transaction stack roots cannot inventory guest-debug frame slots"
        );
        #[cfg(feature = "component-model-async")]
        if self.concurrency_support() {
            ensure!(
                !self
                    .concurrent_state_mut_without_forcing_current_thread()
                    .has_transaction_untraceable_fibers(),
                "transaction stack roots deferred: component async fibers cannot be inventoried"
            );
        }
        #[cfg(feature = "stack-switching")]
        for continuation in &self.continuations {
            use crate::vm::VMStackState;
            if matches!(
                continuation.common_stack_information.state,
                VMStackState::Fresh
                    | VMStackState::Running
                    | VMStackState::Parent
                    | VMStackState::Suspended
            ) {
                ensure!(
                    continuation.args.length == 0 && continuation.values.length == 0,
                    "transaction stack roots deferred: untyped continuation arguments or payloads"
                );
            }
        }
        Ok(())
    }

    fn collect_transaction_stack_roots(&mut self) -> Result<TransactionStackRoots<'_>> {
        let mut inventory = TransactionStackInventory::default();
        #[cfg(feature = "stack-switching")]
        for continuation in &self.continuations {
            use crate::vm::VMStackState;
            match continuation.common_stack_information.state {
                VMStackState::Fresh
                | VMStackState::Running
                | VMStackState::Parent
                | VMStackState::Suspended => {
                    ensure!(
                        continuation.args.length == 0 && continuation.values.length == 0,
                        "transaction stack roots deferred: untyped continuation arguments or payloads"
                    );
                    if continuation.common_stack_information.state == VMStackState::Running {
                        inventory.running_continuations += 1;
                    } else if continuation.common_stack_information.state == VMStackState::Parent {
                        inventory.parent_continuations += 1;
                    }
                }
                VMStackState::Returned | VMStackState::Trapped => {}
            }
        }

        let mut slots = Vec::new();
        let mut result = Ok(());
        Backtrace::trace(self, |frame| {
            inventory.active_frames += 1;
            result = collect_frame(self.modules(), frame, &mut slots);
            if result.is_err() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        result?;

        #[cfg(feature = "stack-switching")]
        for continuation in &self.continuations {
            use crate::vm::VMStackState;
            match continuation.common_stack_information.state {
                VMStackState::Suspended => {
                    inventory.suspended_continuations += 1;
                    let previous_frames = inventory.suspended_frames;
                    let mut result = Ok(());
                    Backtrace::trace_suspended_continuation(self, continuation, |frame| {
                        inventory.suspended_frames += 1;
                        result = collect_frame(self.modules(), frame, &mut slots);
                        if result.is_err() {
                            ControlFlow::Break(())
                        } else {
                            ControlFlow::Continue(())
                        }
                    });
                    result?;
                    ensure!(
                        inventory.suspended_frames > previous_frames,
                        "transaction stack roots deferred: suspended continuation has no traceable frames"
                    );
                }
                // Running chains are traced from TLS. Parents are reached via
                // their running or suspended children, as in the native walker.
                VMStackState::Running | VMStackState::Parent => {}
                VMStackState::Fresh | VMStackState::Returned | VMStackState::Trapped => {}
            }
        }

        ensure!(
            inventory.running_continuations == 0 || inventory.active_frames != 0,
            "transaction stack roots deferred: running continuation has no active frame trace"
        );
        ensure!(
            inventory.parent_continuations == 0
                || inventory.active_frames + inventory.suspended_frames != 0,
            "transaction stack roots deferred: continuation parents have no traceable child"
        );

        // Continuation parent chains may overlap. Each physical slot must be
        // visited and rewritten once, even if several traversals reached it.
        slots.sort_unstable_by_key(|slot| slot.as_ptr().addr());
        slots.dedup_by_key(|slot| slot.as_ptr().addr());
        #[cfg(test)]
        {
            inventory.slots = slots.len();
        }
        Ok(TransactionStackRoots {
            safepoint: Safepoint {
                store: self,
                _thread_bound: PhantomData,
            },
            slots,
            #[cfg(test)]
            inventory,
        })
    }
}

fn collect_frame(
    modules: &ModuleRegistry,
    frame: Frame,
    slots: &mut Vec<NonNull<u64>>,
) -> Result<()> {
    let (code, offset) = modules
        .store_code_by_pc(frame.pc())
        .context("transaction stack frame has no registered StoreCode")?;
    let offset = u32::try_from(offset).context("transaction stack PC exceeds metadata range")?;
    let section = code.code_memory().transaction_stack_map_data();
    if section.is_empty() {
        return Ok(());
    }
    // lookup(None) can mean either no roots at this PC or malformed data.
    // Validate first so malformed metadata never masquerades as an empty map;
    // the whole-section check is computed once per immutable code image.
    code.code_memory()
        .check_transaction_stack_maps()
        .map_err(|message| crate::format_err!("{message}"))?;
    if let Some(map) = TransactionStackMap::lookup(offset, section) {
        // SAFETY: Backtrace supplied a live frame in this exclusively borrowed
        // Store. The guard prevents resuming or deallocating it after tracing.
        unsafe {
            collect_slots(&map, frame.fp(), slots)?;
        }
    }
    Ok(())
}

/// The frame described by `map` and `fp` must be live and exclusively stopped
/// until the collected pointers are discarded or finished being used.
unsafe fn collect_slots(
    map: &TransactionStackMap<'_>,
    fp: usize,
    slots: &mut Vec<NonNull<u64>>,
) -> Result<()> {
    let frame_size = usize::try_from(map.frame_size())?;
    let sp = fp
        .checked_sub(frame_size)
        .context("transaction frame pointer underflow")?;
    ensure!(
        sp != 0 && sp % 8 == 0,
        "unaligned transaction frame stack pointer"
    );
    for offset in map.offsets() {
        ensure!(offset % 8 == 0, "unaligned transaction stack root");
        let end = usize::try_from(offset)?
            .checked_add(8)
            .context("transaction stack root overflow")?;
        ensure!(end <= frame_size, "transaction stack root outside frame");
    }
    // SAFETY: the caller supplies a live frame, and the arithmetic and complete
    // eight-byte slot bounds were checked above and by the metadata decoder.
    let sp = unsafe { map.sp(fp as *mut usize) };
    for slot in unsafe { map.live_transaction_refs(sp) } {
        slots.push(NonNull::new(slot).context("null transaction stack root")?);
    }
    Ok(())
}

impl<'a> TransactionStackRoots<'a> {
    #[cfg(test)]
    pub(crate) fn inventory(&self) -> TransactionStackInventory {
        self.inventory
    }

    /// Visits the actual stopped slots. References cannot outlive a visit;
    /// addresses are retained privately for the later writable fixup plan.
    #[cfg(test)]
    pub(crate) fn visit(&self, mut visit: impl FnMut(&u64) -> Result<()>) -> Result<()> {
        for slot in &self.slots {
            // SAFETY: the private safepoint owns all these live, aligned slots.
            visit(unsafe { slot.as_ref() })?;
        }
        Ok(())
    }

    /// Visits live slots with the collector's state, without first copying
    /// their values into a separate root inventory.
    #[cfg(test)]
    pub(crate) fn visit_with_gc_state(
        &mut self,
        mut visit: impl FnMut(&mut TransactionState, &mut ObjectTable, &u64) -> Result<()>,
    ) -> Result<()> {
        let (state, objects) = self
            .safepoint
            .store
            .transaction_state_and_object_table_mut();
        for slot in &self.slots {
            // SAFETY: the Store remains exclusively borrowed and the slots
            // cannot be resumed or exposed by either GC state reference.
            visit(state, objects, unsafe { slot.as_ref() })?;
        }
        Ok(())
    }

    /// Allows graph preparation without giving the caller a way to resume the
    /// Store or invalidate frames. Neither this callback nor a visitor may
    /// reenter guest execution through a raw Store pointer.
    pub(crate) fn with_gc_state<R>(
        &mut self,
        f: impl FnOnce(&mut TransactionState, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        let (state, objects) = self
            .safepoint
            .store
            .transaction_state_and_object_table_mut();
        f(state, objects)
    }

    /// Resolves and validates every replacement before changing any root.
    /// The resolver must validate the target's offset/identity using the staged
    /// collector graph; root bits (including null and i31) are opaque here.
    pub(crate) fn prepare_fixups(
        self,
        mut relocate: impl FnMut(&mut TransactionState, &mut ObjectTable, u64) -> Result<u64>,
    ) -> Result<PreparedTransactionStackFixups<'a>> {
        // SAFETY: the private safepoint holds the Store exclusively, and only
        // State/ObjectTable reach the resolver. No stack/buffer/table/segment
        // can be resumed, removed, or grown until this guard is released.
        let host_fixups = unsafe {
            self.safepoint
                .store
                .prepare_transaction_host_root_fixups(&mut relocate)?
        };
        let mut fixups = Vec::with_capacity(self.slots.len());
        let (state, objects) = self
            .safepoint
            .store
            .transaction_state_and_object_table_mut();
        for slot in &self.slots {
            // SAFETY: this guard still exclusively owns each stopped slot.
            let expected = unsafe { *slot.as_ptr() };
            fixups.push(Fixup {
                slot: *slot,
                expected,
                replacement: relocate(state, objects, expected)?,
            });
        }
        Ok(PreparedTransactionStackFixups {
            roots: self,
            fixups,
            host_fixups,
        })
    }
}

impl PreparedTransactionStackFixups<'_> {
    /// Checks all source slots, invokes durable publication, then applies the
    /// prepared writes while the same exclusive safepoint is still held.
    ///
    /// `publish` must return `Ok` only after the replacement objects and their
    /// relocation authority are durably published. It receives only GC state,
    /// never the Store or the stack addresses. On error no stack root changes.
    /// No allocation, validation, callbacks, or fallible operations occur after
    /// successful publication and before the last root write. The owned host
    /// plan also applies registry/raw-buffer, global, table, and passive roots.
    /// The collector must prepare State workspace fixups before calling this
    /// method, validate them before the publication point in `publish`, and
    /// apply that infallible State plan after publication before returning.
    pub(crate) fn publish_and_apply<R>(
        mut self,
        publish: impl FnOnce(&mut TransactionState, &mut ObjectTable) -> Result<R>,
    ) -> Result<R> {
        self.host_fixups.validate(self.roots.safepoint.store)?;
        for fixup in &self.fixups {
            // SAFETY: the safepoint still owns the same live frame slots.
            ensure!(
                unsafe { *fixup.slot.as_ptr() } == fixup.expected,
                "transaction stack root changed during safepoint"
            );
        }
        let result = self.roots.with_gc_state(publish)?;
        // SAFETY: host roots were prepared and validated before publication;
        // the publisher could access only State/ObjectTable, so the guarded
        // root storage and registry have not changed. Apply cannot fail or
        // allocate, and the same exclusive safepoint remains held throughout.
        unsafe {
            self.host_fixups.apply(self.roots.safepoint.store);
        }
        for fixup in &self.fixups {
            // SAFETY: all validation finished before publication, the guard
            // still prevents execution, and addresses remain private and live.
            unsafe {
                fixup.slot.as_ptr().write(fixup.replacement);
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::AsStoreOpaque;
    use crate::{Engine, Store, bail};
    use core::cell::Cell;

    // These are synthetic spill frames with production metadata decoding, not
    // evidence that transactional Wasm lowering has been wired end to end.
    fn metadata(frame_size: u32, bits: u32) -> Vec<u8> {
        [1u32, 16, 0, frame_size, 1, bits]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()
    }

    fn synthetic_roots<'a>(
        store: &'a mut StoreOpaque,
        frame: &'a mut [u64; 4],
    ) -> TransactionStackRoots<'a> {
        let section = metadata(32, 0b1101);
        let map = TransactionStackMap::lookup(16, &section).unwrap();
        let fp = frame.as_mut_ptr().wrapping_add(frame.len()).addr();
        let mut slots = Vec::new();
        // SAFETY: the synthetic frame is live, aligned and borrowed for the
        // returned guard's lifetime, just like the exclusively borrowed Store.
        unsafe {
            collect_slots(&map, fp, &mut slots).unwrap();
        }
        TransactionStackRoots {
            safepoint: Safepoint {
                store,
                _thread_bound: PhantomData,
            },
            inventory: TransactionStackInventory {
                active_frames: 1,
                slots: slots.len(),
                ..Default::default()
            },
            slots,
        }
    }

    #[test]
    fn synthetic_u64_slots_publish_then_fix_up() -> Result<()> {
        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let mut frame = [0x1234_5678_9abc_def0, 0x5555, 0, 0xfedc_ba98_7654_3210];
        let original = frame;
        let mut roots = synthetic_roots(store.as_store_opaque(), &mut frame);
        assert_eq!(roots.inventory().slots, 3);
        let mut visited = Vec::new();
        roots.visit(|slot| {
            visited.push(*slot);
            Ok(())
        })?;
        assert_eq!(visited, [original[0], original[2], original[3]]);
        let mut visited_with_state = Vec::new();
        roots.visit_with_gc_state(|_, _, slot| {
            visited_with_state.push(*slot);
            Ok(())
        })?;
        assert_eq!(visited, visited_with_state);
        let prepared = roots.prepare_fixups(|_, _, old| Ok(old ^ (1u64 << 40)))?;
        let published = Cell::new(false);
        let result = prepared.publish_and_apply(|_, _| {
            published.set(true);
            Ok(42)
        })?;
        assert!(published.get());
        assert_eq!(result, 42);
        assert_eq!(
            frame,
            [
                original[0] ^ (1 << 40),
                original[1],
                original[2] ^ (1 << 40),
                original[3] ^ (1 << 40)
            ]
        );
        Ok(())
    }

    #[test]
    fn synthetic_preparation_failure_does_not_write() {
        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let mut frame = [1u64 << 48, 7, 2u64 << 48, 3u64 << 48];
        let original = frame;
        let mut calls = 0;
        let result =
            synthetic_roots(store.as_store_opaque(), &mut frame).prepare_fixups(|_, _, old| {
                calls += 1;
                if calls == 3 {
                    bail!("invalid relocation target");
                }
                Ok(old + 8)
            });
        assert!(result.is_err());
        drop(result);
        assert_eq!(calls, 3);
        assert_eq!(frame, original);
    }

    #[test]
    fn synthetic_publication_failure_does_not_write() -> Result<()> {
        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let mut frame = [1u64 << 48, 7, 2u64 << 48, 3u64 << 48];
        let original = frame;
        let prepared = synthetic_roots(store.as_store_opaque(), &mut frame)
            .prepare_fixups(|_, _, old| Ok(old + 8))?;
        let result: Result<()> = prepared.publish_and_apply(|_, _| bail!("publication failed"));
        assert!(result.is_err());
        assert_eq!(frame, original);
        Ok(())
    }

    #[test]
    fn synthetic_discarded_plan_does_not_write() -> Result<()> {
        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let mut frame = [1u64 << 48, 7, 2u64 << 48, 3u64 << 48];
        let original = frame;
        let prepared = synthetic_roots(store.as_store_opaque(), &mut frame)
            .prepare_fixups(|_, _, old| Ok(old + 8))?;
        drop(prepared);
        assert_eq!(frame, original);
        Ok(())
    }

    #[test]
    fn synthetic_source_validation_precedes_publication_and_all_writes() -> Result<()> {
        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let mut frame = [1u64 << 48, 7, 2u64 << 48, 3u64 << 48];
        let original = frame;
        let mut prepared = synthetic_roots(store.as_store_opaque(), &mut frame)
            .prepare_fixups(|_, _, old| Ok(old + 8))?;
        // Fail the last validation to ensure no earlier slot was changed.
        prepared.fixups.last_mut().unwrap().expected ^= 1;
        let published = Cell::new(false);
        assert!(
            prepared
                .publish_and_apply(|_, _| {
                    published.set(true);
                    Ok(())
                })
                .is_err()
        );
        assert!(!published.get());
        assert_eq!(frame, original);
        Ok(())
    }

    #[test]
    fn synthetic_alignment_and_frame_bounds() {
        let section = metadata(32, 1);
        let map = TransactionStackMap::lookup(16, &section).unwrap();
        let mut frame = [0u64; 4];
        let fp = frame.as_mut_ptr().wrapping_add(frame.len()).addr();
        let mut slots = Vec::new();
        // SAFETY: invalid arithmetic is rejected before touching a pointer.
        assert!(unsafe { collect_slots(&map, fp + 1, &mut slots) }.is_err());
        assert!(unsafe { collect_slots(&map, 8, &mut slots) }.is_err());
        assert!(slots.is_empty());
        // The complete eight-byte root at offset 8 cannot fit in 12 bytes.
        assert!(TransactionStackMap::lookup(16, &metadata(12, 2)).is_none());
    }

    fn inventory_test_engine() -> Engine {
        Engine::default()
    }

    #[test]
    fn quiescent_store_inventory() -> Result<()> {
        let engine = inventory_test_engine();
        let mut store = Store::new(&engine, ());
        let roots = store.as_store_opaque().transaction_stack_roots()?;
        assert_eq!(roots.inventory(), TransactionStackInventory::default());
        roots.visit(|_| bail!("quiescent store unexpectedly has a frame root"))?;
        roots
            .prepare_fixups(|_, _, _| bail!("unexpected root"))?
            .publish_and_apply(|_, _| Ok(()))
    }

    #[cfg(feature = "component-model-async")]
    #[test]
    fn component_async_empty_inventory_allows_core_store() -> Result<()> {
        let mut config = crate::Config::new();
        config.concurrency_support(true);
        let engine = Engine::new(&config).unwrap();
        let mut store = Store::new(&engine, ());
        let roots = store.as_store_opaque().transaction_stack_roots()?;
        assert_eq!(roots.inventory(), TransactionStackInventory::default());
        Ok(())
    }

    #[test]
    fn admitted_publication_reuses_outer_permit_and_wrapper_releases_its_own() -> Result<()> {
        use crate::runtime::transaction::{TransactionConfig, TransactionRegionRuntime};

        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let runtime = TransactionRegionRuntime::default();
        let opaque = store.as_store_opaque();
        opaque.transaction_attach_region_runtime_for_test(
            runtime.clone(),
            TransactionConfig::default(),
        )?;
        let targets = BTreeMap::new();
        let entered = Cell::new(false);
        assert!(
            opaque
                .publish_direct_reference_relocation_admitted(&targets, |_, _| {
                    entered.set(true);
                    Ok(())
                })
                .is_err()
        );
        assert!(!entered.get());
        let admission = runtime.begin_direct_reference_relocation()?;
        opaque.publish_direct_reference_relocation_admitted(&targets, |_, _| {
            runtime.ensure_direct_reference_relocation_admitted()?;
            entered.set(true);
            Ok(())
        })?;
        assert!(entered.get());
        runtime.ensure_direct_reference_relocation_admitted()?;
        drop(admission);
        assert!(
            runtime
                .ensure_direct_reference_relocation_admitted()
                .is_err()
        );
        opaque.publish_direct_reference_relocation(&targets, |_, _| {
            runtime.ensure_direct_reference_relocation_admitted()
        })?;
        assert!(
            runtime
                .ensure_direct_reference_relocation_admitted()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn third_thread_attachment_stays_blocked_from_planning_through_root_apply() -> Result<()> {
        use crate::runtime::transaction::{TransactionConfig, TransactionRegionRuntime};
        use std::sync::{Arc, Barrier, mpsc};
        use std::time::Duration;

        let engine = Engine::default();
        let mut store = Store::new(&engine, ());
        let runtime = TransactionRegionRuntime::default();
        let opaque = store.as_store_opaque();
        opaque.transaction_attach_region_runtime_for_test(
            runtime.clone(),
            TransactionConfig::default(),
        )?;
        let old = 0x8000_0002_0000_0400;
        let new = 0x8000_0003_0000_0400;
        let (cell, _alive) = opaque.gc_roots_mut().push_owned_transaction_root(old);
        // As in commit entry, acquire before graph/root planning begins.
        let admission = runtime.begin_direct_reference_relocation()?;
        let ready = Arc::new(Barrier::new(2));
        let start = ready.clone();
        let other_runtime = runtime.clone();
        let (attached, observed) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            start.wait();
            attached
                .send(other_runtime.attach_store_for_test())
                .unwrap();
        });
        ready.wait();
        let planning_observed = Cell::new(false);
        let mut frame = [old; 4];
        let plan = synthetic_roots(opaque, &mut frame).prepare_fixups(|_, _, raw| {
            runtime.ensure_direct_reference_relocation_admitted()?;
            if !planning_observed.replace(true) {
                assert!(matches!(
                    observed.recv_timeout(Duration::from_millis(50)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ));
            }
            Ok(if raw == old { new } else { raw })
        })?;
        assert!(planning_observed.get());
        plan.publish_and_apply(|_, _| {
            runtime.ensure_direct_reference_relocation_admitted()?;
            assert!(matches!(
                observed.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            Ok(())
        })?;
        assert_eq!(opaque.gc_roots().transaction_root_handle(cell), Some(new));
        assert_eq!(frame, [new, old, new, new]);
        assert!(matches!(
            observed.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(admission);
        let second = observed
            .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();
        worker.join().unwrap();
        assert!(
            runtime
                .ensure_direct_reference_relocation_admitted()
                .is_err()
        );
        drop(second);
        Ok(())
    }

    #[cfg(feature = "stack-switching")]
    #[test]
    fn untyped_continuation_payloads_defer_inventory() {
        let engine = inventory_test_engine();
        let mut store = Store::new(&engine, ());
        let opaque = store.as_store_opaque();
        let mut continuation = crate::vm::VMContRef::empty();
        continuation.args.length = 1;
        opaque
            .continuations
            .push(alloc::boxed::Box::new(continuation));
        let error = opaque.transaction_stack_roots().err().unwrap();
        assert!(error.to_string().contains("untyped continuation"));
        // Do not leave an invalid occupied buffer for VMContRef's destructor.
        opaque.continuations[0].args.length = 0;
    }

    #[cfg(feature = "stack-switching")]
    #[test]
    fn running_continuation_without_tls_trace_defers_inventory() {
        let engine = inventory_test_engine();
        let mut store = Store::new(&engine, ());
        let opaque = store.as_store_opaque();
        let mut continuation = crate::vm::VMContRef::empty();
        continuation.common_stack_information.state = crate::vm::VMStackState::Running;
        opaque
            .continuations
            .push(alloc::boxed::Box::new(continuation));
        let error = opaque.transaction_stack_roots().err().unwrap();
        assert!(error.to_string().contains("no active frame trace"));
        opaque.continuations[0].common_stack_information.state = crate::vm::VMStackState::Fresh;
    }

    // Ambiguity proves the guards cannot implement Send or Sync. If they do,
    // both implementations below apply and inference fails to choose one.
    #[test]
    fn safepoint_and_plan_are_thread_bound() {
        trait AmbiguousIfSend<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfSend<()> for T {}
        impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}
        trait AmbiguousIfSync<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfSync<()> for T {}
        impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
        let _ = <TransactionStackRoots<'static> as AmbiguousIfSend<_>>::check;
        let _ = <PreparedTransactionStackFixups<'static> as AmbiguousIfSend<_>>::check;
        let _ = <TransactionStackRoots<'static> as AmbiguousIfSync<_>>::check;
        let _ = <PreparedTransactionStackFixups<'static> as AmbiguousIfSync<_>>::check;
    }

    mod lp_faults {
        use super::*;
        use crate::ValRaw;
        use crate::runtime::transaction::persist::{
            PendingCommitLogEntry, PendingGranuleUndo, RecordingBackendEvent, TxDurableLog,
        };
        use alloc::sync::Arc;
        use std::sync::Mutex;

        const OLD: u64 = 0x8000_0002_0000_0400;
        const NEW: u64 = 0x8000_0003_0000_0400;
        type Events = Arc<Mutex<Vec<RecordingBackendEvent>>>;

        fn prepare_authority(
            store: &mut StoreOpaque,
        ) -> Result<(u32, u32, PendingCommitLogEntry, Events)> {
            let (log, events) = TxDurableLog::recording_backend_with_retire_failure_for_test();
            let state = store.transaction_state_mut();
            state.install_durable_log(log)?;
            state.begin()?;
            let (stream, txid) = state.durable_publication_ids()?;
            let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
            let marker = state.publish_tmemory_undo_before_in_place_write(stream, txid, &undo)?;
            Ok((stream, txid, marker, events))
        }

        fn lp_seen(events: &Events) -> bool {
            events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, RecordingBackendEvent::MarkLogEntryCommitted(_)))
        }

        fn cleanup_seen(events: &Events) -> bool {
            events.lock().unwrap().iter().any(|event| {
                matches!(
                    event,
                    RecordingBackendEvent::RetireCommittedLinearUndoChunk(_)
                )
            })
        }

        #[test]
        fn shared_root_validation_blocks_actual_lp_authority() -> Result<()> {
            let engine = Engine::default();
            let mut store = Store::new(&engine, ());
            let opaque = store.as_store_opaque();
            let (stream, txid, marker, events) = prepare_authority(opaque)?;
            let (cell, _alive) = opaque.gc_roots_mut().push_owned_transaction_root(OLD);
            let mut raw = [ValRaw::transactionref(OLD), ValRaw::i64(OLD as i64)];
            let slot = NonNull::from(&mut raw[0]);
            // SAFETY: this initialized allocation stays live and unmoved until
            // unregister below, and only the guarded plan may rewrite its root.
            let registration = unsafe {
                opaque.gc_roots_mut().register_transaction_raw_roots(
                    NonNull::from(&mut raw[..]).into(),
                    vec![slot.into()],
                )
            };
            let mut frame = [OLD; 4];
            let plan = synthetic_roots(opaque, &mut frame)
                .prepare_fixups(|_, _, value| Ok(if value == OLD { NEW } else { value }))?;
            // Fault injection: invalidate the registry AFTER preparation.
            // Validation must reject its epoch before calling the actual LP.
            plan.roots
                .safepoint
                .store
                .gc_roots_mut()
                .push_transaction_root(OLD);
            let entered = Cell::new(false);
            assert!(
                plan.publish_and_apply(|state, _| {
                    entered.set(true);
                    state.publish_commit_lp_authority(stream, txid, marker)
                })
                .is_err()
            );
            assert!(!entered.get());
            assert!(!lp_seen(&events));
            // Read the actual shared cells/buffer, not the preparation snapshot.
            assert_eq!(opaque.gc_roots().transaction_root_handle(cell), Some(OLD));
            assert_eq!(raw[0].get_transactionref(), OLD);
            assert_eq!(raw[1].get_i64(), OLD as i64);
            assert_eq!(frame, [OLD; 4]);
            opaque
                .gc_roots_mut()
                .unregister_transaction_raw_roots(registration);
            opaque.transaction_state_mut().abort()?;
            Ok(())
        }

        #[test]
        fn lp_receipt_failure_preserves_shared_and_stack_roots() -> Result<()> {
            let engine = Engine::default();
            let mut store = Store::new(&engine, ());
            let opaque = store.as_store_opaque();
            let (stream, txid, mut marker, events) = prepare_authority(opaque)?;
            let (cell, _alive) = opaque.gc_roots_mut().push_owned_transaction_root(OLD);
            let mut raw = [ValRaw::transactionref(OLD), ValRaw::i64(OLD as i64)];
            let slot = NonNull::from(&mut raw[0]);
            // SAFETY: allocation and initialized root layout outlive the guard.
            let registration = unsafe {
                opaque.gc_roots_mut().register_transaction_raw_roots(
                    NonNull::from(&mut raw[..]).into(),
                    vec![slot.into()],
                )
            };
            let mut frame = [OLD; 4];
            let plan = synthetic_roots(opaque, &mut frame)
                .prepare_fixups(|_, _, value| Ok(if value == OLD { NEW } else { value }))?;
            // The production authority rejects this receipt before commitment.
            marker.data_block_generation ^= 1;
            let result = plan.publish_and_apply(|state, _| {
                state.publish_commit_lp_authority(stream, txid, marker)
            });
            assert!(result.is_err());
            assert!(!lp_seen(&events));
            assert!(!cleanup_seen(&events));
            assert_eq!(opaque.gc_roots().transaction_root_handle(cell), Some(OLD));
            assert_eq!(raw[0].get_transactionref(), OLD);
            assert_eq!(raw[1].get_i64(), OLD as i64);
            assert_eq!(frame, [OLD; 4]);
            assert!(opaque.transaction_state().publication_requires_recovery());
            opaque
                .gc_roots_mut()
                .unregister_transaction_raw_roots(registration);
            // The authority treats an entered, failed LP as uncertain. Keep
            // its recovery quarantine, but release this test thread's TLS.
            opaque
                .transaction_state_mut()
                .quarantine_active_publication_for_recovery()?;
            Ok(())
        }

        #[test]
        fn actual_lp_applies_shared_roots_before_deferred_cleanup_fault() -> Result<()> {
            let engine = Engine::default();
            let mut store = Store::new(&engine, ());
            let opaque = store.as_store_opaque();
            let (stream, txid, marker, events) = prepare_authority(opaque)?;
            let (cell, _alive) = opaque.gc_roots_mut().push_owned_transaction_root(OLD);
            let mut raw = [ValRaw::transactionref(OLD), ValRaw::i64(OLD as i64)];
            let slot = NonNull::from(&mut raw[0]);
            // SAFETY: the buffer is live, initialized and stable through apply.
            let registration = unsafe {
                opaque.gc_roots_mut().register_transaction_raw_roots(
                    NonNull::from(&mut raw[..]).into(),
                    vec![slot.into()],
                )
            };
            let mut frame = [OLD; 4];
            let plan = synthetic_roots(opaque, &mut frame)
                .prepare_fixups(|_, _, value| Ok(if value == OLD { NEW } else { value }))?;
            plan.publish_and_apply(|state, _| {
                // Observe the real shared buffer immediately before and after
                // the authority, while the exclusive safepoint is still held.
                assert_eq!(unsafe { slot.as_ref() }.get_transactionref(), OLD);
                state.publish_commit_lp_authority(stream, txid, marker)?;
                assert!(lp_seen(&events));
                assert!(!cleanup_seen(&events));
                assert_eq!(unsafe { slot.as_ref() }.get_transactionref(), OLD);
                Ok(())
            })?;
            assert_eq!(opaque.gc_roots().transaction_root_handle(cell), Some(NEW));
            assert_eq!(raw[0].get_transactionref(), NEW);
            assert_eq!(raw[1].get_i64(), OLD as i64);
            assert_eq!(frame, [NEW, OLD, NEW, NEW]);
            assert!(!cleanup_seen(&events));
            // The injected retirement failure happens only after root apply.
            opaque
                .transaction_state_mut()
                .finish_commit_lp_cleanup(stream);
            assert!(cleanup_seen(&events));
            assert!(events.lock().unwrap().iter().any(|event| matches!(
                event,
                RecordingBackendEvent::RetireCommittedLinearUndoChunkFailed(_)
            )));
            assert_eq!(opaque.gc_roots().transaction_root_handle(cell), Some(NEW));
            assert_eq!(raw[0].get_transactionref(), NEW);
            opaque
                .gc_roots_mut()
                .unregister_transaction_raw_roots(registration);
            opaque.transaction_state_mut().complete_commit()?;
            Ok(())
        }
    }

    mod raw_transforms {
        use super::*;
        use crate::ValRaw;
        use crate::runtime::transaction::{
            GlobalSnapshot, TransactionConfig, TransactionRegionRuntime,
            direct_address::{DirectRef, PersistentDirectRef},
        };

        fn attached_store() -> Result<(Store<()>, TransactionRegionRuntime)> {
            let engine = Engine::default();
            let mut store = Store::new(&engine, ());
            let runtime = TransactionRegionRuntime::default();
            store
                .as_store_opaque()
                .transaction_attach_region_runtime_for_test(
                    runtime.clone(),
                    TransactionConfig::default(),
                )?;
            Ok((store, runtime))
        }

        #[test]
        fn raw_transform_requires_admission_before_callbacks() -> Result<()> {
            let (mut store, _runtime) = attached_store()?;
            let resolved = Cell::new(false);
            let published = Cell::new(false);
            assert!(
                store
                    .as_store_opaque()
                    .publish_direct_reference_transform_admitted(
                        |raw| {
                            resolved.set(true);
                            Ok(raw)
                        },
                        |_, _| {
                            published.set(true);
                            Ok(())
                        },
                    )
                    .is_err()
            );
            assert!(!resolved.get());
            assert!(!published.get());
            Ok(())
        }

        #[test]
        fn raw_transform_keeps_physical_versions_distinct_across_workspace_and_host_roots()
        -> Result<()> {
            let (mut store, runtime) = attached_store()?;
            let _admission = runtime.begin_direct_reference_relocation()?;
            let opaque = store.as_store_opaque();
            // Synthetic physical words: the external graph proof may assign
            // both records the same identity, but its raw keys remain distinct.
            // This test does not claim to authenticate real mapped records.
            let first = PersistentDirectRef::new(0x1000, 3)?.as_raw();
            let second = PersistentDirectRef::new(0x1800, 4)?.as_raw();
            let first_target = PersistentDirectRef::new(0x2000, 7)?.as_raw();
            let second_target = PersistentDirectRef::new(0x2800, 8)?.as_raw();
            let identity = ObjectId { object_index: 7 };
            let identities = [(first, identity), (second, identity)];
            assert_eq!(identities[0].1, identities[1].1);
            let targets = BTreeMap::from([(first, first_target), (second, second_target)]);
            opaque
                .transaction_state_mut()
                .begin_with_region_runtime(&runtime)?;
            opaque
                .transaction_state_mut()
                .stage_global(0, GlobalSnapshot::TxnRef(first))?;
            opaque
                .transaction_state_mut()
                .stage_global(1, GlobalSnapshot::TxnRef(second))?;
            opaque
                .transaction_state_mut()
                .stage_global(2, GlobalSnapshot::I64(first as i64))?;
            let (first_cell, _first_alive) =
                opaque.gc_roots_mut().push_owned_transaction_root(first);
            let (second_cell, _second_alive) =
                opaque.gc_roots_mut().push_owned_transaction_root(second);
            let leaves = [
                0,
                DirectRef::I31(-7).as_raw()?,
                DirectRef::Volatile(16).as_raw()?,
                DirectRef::Extern(24).as_raw()?,
            ];
            let mut raw = [
                ValRaw::transactionref(first),
                ValRaw::transactionref(second),
                ValRaw::transactionref(leaves[0]),
                ValRaw::transactionref(leaves[1]),
                ValRaw::transactionref(leaves[2]),
                ValRaw::transactionref(leaves[3]),
                ValRaw::i64(first as i64),
            ];
            let base = NonNull::new(raw.as_mut_ptr()).unwrap();
            let slots = (0..6)
                .map(|i| {
                    // SAFETY: each index names an initialized reference slot;
                    // the identical-bit i64 scalar at index 6 is deliberately absent.
                    unsafe { NonNull::new_unchecked(base.as_ptr().add(i)) }.into()
                })
                .collect();
            // SAFETY: raw remains live and stable until unregister, with no
            // Rust slice argument retained across the publication callback.
            let registration = unsafe {
                opaque.gc_roots_mut().register_transaction_raw_roots(
                    NonNull::slice_from_raw_parts(base, 7).into(),
                    slots,
                )
            };
            let mut seen = Vec::new();
            let result = opaque.publish_direct_reference_transform_admitted(
                |word| {
                    seen.push(word);
                    match DirectRef::decode(word)? {
                        DirectRef::Persistent(_) => targets
                            .get(&word)
                            .copied()
                            .context("unrecognized persistent root"),
                        _ => Ok(word),
                    }
                },
                |state, _| {
                    assert_eq!(
                        state.staged_global_owned(None, 0),
                        Some(GlobalSnapshot::TxnRef(first))
                    );
                    assert_eq!(
                        state.staged_global_owned(None, 1),
                        Some(GlobalSnapshot::TxnRef(second))
                    );
                    Ok(42)
                },
            )?;
            assert_eq!(result, 42);
            assert!(seen.contains(&first) && seen.contains(&second));
            assert_eq!(
                opaque.transaction_state().staged_global_owned(None, 0),
                Some(GlobalSnapshot::TxnRef(first_target))
            );
            assert_eq!(
                opaque.transaction_state().staged_global_owned(None, 1),
                Some(GlobalSnapshot::TxnRef(second_target))
            );
            assert_eq!(
                opaque.transaction_state().staged_global_owned(None, 2),
                Some(GlobalSnapshot::I64(first as i64))
            );
            assert_eq!(
                opaque.gc_roots().transaction_root_handle(first_cell),
                Some(first_target)
            );
            assert_eq!(
                opaque.gc_roots().transaction_root_handle(second_cell),
                Some(second_target)
            );
            assert_eq!(raw[0].get_transactionref(), first_target);
            assert_eq!(raw[1].get_transactionref(), second_target);
            for (slot, expected) in raw[2..6].iter().zip(leaves) {
                assert_eq!(slot.get_transactionref(), expected);
            }
            assert_eq!(raw[6].get_i64(), first as i64);
            opaque
                .gc_roots_mut()
                .unregister_transaction_raw_roots(registration);
            opaque.transaction_state_mut().abort()?;
            Ok(())
        }

        #[test]
        fn raw_transform_unknown_persistent_root_fails_before_publication() -> Result<()> {
            let (mut store, runtime) = attached_store()?;
            let _admission = runtime.begin_direct_reference_relocation()?;
            let opaque = store.as_store_opaque();
            let known = PersistentDirectRef::new(0x1000, 3)?.as_raw();
            let missing = PersistentDirectRef::new(0x1800, 4)?.as_raw();
            let target = PersistentDirectRef::new(0x2000, 7)?.as_raw();
            opaque
                .transaction_state_mut()
                .begin_with_region_runtime(&runtime)?;
            opaque
                .transaction_state_mut()
                .stage_global(0, GlobalSnapshot::TxnRef(known))?;
            let (known_cell, _known_alive) =
                opaque.gc_roots_mut().push_owned_transaction_root(known);
            let (missing_cell, _missing_alive) =
                opaque.gc_roots_mut().push_owned_transaction_root(missing);
            let published = Cell::new(false);
            let mut resolved = 0;
            let result = opaque.publish_direct_reference_transform_admitted(
                |raw| {
                    resolved += 1;
                    if raw == known {
                        return Ok(target);
                    }
                    match DirectRef::decode(raw)? {
                        DirectRef::Persistent(_) => bail!("unrecognized persistent root"),
                        _ => Ok(raw),
                    }
                },
                |_, _| {
                    published.set(true);
                    Ok(())
                },
            );
            assert!(result.is_err());
            // A workspace and an earlier host cell were already prepared.
            assert!(resolved >= 3);
            assert!(!published.get());
            assert_eq!(
                opaque.transaction_state().staged_global_owned(None, 0),
                Some(GlobalSnapshot::TxnRef(known))
            );
            assert_eq!(
                opaque.gc_roots().transaction_root_handle(known_cell),
                Some(known)
            );
            assert_eq!(
                opaque.gc_roots().transaction_root_handle(missing_cell),
                Some(missing)
            );
            opaque.transaction_state_mut().abort()?;
            Ok(())
        }
    }

    #[cfg(feature = "cranelift")]
    mod compiled_wasm {
        use super::*;
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::{
            AsContextMut, Caller, Config, Func, Inlining, Instance, Module, OptLevel, ValRaw,
        };

        #[derive(Default)]
        struct Probe {
            calls: usize,
            inventory: TransactionStackInventory,
            published: bool,
        }

        #[derive(Clone, Copy)]
        enum FixupPath {
            StackPlan,
            RawTransform,
            RejectRawTransform,
        }

        fn nested_frame_fixups(opt_level: OptLevel, apply: bool, path: FixupPath) -> Result<()> {
            let mut config = Config::new();
            config.wasm_gc(true);
            config.compiler_inlining(Inlining::No);
            config.cranelift_opt_level(opt_level);
            let engine = Engine::new(&config)?;
            let mut store = Store::new(&engine, Probe::default());
            if !matches!(path, FixupPath::StackPlan) {
                use crate::runtime::transaction::{TransactionConfig, TransactionRegionRuntime};
                store
                    .as_store_opaque()
                    .transaction_attach_region_runtime_for_test(
                        TransactionRegionRuntime::default(),
                        TransactionConfig::default(),
                    )?;
            }

            // Use real Store-owned volatile objects, without requiring a
            // persistent heap or a collector. Each replacement differs ONLY
            // above bit 31, detecting narrow writes and narrow reloads.
            let mut refs = [0u64; 4];
            let (state, objects) = store
                .as_store_opaque()
                .transaction_state_and_object_table_mut();
            for (raw, handle) in
                refs.iter_mut()
                    .zip([0x8000_0100, 0x8000_0200, 0xc000_0100, 0xc000_0200])
            {
                let object = objects.allocate_struct(vec![])?;
                objects.associate_transaction_ref_handle_for_object_id(handle, object)?;
                *raw =
                    state.transaction_ref_handle_for_object_id_avoiding(objects, object, |_| {
                        false
                    })?;
                assert_eq!(*raw, DirectRef::Volatile(handle).as_raw()?);
                assert!(*raw > u64::from(u32::MAX));
            }
            assert_eq!(refs[0] as u32, refs[2] as u32);
            assert_eq!(refs[1] as u32, refs[3] as u32);
            assert_ne!(refs[0], refs[2]);
            assert_ne!(refs[1], refs[3]);

            let source = format!(
                r#"(module
                    (import "host" "safepoint" (func $safepoint))
                    (func $inner (param $operand teqref) (param $expected teqref) (result i32)
                        ;; Only the operand stack keeps this value live at the call.
                        local.get $operand
                        call $safepoint
                        local.get $expected
                        tref.eq)
                    (func (export "run")
                        (param $local teqref) (param $operand teqref)
                        (param $expected_local teqref) (param $expected_operand teqref)
                        (param $scalar i64) (result i32)
                        (local $root teqref)
                        local.get $local
                        local.set $root
                        local.get $operand
                        local.get $expected_operand
                        call $inner
                        local.get $root
                        local.get $expected_local
                        tref.eq
                        i32.and
                        ;; Same bits as a transaction root, but never marked.
                        local.get $scalar
                        i64.const {scalar}
                        i64.eq
                        i32.and))"#,
                scalar = refs[0] as i64,
            );
            let module = Module::new(&engine, wat::parse_str(source)?)?;
            let safepoint = Func::wrap(
                &mut store,
                move |mut caller: Caller<'_, Probe>| -> Result<()> {
                    let context = caller.as_context_mut();
                    let runtime = context.0.transaction_region_runtime().clone();
                    let _admission = if matches!(path, FixupPath::StackPlan) {
                        None
                    } else {
                        Some(runtime.begin_direct_reference_relocation()?)
                    };
                    let roots = context.0.transaction_stack_roots()?;
                    let inventory = roots.inventory();
                    ensure!(
                        inventory.active_frames >= 2,
                        "nested Wasm frames were not traced"
                    );
                    ensure!(
                        inventory.slots >= 2,
                        "compiled transaction spill slots were not found"
                    );
                    let mut before = Vec::new();
                    roots.visit(|slot| {
                        before.push(*slot);
                        Ok(())
                    })?;
                    ensure!(
                        before.contains(&refs[0]) && before.contains(&refs[1]),
                        "local and operand roots must both retain all 64 bits"
                    );
                    let mut published = false;
                    if matches!(path, FixupPath::StackPlan) {
                        let plan = roots.prepare_fixups(|state, objects, old| {
                            let replacement = if old == refs[0] {
                                refs[2]
                            } else if old == refs[1] {
                                refs[3]
                            } else {
                                old
                            };
                            // Both source and target are genuine, still-live teqrefs.
                            state.object_id_for_transaction_ref_handle(objects, old)?;
                            state.object_id_for_transaction_ref_handle(objects, replacement)?;
                            Ok(replacement)
                        })?;
                        if apply {
                            plan.publish_and_apply(|_, _| {
                                // No persistent graph changes in this adapter test:
                                // all replacement objects are already live in memory.
                                published = true;
                                Ok(())
                            })?;
                        } else {
                            drop(plan);
                        }
                    } else {
                        // Drop this inventory borrow, then let the new entry
                        // point rediscover and own the actual stopped frames.
                        drop(roots);
                        let result = context.0.publish_direct_reference_transform_admitted(
                            |old| {
                                // These are valid volatile test references:
                                // exercise an arbitrary unary callback without
                                // claiming a persistent graph relocation proof.
                                if matches!(path, FixupPath::RejectRawTransform) && old == refs[1] {
                                    bail!("raw transform resolver fault");
                                }
                                Ok(if old == refs[0] {
                                    refs[2]
                                } else if old == refs[1] {
                                    refs[3]
                                } else {
                                    old
                                })
                            },
                            |_, _| {
                                published = true;
                                Ok(())
                            },
                        );
                        if matches!(path, FixupPath::RejectRawTransform) {
                            assert!(result.is_err());
                            assert!(!published);
                        } else {
                            result?;
                        }
                    }
                    caller.data_mut().calls += 1;
                    caller.data_mut().inventory = inventory;
                    caller.data_mut().published = published;
                    Ok(())
                },
            );
            let instance = Instance::new(&mut store, &module, &[safepoint.into()])?;
            let run = instance.get_func(&mut store, "run").unwrap();
            let expected = if apply {
                [refs[2], refs[3]]
            } else {
                [refs[0], refs[1]]
            };
            let mut values = [
                ValRaw::transactionref(refs[0]),
                ValRaw::transactionref(refs[1]),
                ValRaw::transactionref(expected[0]),
                ValRaw::transactionref(expected[1]),
                ValRaw::i64(refs[0] as i64),
            ];
            // SAFETY: the five initialized slots match run's signature, leave
            // room for its i32 result, and contain valid teqrefs backed by this
            // Store's live objects. No root escapes or is reclaimed here.
            unsafe {
                run.call_unchecked(&mut store, &mut values[..])?;
            }
            assert_eq!(
                values[0].get_i32(),
                1,
                "Wasm must reload both roots and preserve its i64 scalar"
            );
            assert_eq!(store.data().calls, 1);
            assert!(store.data().inventory.active_frames >= 2);
            assert_eq!(store.data().published, apply);
            Ok(())
        }

        #[test]
        fn host_safepoint_reloads_nested_locals_and_operands() -> Result<()> {
            nested_frame_fixups(OptLevel::None, true, FixupPath::StackPlan)
        }

        #[test]
        fn optimized_host_safepoint_reloads_full_width_roots() -> Result<()> {
            nested_frame_fixups(OptLevel::Speed, true, FixupPath::StackPlan)
        }

        #[test]
        fn admitted_raw_transform_reloads_compiled_roots_without_identity_lookup() -> Result<()> {
            nested_frame_fixups(OptLevel::Speed, true, FixupPath::RawTransform)
        }

        #[test]
        fn rejected_raw_transform_preserves_compiled_roots_and_scalar() -> Result<()> {
            nested_frame_fixups(OptLevel::Speed, false, FixupPath::RejectRawTransform)
        }

        #[test]
        fn discarded_host_safepoint_plan_leaves_wasm_values_unchanged() -> Result<()> {
            nested_frame_fixups(OptLevel::Speed, false, FixupPath::StackPlan)
        }
    }
}
