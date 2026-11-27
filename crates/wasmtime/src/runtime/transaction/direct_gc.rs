//! In-place survivor witnesses (GCIP1). A witness carries the validated
//! original record into the selected main control seal; it never claims a
//! physical copy or authorizes retirement on its own. No Store root rewrite is
//! needed. Offsets witness every survivor; the object table witnesses in a
//! `NonMoving` cycle (`addressing::survivor_proof`).
use super::persist::{GcCopyCertificate, GcCopyContext, GcValidatedObject};
use crate::prelude::*;

pub(super) const IN_PLACE_MAGIC: &[u8; 5] = b"GCIP1";

/// Typed producer boundary for the shared control-carrier representation.
/// Only the selected main seal turns these proposed bytes into authority.
pub(super) struct InPlaceSurvivorWitness(GcCopyCertificate);
impl InPlaceSurvivorWitness {
    pub(super) fn prepare(
        context: &mut GcCopyContext,
        source: &GcValidatedObject,
        serial: u64,
        epoch: u64,
    ) -> Result<Self> {
        let reference = source.reference();
        let provenance = context.prepare_source(reference, source.kind())?;
        ensure!(
            provenance.predecessor_serial == 0,
            "in-place source already has a selected witness"
        );
        let certificate = GcCopyCertificate {
            serial,
            epoch,
            predecessor_serial: 0,
            kind: source.kind(),
            origin: provenance.origin,
            expected: reference,
            replacement: reference,
        };
        certificate.validate()?;
        Ok(Self(certificate))
    }
    pub(super) fn into_control_carrier(self) -> GcCopyCertificate {
        self.0
    }
}

/// This is a distinct proof kind, not a source==destination GCRL2 copy. Compare
/// complete record identity, framing, physical generation and validated CRC.
/// The shared rules hold for every addressing; the addressing adds the framing
/// of the record it names (`GcRecordFormat::validate_survivor_witness`).
pub(super) fn validate_in_place(certificate: &GcCopyCertificate) -> Result<()> {
    use super::{GcRecordFormat, SelectedGcFormat};
    ensure!(
        certificate.predecessor_serial == 0
            && certificate.origin.initial == certificate.expected
            && certificate.expected == certificate.replacement,
        "GCIP1 requires the original in-place ordinary source"
    );
    <SelectedGcFormat as GcRecordFormat>::validate_survivor_witness(&certificate.expected)
}

#[cfg(all(
    test,
    feature = "transaction-address-offset",
    feature = "cranelift",
    feature = "wat",
    unix
))]
mod tests {
    use super::*;
    use crate::runtime::transaction::gc_test_support::{GC_TEST_STALL_TIMEOUT, GcTestPollBudget};
    use crate::runtime::transaction::{
        ObjectId, ObjectKind,
        durable_gc::{ReadBudget, ScanRead},
        persist::gc_control::ControlPayload,
        retained_view::RetainedGraphView,
    };
    use crate::runtime::vm::block_region::{BLOCK_SIZE, ValidatedControlBundle};
    use crate::runtime::vm::retained::RetainedObjectCut;
    use crate::{
        AsContextMut, Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig,
        TransactionPersistentGcReport,
    };
    use std::collections::{BTreeMap, BTreeSet};

