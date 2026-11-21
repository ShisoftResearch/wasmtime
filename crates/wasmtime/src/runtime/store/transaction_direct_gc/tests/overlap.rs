//! Relocation of the whole retained E while exclusive marking is unfinished.
use super::*;
use crate::runtime::transaction::durable_gc::paged::{PagedDurableGc, PagedGcConfig};
use crate::runtime::transaction::durable_gc::{GcPhase, GcView};

mod member_source;

const EXTRA_NODES: usize = 16;
const OVERLAP_CHILD: &str =
    "runtime::store::transaction_direct_gc::tests::overlap::moving_offset_gc_overlap_crash_child";
const OVERLAP_DIRECTORY: &str = "WASMTIME_DIRECT_MOVE_OVERLAP_DIRECTORY";
const OVERLAP_MODE: &str = "WASMTIME_DIRECT_MOVE_OVERLAP_MODE";

fn overlap_graph() -> String {
    let old = "(tarray.new_fixed $A 3\n      (local.get $r) (local.get $c) (local.get $c))";
    assert!(GRAPH.contains(old));
    let mut array = format!(
        "(tarray.new_fixed $A {} (local.get $r) (local.get $c) (local.get $c)",
        3 + EXTRA_NODES,
    );
    for index in 0..EXTRA_NODES {
        array.push_str(&format!(
            " (tstruct.new $N (i32.const {}) (tref.null $N) (tref.null $N))",
            1000 + index,
        ));
    }
    array.push(')');
    GRAPH.replacen(old, &array, 1)
}

fn overlap_store(directory: &Path, create: bool) -> Result<(Store<()>, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, overlap_graph())?;
    let mut store = Store::new(&engine, ());
    let (memory, log) = paths(directory);
    let collector = super::fixture_collector();
    if create {
        store.create_transaction_storage_with_collector(&module, &memory, &log, 256, collector)?;
    } else {
        store.open_transaction_storage_with_collector(&module, &memory, &log, collector)?;
    }
    Ok((store, module))
}

fn overlap_fixture(directory: &Path) -> Result<(Store<()>, Instance)> {
    let (mut store, module) = overlap_store(directory, true)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    call_void(&mut store, &instance, "seed")?;
    assert_eq!(facts(&mut store)?.objects.len(), 4 + EXTRA_NODES);
    Ok((store, instance))
}

fn overlap_read(store: &mut Store<()>, instance: &Instance) -> Result<()> {
    let values = instance
        .get_typed_func::<(), (i32, i32, i32, i32, i32)>(&mut *store, "read")?
        .call(store, ())?;
    assert_eq!(values, (10, 20, 1, (3 + EXTRA_NODES) as i32, 20));
    Ok(())
}

fn increments() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        slice_bytes: 56,
        slice_work: 1,
        slices_per_batch: 1,
        metadata_work: 1,
        max_slices: Some(1),
        ..Default::default()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Trace {
    epoch: u64,
    view: GcView,
    phase: GcPhase,
    root_cursor: u64,
    discovered: u64,
    pending: u64,
    work: u64,
    cursors: BTreeMap<u64, Option<u64>>,
}

impl Trace {
    // Checkpoint sequence, addresses, and context page references deliberately
    // do not participate: relocation may publish a fresh acknowledged manifest.
    fn logical_json(&self) -> serde_json::Value {
        serde_json::json!({
            "epoch": self.epoch,
            "view": [self.view.generation, self.view.publication_cut, self.view.birth_frontier],
            "phase": format!("{:?}", self.phase),
            "root_cursor": self.root_cursor,
            "discovered": self.discovered,
            "pending": self.pending,
            "work": self.work,
            "cursors": self.cursors.iter().collect::<Vec<_>>(),
        })
    }
}

fn checkpoint(store: &mut Store<()>) -> Result<Option<Trace>> {
    let objects = facts(store)?.objects;
    let context = store.as_context_mut();
    let log = context.0.transaction_state().durable_gc_log_for_test();
    let mut reader = log.gc_page_reader()?;
    let mut result = None;
    let supported = log.with_recovered_region_snapshot(&mut |recovered, _| {
        if let Some(reference) = recovered.gc_manifest {
            let collector =
                PagedDurableGc::recover_ref(&mut reader, reference, PagedGcConfig::default())?;
            let report = collector.report();
            let mut cursors = BTreeMap::new();
            for &id in objects.keys() {
                cursors.insert(id, collector.pending_cursor_for_test(&mut reader, id)?);
            }
            result = Some(Trace {
                epoch: report.epoch,
                view: collector.view(),
                phase: report.phase,
                root_cursor: report.root_cursor,
                discovered: report.discovered,
                pending: report.pending,
                work: report.work,
                cursors,
            });
        }
        Ok(())
    })?;
    ensure!(supported, "overlap fixture lacks native storage");
    Ok(result)
}

