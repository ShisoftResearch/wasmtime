use super::*;

const CAPTURED: [u64; 3] = [1, 257, 513];
#[derive(Clone, Copy)]
enum Progress {
    RetainedScan,
    PartialImport,
    Complete,
}

struct Roots;
impl GcGraph for Roots {
    type Error = crate::Error;
    fn root_at(&mut self, _: durable_gc::GcView, cursor: u64, _: ReadBudget) -> Result<ScanRead> {
        Ok(match CAPTURED.get(cursor as usize) {
            Some(&id) => ScanRead::Item {
                target: Some(id),
                next_cursor: cursor + 1,
                bytes: 8,
                work: 1,
            },
            None => ScanRead::End { bytes: 0, work: 1 },
        })
    }
    fn edge_at(
        &mut self,
        _: durable_gc::GcView,
        _: u64,
        _: u64,
        _: ReadBudget,
    ) -> Result<ScanRead> {
        unreachable!("the retained-scan fixture takes exactly one root step")
    }
}

// Metadata-only roots deliberately have no object bodies, as in the existing
// recovery_snapshot_tests fixture. Recovery validates evidence, not a new trace.
fn snapshot(
    progress: Progress,
    interleave: bool,
    algorithm: TransactionPersistentCollector,
) -> Result<(tempfile::TempDir, TransactionState, GcPageRef)> {
    let directory = tempfile::tempdir()?;
    let mut log = TxDurableLog::create_file_backed(&directory.path().join("gc"), 64)?;
    let reader = log.gc_page_reader()?;
    let mut cut = Vec::new();
    log.with_recovered_region_snapshot(&mut |recovered, _| {
        cut = RetainedObjectCut::capture(recovered, &reader)?.encode()?;
        Ok(())
    })?;
    let mut pages = persist::TxGcPageStore::new(&mut log, persist::PAGED_GC_STREAM, 7, 0, 1)?;
    let mut roots = GcRootBuilder::new(ContextTag::Roots);
    for id in CAPTURED {
        roots.push(&mut pages, id)?;
    }
    let roots = roots.finish(&mut pages)?;
    let mut frontier = GcRootBuilder::new(ContextTag::Frontier);
    frontier.write(
        &mut pages,
        &gc_manifest_encode(&[], &BTreeMap::new(), 1000, 0)?,
    )?;
    let frontier = frontier.finish(&mut pages)?;
    let mut view = GcRootBuilder::new(ContextTag::View);
    view.write(&mut pages, &cut)?;
    let view = view.finish(&mut pages)?;
    let mut gc = PagedDurableGc::begin(
        7,
        durable_gc::GcView {
            generation: 1,
            publication_cut: 7,
            birth_frontier: 1000,
        },
        0,
        &paged_runtime_context_for_mode(
            roots,
            3,
            frontier,
            view,
            interleave,
            crate::runtime::transaction::TransactionGcReclamation::Compacting,
            algorithm,
            None,
        ),
        PagedGcConfig::default(),
    )?;
    match progress {
        Progress::RetainedScan => {
            gc.slice(
                &mut Roots,
                &mut pages,
                durable_gc::SliceBudget {
                    edges: 1,
                    bytes: 8,
                    work: 1,
                },
            )?;
            assert_eq!(gc.report().root_cursor, 1);
            assert_eq!(gc.report().pending, 1);
        }
        Progress::PartialImport | Progress::Complete => {
            let count = if matches!(progress, Progress::Complete) {
                3
            } else {
                1
            };
            for &id in &CAPTURED[..count] {
                gc.import_completed_mark(&mut pages, id)?;
            }
            if matches!(progress, Progress::Complete) {
                gc.finish_completed_import(3, 3)?;
            }
        }
    }
    // Explicitly request a flush even when a one-mark import is below the
    // normal flush threshold; only the acknowledged manifest is recovered.
    let manifest = loop {
        if let Some(reference) = gc.flush_step(&mut pages, 64 * 1024)?.published {
            break reference;
        }
    };
    drop(pages);
    let mut state = TransactionState::default();
    state.durable_log = log;
    Ok((directory, state, manifest))
}

fn recover(state: &mut TransactionState, manifest: GcPageRef) -> Result<bool> {
    state.recover_paged_gc_from(
        manifest,
        &BTreeMap::new(),
        0,
        None,
        TransactionPersistentCollector::Reference,
    )
}

#[test]
fn reference_recovery_rejects_retained_scan_and_completed_interleave() -> Result<()> {
    for (progress, interleave, message) in [
        (Progress::RetainedScan, false, "retained scan cursor"),
        (
            Progress::Complete,
            true,
            "cannot recover an interleaved cycle",
        ),
    ] {
        let (_directory, mut state, manifest) = snapshot(
            progress,
            interleave,
            TransactionPersistentCollector::Reference,
        )?;
        let error = recover(&mut state, manifest).unwrap_err();
        assert!(error.to_string().contains(message), "{error:#}");
        assert!(
            state.paged_gc.is_none(),
            "rejected evidence must not install a cycle"
        );
    }
    Ok(())
}

#[test]
fn reference_recovery_accepts_partial_import_and_keeps_every_captured_root() -> Result<()> {
    let (_directory, mut state, manifest) = snapshot(
        Progress::PartialImport,
        false,
        TransactionPersistentCollector::Reference,
    )?;
    assert!(recover(&mut state, manifest)?);
    let report = state.paged_gc.as_ref().unwrap().collector.report();
    assert_eq!(report.phase, durable_gc::GcPhase::Roots);
    assert_eq!(
        (report.root_cursor, report.pending, report.discovered),
        (0, 0, 1)
    );
    assert_eq!(state.durable_gc_recovery_required_roots()?, CAPTURED);
    assert!(!state.paged_gc.as_ref().unwrap().collector.complete());
    Ok(())
}