    const GRAPH: &str = r#"(module
      (rec (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N))))))
      (type $A (tarray (mut i32)))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (pglobal $junk (mut (tref null $A)) (tref.null $A))
      (tfunc (export "seed") (local $a (tref null $N)) (local $b (tref null $N))
        (local.set $a (tstruct.new $N (i32.const 11) (tref.null $N)))
        (local.set $b (tstruct.new $N (i32.const 7) (local.get $a)))
        (tstruct.set $N $next (tref.cast_write (local.get $a)) (local.get $b))
        (tglobal.set $root (local.get $a))
        (tglobal.set $junk (tarray.new $A (i32.const 99) (i32.const 30000))))
      (tfunc (export "replace-junk")
        (tglobal.set $junk (tarray.new $A (i32.const 88) (i32.const 30000))))
      (tfunc (export "clear") (tglobal.set $junk (tref.null $A)))
      (tfunc (export "set") (param i32)
        (tstruct.set $N $v (tref.cast_write (tglobal.get $root)) (local.get 0)))
      (tfunc (export "check") (result i32 i32 i32)
        (tstruct.get $N $v (tref.cast_read (tglobal.get $root)))
        (tstruct.get $N $v (tref.cast_read
          (tstruct.get $N $next (tref.cast_read (tglobal.get $root)))))
        (tref.eq (tglobal.get $root) (tstruct.get $N $next (tref.cast_read
          (tstruct.get $N $next (tref.cast_read (tglobal.get $root))))))))"#;

    fn engine_module() -> Result<(Engine, Module)> {
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, GRAPH)?;
        Ok((engine, module))
    }
    fn check(store: &mut Store<()>, instance: &Instance) -> Result<()> {
        check_value(store, instance, 11)
    }
    fn check_value(store: &mut Store<()>, instance: &Instance, expected: i32) -> Result<()> {
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32)>(&mut *store, "check")?
                .call(store, ())?,
            (expected, 7, 1)
        );
        Ok(())
    }
    fn certificates(store: &Store<()>) -> Result<Vec<GcCopyCertificate>> {
        let reader = store.transaction_state().durable_log.gc_page_reader()?;
        Ok(ValidatedControlBundle::read_selected(&reader, 0)?
            .map(|s| s.copies().map(|w| *w.certificate()).collect())
            .unwrap_or_default())
    }
    /// Productive polls one wait may observe: the bound on progress, which
    /// load does not change. Measured alone on Selene: 7 for an in-place
    /// collection, 4 to the first admitted call.
    const DIRECT_GC_PRODUCTIVE_LIMIT: u64 = 4096;

    /// Load slows each poll, not their number: a 60 s bound on the whole wait
    /// failed under load after six productive polls. Time bounds only a stall
    /// (see `GcTestPollBudget`).
    fn wait_for_direct_gc(
        label: &str,
        mut observe: impl FnMut() -> Result<(TransactionPersistentGcReport, bool)>,
    ) -> Result<TransactionPersistentGcReport> {
        let mut polls = GcTestPollBudget::new(
            label.into(),
            DIRECT_GC_PRODUCTIVE_LIMIT,
            GC_TEST_STALL_TIMEOUT,
        );
        loop {
            let (report, done) = observe()?;
            polls.observe(report.clone())?;
            if done {
                return Ok(report);
            }
            if !report.complete && report.slices == 0 {
                std::thread::yield_now();
            }
        }
    }

    fn collect(store: &mut Store<()>) -> Result<()> {
        // The collector the store binds: in-place homes default to Reference.
        let incremental = crate::runtime::transaction::compatibility::default_collector(
            crate::TransactionBuildComponents::compiled(),
        )
        .unwrap_or_else(crate::TransactionPersistentCollector::default)
        .supports_incremental_collection();
        wait_for_direct_gc("direct in-place collection", || {
            // Qualify the common in-place witness phase independently of
            // whether the outer Store API selects subsequent moving compaction.
            let r =
                store
                    .as_context_mut()
                    .0
                    .collect_paged_cycle(TransactionPersistentGcConfig {
                        max_slices: incremental.then_some(8),
                        ..Default::default()
                    })?;
            if !incremental {
                ensure!(
                    r.complete && r.transactions_allowed,
                    "synchronous Reference returned partial in-place collection: {r:?}"
                );
            }
            assert_eq!((r.copied_objects, r.copied_bytes), (0, 0));
            let done = r.complete;
            Ok((r, done))
        })?;
        Ok(())
    }

    /// The store's collector cuts a cycle into calls (`max_slices`); the
    /// reference collector, the in-place default, runs a cycle in one call.
    fn bound_collector_is_incremental() -> bool {
        crate::runtime::transaction::compatibility::default_collector(
            crate::TransactionBuildComponents::compiled(),
        )
        .unwrap_or_else(crate::TransactionPersistentCollector::default)
        .supports_incremental_collection()
    }

    // Use a fresh graph at the closing boundary and walk it independently of
    // the incremental marks and version-difference survivor rule.
    fn reachable_at_f(store: &Store<()>) -> Result<BTreeSet<u64>> {
        let state = store.transaction_state();
        let log = &state.durable_log;
        let reader = log.gc_page_reader()?;
        let mut view = None;
        log.with_recovered_region_snapshot(&mut |recovered, _| {
            let cut = RetainedObjectCut::capture(recovered, &reader)?;
            view = Some(RetainedGraphView::new(recovered, &cut, &reader)?);
            Ok(())
        })?;
        let mut view = view.context("missing current F graph")?;
        let mut pending: Vec<_> = state
            .persistent_root_ids()?
            .into_iter()
            .map(|id| id.object_index)
            .collect();
        let mut live = BTreeSet::new();
        let budget = ReadBudget {
            bytes: 64 * 1024,
            work: 1024,
        };
        while let Some(id) = pending.pop() {
            if !live.insert(id) {
                continue;
            }
            loop {
                let prepared = view.prepare_object(id, budget)?;
                if prepared.done {
                    break;
                }
                ensure!(
                    prepared.bytes > 0 || prepared.work > 0,
                    "F source preparation stalled"
                );
            }
            let mut cursor = 0;
            loop {
                match view.edge_at(id, cursor, budget)? {
                    ScanRead::Item {
                        target,
                        next_cursor,
                        ..
                    } => {
                        pending.extend(target);
                        cursor = next_cursor;
                    }
                    ScanRead::End { .. } => break,
                    ScanRead::Yield => bail!("F reachability walk exhausted its read budget"),
                }
            }
        }
        Ok(live)
    }

    // Requires an unfinished cycle observable between host calls.
    #[cfg(any(
        feature = "transaction-gc-retained",
        feature = "transaction-gc-parallel"
    ))]
    #[test]
    fn direct_gc_interleaving_preserves_e_and_retires_old_physical_copies() -> Result<()> {
        // Zero logging: old physical copies are superseded chain members. An
        // in-place scheme keeps one record per object (design D1).
        if <crate::runtime::transaction::SelectedLoggingScheme as crate::runtime::transaction::LoggingScheme>::IN_PLACE_OBJECTS {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let (engine, module) = engine_module()?;
        let memory = dir.path().join("memory");
        let path = dir.path().join("log");
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &path, 128)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        for name in ["seed", "clear"] {
            instance
                .get_typed_func::<(), ()>(&mut store, name)?
                .call(&mut store, ())?;
        }
        let runtime = store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .context("missing shared runtime")?
            .clone();
        let log = &store.transaction_state().durable_log;
        let reader = log.gc_page_reader()?;
        let mut after = None;
        let old_array = loop {
            let (id, entry) = runtime
                .next_persistent_directory_candidate(after)?
                .context("unrooted array missing from E inventory")?;
            let entry = entry.context("missing resident record")?;
            if entry.kind == ObjectKind::Array {
                break log.describe_gc_resident_object_extent(&entry)?.address();
            }
            after = Some(id);
        };
        let mut config = TransactionPersistentGcConfig {
            interleave_transactions: true,
            max_slices: Some(1),
            ..Default::default()
        };
        wait_for_direct_gc("offset tracing admits an application call", || {
            let report = store.transaction_persistent_gc(config)?;
            assert!(!report.complete);
            let done = report.transactions_allowed;
            Ok((report, done))
        })?;
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            let error = store.transaction_persistent_gc_relocate().unwrap_err();
            assert!(
                format!("{error:#}").contains("unfinished exclusive E trace"),
                "{error:#}"
            );
        }
        instance
            .get_typed_func::<i32, ()>(&mut store, "set")?
            .call(&mut store, 25)?;
        check_value(&mut store, &instance, 25)?;
        reader.with_region_view(0, |view| {
            let meta = view.block_meta(old_array.chunk)?;
            assert!(meta.is_active_or_sealed()?);
            assert_eq!(meta.generation, old_array.generation);
            Ok(())
        })?;

        let reachable = reachable_at_f(&store)?;
        assert_eq!(reachable.len(), 2);
        assert!(!reachable.contains(&old_array.object));
        config.max_slices = None;
        assert!(store.transaction_persistent_gc(config)?.complete);
        for &object_index in &reachable {
            assert!(
                runtime
                    .persistent_object_directory_entry(ObjectId { object_index })?
                    .is_some()
            );
        }
        // The F root reaches the two cyclic nodes. Updating their chain no
        // longer republishes the unrooted array, so it can die in this cycle.
        check_value(&mut store, &instance, 25)?;
        assert!(
            runtime
                .persistent_object_directory_entry(ObjectId {
                    object_index: old_array.object,
                })?
                .is_none()
        );
        reader.with_region_view(0, |view| {
            let meta = view.block_meta(old_array.chunk)?;
            assert!(!meta.is_active_or_sealed()? || meta.generation != old_array.generation);
            Ok(())
        })?;
        // Changed-only writes are tiny and need not consume this large free
        // extent. Request the same array size to exercise actual allocator reuse.
        instance
            .get_typed_func::<(), ()>(&mut store, "replace-junk")?
            .call(&mut store, ())?;
        assert!(
            reader.with_region_view(0, |view| {
                Ok(view.block_meta(old_array.chunk)?.generation > old_array.generation)
            })?,
            "same-sized allocation did not reuse the retired E extent"
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())?;
        let expected = 25;

        collect(&mut store)?;
        assert!(
            runtime
                .persistent_object_directory_entry(ObjectId {
                    object_index: old_array.object,
                })?
                .is_none()
        );
        drop(reader);
        drop(runtime);
        drop(store);
        let mut reopened = Store::new(&engine, ());
        reopened.open_transaction_storage(&module, &memory, &path)?;
        let instance = Instance::new(&mut reopened, &module, &[])?;
        check_value(&mut reopened, &instance, expected)
    }

    #[test]
    fn direct_gc_in_place_sources_children_and_dead_chunks_survive_repeated_checkpoints()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (engine, module) = engine_module()?;
        let memory = dir.path().join("memory");
        let path = dir.path().join("log");
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &path, 128)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())?;
        let runtime = store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .unwrap()
            .clone();
        let log = &store.transaction_state().durable_log;
        let reader = log.gc_page_reader()?;
        let mut originals = BTreeMap::new();
        let mut dead = None;
        let mut after = None;
        while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
            let entry = entry.context("missing fixture source")?;
            let source = log.describe_gc_resident_object_extent(&entry)?.address();
            if entry.kind == ObjectKind::Struct {
                let bytes = reader.with_region_view(0, |v| {
                    v.read(
                        source.block as usize * BLOCK_SIZE + source.offset as usize,
                        source.len as usize,
                    )
                })?;
                originals.insert(id.object_index, (source, bytes));
            } else {
                dead = Some(source);
            }
            after = Some(id);
        }
        assert_eq!(originals.len(), 2);
        let mut previous = None;
        for _ in 0..3 {
            collect(&mut store)?;
            let proofs = certificates(&store)?;
            assert_eq!(proofs.len(), 2);
            if let Some(old) = previous {
                assert_eq!(proofs, old);
            }
            for proof in &proofs {
                assert_eq!(proof.expected, proof.replacement);
                let (source, bytes) = &originals[&proof.expected.object];
                assert_eq!(
                    (
                        proof.expected.block,
                        proof.expected.offset,
                        proof.expected.generation
                    ),
                    (source.block, source.offset, source.generation)
                );
                let actual = reader.with_region_view(0, |v| {
                    v.read(
                        source.block as usize * BLOCK_SIZE + source.offset as usize,
                        source.len as usize,
                    )
                })?;
                assert_eq!(&actual, bytes); // Includes both cyclic direct fields.
                assert_eq!(proof.expected.checksum, crate::runtime::transaction::persist::gc_record_checksum(bytes));
                reader.with_region_view(0, |view| {
                    let meta = view.block_meta(proof.expected.chunk)?;
                    ensure!(
                        meta.owner_thread & 0x3fff_ffff == proof.origin.stream,
                        "in-place source was replaced by a GC_COPY extent"
                    );
                    let origin = view.block_meta(proof.origin.final_log_block)?;
                    ensure!(
                        !origin.is_active_or_sealed()?
                            || origin.generation != proof.origin.final_log_generation,
                        "fixture retained ordinary LP authority instead of selected GCIP1"
                    );
                    Ok(())
                })?;
                let encoded = proof.encode()?;
                assert_eq!(&encoded[..5], b"GCIP1");
                let mut legacy = encoded;
                legacy[..5].copy_from_slice(b"GCRL2");
                assert!(GcCopyCertificate::decode(&legacy).is_err());
                let mut moved = *proof;
                moved.replacement.block += 1;
                assert!(moved.validate().is_err());
                let _ = ControlPayload::Copy(encoded);
            }
            previous = Some(proofs);
            check(&mut store, &instance)?;
        }
        let dead = dead.context("missing dead array")?;
        reader.with_region_view(0, |view| {
            let meta = view.block_meta(dead.chunk)?;
            ensure!(
                !meta.is_active_or_sealed()? || meta.generation != dead.generation,
                "fully dead ordinary source chunk was not reclaimed"
            );
            Ok(())
        })?;
        drop(reader);
        drop(runtime);
        drop(store);
        let mut cold = Store::new(&engine, ());
        cold.open_transaction_storage(&module, &memory, &path)?;
        let instance = Instance::new(&mut cold, &module, &[])?;
        check(&mut cold, &instance)?;
        assert_eq!(certificates(&cold)?, previous.unwrap());
        drop(cold);
        // A framing-preserving scalar corruption must fail the carried CRC;
        // missing ordinary logs cannot provide an old-body fallback.
        let victim = originals.values().next().unwrap().0;
        let mut native =
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(&path)?;
        let at = victim.block as usize * BLOCK_SIZE + victim.offset as usize + 60;
        let mut byte = native.read(at, 1)?;
        byte[0] ^= 1;
        native.write(at, &byte)?;
        native.flush(at, 1)?;
        native.fence()?;
        drop(native);
        let mut corrupt = Store::new(&engine, ());
        if !crate::runtime::transaction::derived::GC_CERTIFIES_PAYLOAD {
            // In-place homes: the carried proof certifies the record frame,
            // not the payload commits overwrite in place, so the changed
            // scalar is accepted (in-place offset design, risk R8).
            corrupt.open_transaction_storage(&module, &memory, &path)?;
            return Ok(());
        }
        let error = corrupt
            .open_transaction_storage(&module, &memory, &path)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("checksum mismatch"),
            "{error:#}"
        );
        Ok(())
    }

    // The before-seal cut is a partial-call contract. Reference has separate
    // actual-I/O fault/process-exit recovery coverage in the integration tests.
    #[cfg(any(
        feature = "transaction-gc-retained",
        feature = "transaction-gc-parallel"
    ))]
    #[test]
    #[ignore = "subprocess crash entry point"]
    fn direct_gc_crash_checkpoint_child() -> Result<()> {
        if !bound_collector_is_incremental() {
            return Ok(());
        }
        let path = std::path::PathBuf::from(std::env::var_os("DIRECT_GC_CRASH_DIR").unwrap());
        let mode = std::env::var("DIRECT_GC_CRASH_MODE")?;
        let (engine, module) = engine_module()?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &path.join("memory"), &path.join("log"), 128)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())?;
        if mode.ends_with('2') {
            collect(&mut store)?;
        }
        let before = certificates(&store)?;
        let reader = store.transaction_state().durable_log.gc_page_reader()?;
        let old_head = ValidatedControlBundle::read_selected(&reader, 0)?.map(|s| s.id());
        let mut initial_carriers = store
            .transaction_state()
            .durable_log
            .log_entries_for_test(crate::runtime::vm::block_region::GC_CARRIER_STREAM)
            .len();
        wait_for_direct_gc(&format!("direct checkpoint crash boundary {mode}"), || {
            // Observe the same shared in-place phase as collect() above.
            // The optional outer moving strategy bootstraps its first control
            // seal synchronously before tracing, outside these slice cuts.
            let report =
                store
                    .as_context_mut()
                    .0
                    .collect_paged_cycle(TransactionPersistentGcConfig {
                        max_slices: Some(1),
                        ..Default::default()
                    })?;
            let selected = ValidatedControlBundle::read_selected(&reader, 0)?;
            let new_head = selected.as_ref().map(|s| s.id());
            let carriers = store
                .transaction_state()
                .durable_log
                .log_entries_for_test(crate::runtime::vm::block_region::GC_CARRIER_STREAM)
                .len();
            let cut = if mode.starts_with("before") {
                carriers > initial_carriers && new_head == old_head
            } else {
                new_head != old_head
            };
            if cut {
                if mode.starts_with("before") {
                    assert_eq!(certificates(&store)?, before);
                }
            }
            initial_carriers = initial_carriers.min(carriers);
            Ok((report, cut))
        })?;
        std::process::exit(0); // No Store, runtime or mapping destructors.
    }

    // Requires an unfinished cycle observable between host calls.
    #[cfg(any(
        feature = "transaction-gc-retained",
        feature = "transaction-gc-parallel"
    ))]
    #[test]
    fn direct_gc_crash_before_after_first_and_reused_seals() -> Result<()> {
        // Partial-call cuts need an incremental collector (Reference has its
        // own fault coverage in the integration tests).
        if !bound_collector_is_incremental() {
            return Ok(());
        }
        let (engine, module) = engine_module()?;
        for mode in ["before1", "after1", "before2", "after2"] {
            let dir = tempfile::tempdir()?;
            let status = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "runtime::transaction::direct_gc::tests::direct_gc_crash_checkpoint_child",
                    "--ignored",
                ])
                .env("DIRECT_GC_CRASH_DIR", dir.path())
                .env("DIRECT_GC_CRASH_MODE", mode)
                .status()?;
            ensure!(status.success(), "crash child failed at {mode}");
            let mut cold = Store::new(&engine, ());
            cold.open_transaction_storage(
                &module,
                &dir.path().join("memory"),
                &dir.path().join("log"),
            )?;
            let instance = Instance::new(&mut cold, &module, &[])?;
            check(&mut cold, &instance).with_context(|| format!("cold read at {mode}"))?;
            instance
                .get_typed_func::<i32, ()>(&mut cold, "set")?
                .call(&mut cold, 12)
                .with_context(|| format!("first cold write at {mode}"))?;
            check_value(&mut cold, &instance, 12)?;
            collect(&mut cold).with_context(|| format!("cold collect at {mode}"))?;
            check_value(&mut cold, &instance, 12)
                .with_context(|| format!("post-cold-GC read at {mode}"))?;
        }
        Ok(())
    }
}