fn source_cache(store: &mut Store<()>) -> Result<(usize, usize)> {
    let usage = store
        .as_context_mut()
        .0
        .transaction_state()
        .retained_gc_metadata_usage();
    let e = usage.e.context("actual retained E view is missing")?;
    Ok((e.prepared_entries, e.preparing_entries))
}

fn start_partial_source(store: &mut Store<()>) -> Result<Trace> {
    for _ in 0..20_000 {
        let report = store.transaction_persistent_gc(increments())?;
        ensure!(
            !report.complete && !report.transactions_allowed,
            "exclusive trace completed or admitted applications before qualification point"
        );
        let committed = store
            .as_context_mut()
            .0
            .transaction_state()
            .committed_gc_progress_for_test();
        if !matches!(committed, Some((GcPhase::Marking, _, _))) {
            continue;
        }
        let Some(trace) = checkpoint(store)? else {
            continue;
        };
        let (prepared, preparing) = source_cache(store)?;
        if trace.phase == GcPhase::Marking
            && trace.discovered < (4 + EXTRA_NODES) as u64
            && prepared > 0
            && preparing > 0
            && (report.source_preparation_work > 0 || report.source_preparation_bytes > 0)
        {
            // A real source CRC/header preparation is interrupted, rather than
            // merely stopping during retained-E inventory capture.
            return Ok(trace);
        }
    }
    bail!("never reached actual marking with unmarked E objects and partial source preparation")
}

fn advance_pending_cursor(store: &mut Store<()>, before: &Trace) -> Result<Trace> {
    for _ in 0..20_000 {
        let report = store.transaction_persistent_gc(increments())?;
        ensure!(
            !report.complete && !report.transactions_allowed,
            "exclusive trace finished before a second overlapping relocation"
        );
        let Some(trace) = checkpoint(store)? else {
            continue;
        };
        if report.durable_batches > 0
            && trace.phase == GcPhase::Marking
            && trace.work > before.work
            && trace
                .cursors
                .values()
                .any(|cursor| cursor.is_some_and(|cursor| cursor > 0))
        {
            assert_eq!(trace.epoch, before.epoch);
            assert_eq!(trace.view, before.view);
            return Ok(trace);
        }
    }
    bail!("marking did not durably advance a pending object's cursor")
}

fn assert_e_moved(before: &Facts, after: &Facts) {
    assert_eq!(
        before.logical_json(),
        after.logical_json(),
        "overlapping relocation changed logical application facts"
    );
    assert_eq!(before.objects.len(), 4 + EXTRA_NODES);
    for (&id, &location) in &before.locations {
        assert_ne!(
            after.locations.get(&id),
            Some(&location),
            "E object {id} was omitted from relocation, possibly because it was unmarked"
        );
    }
}

fn relocate_checked(store: &mut Store<()>, before: &Trace) -> Result<Trace> {
    let facts_before = facts(store)?;
    let report = store.transaction_persistent_gc_relocate()?;
    assert!(!report.complete && !report.transactions_allowed);
    assert_eq!(
        report.epoch, before.epoch,
        "report lost the original tracing epoch"
    );
    assert!(report.copied_objects >= (4 + EXTRA_NODES) as u64);
    assert!(report.copied_bytes > 0);
    assert_e_moved(&facts_before, &facts(store)?);
    let after = checkpoint(store)?.context("relocation lost the durable trace checkpoint")?;
    // Work budgets force a checkpoint after each logical step. Source-only
    // preparation does not dirty marks, so this is an acknowledged frontier.
    assert_eq!(
        &after, before,
        "relocation reset marks, original view, or pending scan cursors"
    );
    assert_eq!(
        source_cache(store)?,
        (0, 0),
        "old-source preparation cache survived rebinding"
    );
    Ok(after)
}