#[test]
fn reference_recovery_rejects_other_collectors_partial_import_tags() -> Result<()> {
    for algorithm in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        let (_directory, mut state, manifest) =
            snapshot(Progress::PartialImport, false, algorithm)?;
        let error = recover(&mut state, manifest).unwrap_err();
        assert!(
            error.to_string().contains("mark format differs"),
            "{error:#}"
        );
        assert!(state.paged_gc.is_none());
    }
    Ok(())
}

impl TransactionState {
    /// Test-only durable Roots-phase checkpoint with one acknowledged import.
    pub(crate) fn reference_partial_checkpoint_for_test(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<Vec<u64>> {
        self.with_persistent_gc_admission(
            objects,
            GcAdmissionMode::Durable,
            |_, _, _, state, objects| {
                let captured = state
                    .persistent_root_ids()?
                    .iter()
                    .map(|id| id.object_index)
                    .collect::<Vec<_>>();
                ensure!(
                    !captured.is_empty(),
                    "partial Reference checkpoint requires a durable root"
                );
                state.start_paged_gc_capture(
                    objects,
                    Vec::new(),
                    false,
                    crate::runtime::transaction::TransactionGcReclamation::Compacting,
                    None,
                )?;
                let mut report = TransactionPersistentGcReport::default();
                state.advance_gc_capture(
                    objects,
                    TransactionPersistentGcConfig::default(),
                    &mut report,
                    TransactionPersistentCollector::Reference,
                )?;
                let mut cycle = state
                    .paged_gc
                    .take()
                    .context("capture did not publish a cycle")?;
                {
                    let mut pages = persist::TxGcPageStore::new(
                        &mut state.durable_log,
                        persist::PAGED_GC_STREAM,
                        cycle.collector.epoch(),
                        cycle.next_sequence,
                        cycle.next_txid,
                    )?;
                    cycle
                        .collector
                        .import_completed_mark(&mut pages, captured[0])?;
                    cycle.next_sequence = pages.next_sequence();
                    cycle.next_txid = pages.next_txid();
                }
                loop {
                    TransactionState::flush_paged_gc(
                        &mut state.durable_log,
                        &mut cycle,
                        &mut report,
                    )?;
                    if !cycle.collector.needs_flush() {
                        break;
                    }
                }
                let progress = cycle.collector.report();
                assert_eq!(progress.phase, durable_gc::GcPhase::Roots);
                assert_eq!(progress.root_cursor, 0);
                assert_eq!(progress.pending, 0);
                assert_eq!(progress.discovered, 1);
                assert_eq!(progress.buffered_work, 0);
                assert!(!cycle.collector.complete());
                state.paged_gc = Some(cycle);
                Ok(captured)
            },
        )
    }
}

#[test]
#[cfg(all(feature = "cranelift", feature = "wat", unix))]
fn reference_reopen_retraces_real_graph_after_acknowledged_partial_import() -> Result<()> {
    use crate::{
        Config, Engine, Instance, Module, Store, TransactionComponentConfig,
        TransactionStorageConfig, TransactionStorageMode,
    };
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
      (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N)))))
           (type $A (tarray (mut (tref null $N)))))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (pglobal $array (mut (tref null $A)) (tref.null $A))
      (tfunc (export "seed") (local $child (tref null $N))
        (tglobal.set $root (tstruct.new $N (i32.const 42) (tref.null $N)))
        (local.set $child (tstruct.new $N (i32.const 7) (tglobal.get $root)))
        (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get $child))
        (tglobal.set $array (tarray.new $A (tglobal.get $root) (i32.const 4))))
      (tfunc (export "value") (result i32)
        (tstruct.get $N 0 (tref.cast_read (tglobal.get $root))))
      (tfunc (export "alias") (result i32)
        (tref.eq (tglobal.get $root)
          (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 3)))))"#,
    )?;
    let directory = tempfile::tempdir()?;
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.path().join("memory"),
        log_path: directory.path().join("log"),
        mode: TransactionStorageMode::Create { log_blocks: 128 },
    });
    profile.persistent_collector = TransactionPersistentCollector::Reference;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &profile)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    let captured = {
        let (state, objects) = store.transaction_state_and_object_table_mut();
        assert_eq!(objects.persistent_object_ids()?.len(), 3);
        let captured = state.reference_partial_checkpoint_for_test(objects)?;
        assert_eq!(captured.len(), 2);
        captured
    };
    drop(store);

    if let TransactionStorageConfig::FileBacked { mode, .. } = &mut profile.storage {
        *mode = TransactionStorageMode::Open;
    }
    let mut reopened = Store::new(&engine, ());
    reopened.configure_transaction_components(&module, &profile)?;
    assert_eq!(
        reopened
            .transaction_state_mut()
            .durable_gc_recovery_required_roots()?,
        captured
    );
    let report = reopened.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(report.complete && report.transactions_allowed);
    assert_eq!(
        report.marked_objects, 3,
        "one imported identity is not a complete trace"
    );
    let instance = Instance::new(&mut reopened, &module, &[])?;
    for (name, expected) in [("value", 42), ("alias", 1)] {
        let read = instance.get_typed_func::<(), i32>(&mut reopened, name)?;
        assert_eq!(read.call(&mut reopened, ())?, expected);
    }
    Ok(())
}