fn application_blocked(store: &mut Store<()>, instance: &Instance) -> Result<()> {
    let before = facts(store)?;
    assert!(
        mutate(store, instance, 999).is_err(),
        "application transactions reopened before E marking completed"
    );
    assert_eq!(
        facts(store)?,
        before,
        "rejected application changed committed storage"
    );
    Ok(())
}

fn finish_trace(store: &mut Store<()>) -> Result<()> {
    let before = facts(store)?;
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(
        report.complete && report.transactions_allowed,
        "resumed exclusive trace did not finish"
    );
    assert_eq!(facts(store)?.logical_json(), before.logical_json());
    Ok(())
}

#[test]
fn moving_offset_gc_overlap_moves_unmarked_e_twice_and_recovers_unfinished_trace() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let second;
    {
        let (mut store, instance) = overlap_fixture(directory.path())?;
        let first = start_partial_source(&mut store)?;
        assert!(first.discovered < (4 + EXTRA_NODES) as u64);
        let moved = relocate_checked(&mut store, &first)?;
        application_blocked(&mut store, &instance)?;
        let advanced = advance_pending_cursor(&mut store, &moved)?;
        assert!(source_cache(&mut store)?.0 > 0);
        second = relocate_checked(&mut store, &advanced)?;
        assert!(second.work > first.work);
        application_blocked(&mut store, &instance)?;
    }
    {
        let (mut store, module) = overlap_store(directory.path(), false)?;
        assert_eq!(
            checkpoint(&mut store)?.context("cold open lost E checkpoint")?,
            second
        );
        // Relocate directly from cold-reconstructed E before any application
        // instance or completion step can populate its live source mappings.
        let third = relocate_checked(&mut store, &second)?;
        assert_eq!(third, second);
        assert!(
            Instance::new(&mut store, &module, &[]).is_err(),
            "unfinished E admitted a fresh application instance"
        );
        finish_trace(&mut store)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        overlap_read(&mut store, &instance)?;
    }
    let (mut store, module) = overlap_store(directory.path(), false)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    overlap_read(&mut store, &instance)
}

fn image_digest(directory: &Path) -> Result<[u8; 32]> {
    use sha2::Digest;
    use std::io::Read;
    let mut digest = sha2::Sha256::new();
    let (_, log) = paths(directory);
    let mut scratch = [0u8; 64 * 1024];
    // The fixture has no tmemory, so only the object-log file is allocated.
    for path in [log] {
        let mut file = std::fs::File::open(path)?;
        loop {
            let len = file.read(&mut scratch)?;
            if len == 0 {
                break;
            }
            digest.update(&scratch[..len]);
        }
    }
    Ok(digest.finalize().into())
}

#[test]
fn moving_offset_gc_overlap_rejects_missing_e_and_active_transaction_before_writes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = overlap_fixture(directory.path())?;
    for active in [false, true] {
        if active {
            store.as_context_mut().0.transaction_state_mut().begin()?;
        }
        let before = facts(&mut store)?;
        let digest = image_digest(directory.path())?;
        assert!(
            store.transaction_persistent_gc_relocate().is_err(),
            "relocation accepted missing E or an active transaction"
        );
        assert_eq!(facts(&mut store)?, before);
        assert_eq!(
            image_digest(directory.path())?,
            digest,
            "rejected relocation wrote a native file"
        );
        if active {
            store.as_context_mut().0.transaction_state_mut().abort()?;
        }
    }
    overlap_read(&mut store, &instance)
}

fn overlap_child(directory: &Path, mode: &str, cut: Option<&str>) -> Result<Output> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            OVERLAP_CHILD,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(OVERLAP_DIRECTORY, directory)
        .env(OVERLAP_MODE, mode)
        .env_remove(CRASH_ENV);
    if let Some(cut) = cut {
        command.env(CRASH_ENV, cut);
    }
    Ok(command.output()?)
}

#[test]
#[ignore = "subprocess entry for active-E relocation crash boundaries"]
fn moving_offset_gc_overlap_crash_child() -> Result<()> {
    let directory =
        PathBuf::from(std::env::var_os(OVERLAP_DIRECTORY).context("missing overlap directory")?);
    let mode = std::env::var(OVERLAP_MODE)?;
    let mut store;
    let _module_guard;
    let before;
    if mode == "second" {
        let (reopened, module) = overlap_store(&directory, false)?;
        store = reopened;
        _module_guard = Some(module);
        // Rehydrate the unfinished cycle before requesting another relocation.
        for _ in 0..20_000 {
            let report = store.transaction_persistent_gc(increments())?;
            ensure!(
                !report.complete,
                "cold continuation finished E before its second move"
            );
            if matches!(
                store
                    .as_context_mut()
                    .0
                    .transaction_state()
                    .committed_gc_progress_for_test(),
                Some((GcPhase::Marking, _, _))
            ) {
                break;
            }
        }
        before = checkpoint(&mut store)?.context("missing carried E checkpoint")?;
    } else {
        (store, _) = overlap_fixture(&directory)?;
        _module_guard = None;
        before = start_partial_source(&mut store)?;
    }
    if mode == "prepare-second" {
        let moved = relocate_checked(&mut store, &before)?;
        let advanced = advance_pending_cursor(&mut store, &moved)?;
        std::fs::write(
            directory.join("after-first-trace.json"),
            serde_json::to_vec(&advanced.logical_json())?,
        )?;
        return Ok(());
    }
    assert!(matches!(mode.as_str(), "first" | "second"));
    std::fs::write(
        directory.join("before-overlap.json"),
        serde_json::to_vec(&serde_json::json!({
            "facts": facts(&mut store)?.logical_json(),
            "locations": facts(&mut store)?.locations.iter().collect::<Vec<_>>(),
            "trace": before.logical_json(),
        }))?,
    )?;
    store.transaction_persistent_gc_relocate()?;
    bail!("active-E moving coordinator did not terminate at its requested crash cut")
}

fn assert_trace_not_rewound(before: &serde_json::Value, after: &Trace) {
    let current = after.logical_json();
    assert_eq!(current["epoch"], before["epoch"]);
    assert_eq!(
        current["view"], before["view"],
        "recovery substituted a later application cut"
    );
    assert_eq!(after.phase, GcPhase::Marking);
    for name in ["work", "root_cursor", "discovered"] {
        assert!(
            current[name].as_u64().unwrap() >= before[name].as_u64().unwrap(),
            "durable trace {name} was rewound"
        );
    }
    for item in before["cursors"].as_array().unwrap() {
        let id = item[0].as_u64().unwrap();
        if let Some(cursor) = item[1].as_u64()
            && let Some(Some(after)) = after.cursors.get(&id)
        {
            assert!(*after >= cursor, "pending cursor for {id} was reset");
        }
    }
}

#[test]
fn moving_offset_gc_overlap_crash_matrix_preserves_e_and_latest_checkpoint() -> Result<()> {
    for mode in ["first", "second"] {
        for cut in CUTS {
            let directory = tempfile::tempdir()?;
            if mode == "second" {
                child_succeeded(&overlap_child(directory.path(), "prepare-second", None)?);
            }
            let output = overlap_child(directory.path(), mode, Some(cut))?;
            assert_eq!(
                output.status.code(),
                Some(77),
                "active E {mode}/{cut}:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let before: serde_json::Value = serde_json::from_slice(&std::fs::read(
                directory.path().join("before-overlap.json"),
            )?)?;
            {
                let (mut store, module) = overlap_store(directory.path(), false)?;
                let recovered = facts(&mut store)?;
                assert_eq!(recovered.logical_json(), before["facts"]);
                let trace = checkpoint(&mut store)?.context("crash recovery lost unfinished E")?;
                assert_trace_not_rewound(&before["trace"], &trace);
                for item in before["locations"].as_array().unwrap() {
                    let id = item[0].as_u64().unwrap();
                    let old = item[1].as_u64().unwrap() as usize;
                    if cut == "before-seal" {
                        assert_eq!(
                            recovered.locations[&id], old,
                            "unsealed copy changed a selected E source"
                        );
                    } else {
                        assert_ne!(
                            recovered.locations[&id], old,
                            "acknowledged move did not replace E object {id}"
                        );
                    }
                }
                if mode == "second" {
                    let first: serde_json::Value = serde_json::from_slice(&std::fs::read(
                        directory.path().join("after-first-trace.json"),
                    )?)?;
                    assert_trace_not_rewound(&first, &trace);
                }
                finish_trace(&mut store)?;
                let instance = Instance::new(&mut store, &module, &[])?;
                overlap_read(&mut store, &instance)?;
            }
            let (mut store, module) = overlap_store(directory.path(), false)?;
            let instance = Instance::new(&mut store, &module, &[])?;
            overlap_read(&mut store, &instance)?;
        }
    }
    Ok(())
}
