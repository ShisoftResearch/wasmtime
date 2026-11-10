//! Actual sustained fixed-live-set qualification. Bounds apply only to this
//! declared finite run; the two-region setup uses private backend construction.
use super::*;
use crate::AsContextMut;
use crate::runtime::transaction::durable_gc_measurement_tests::allocation_profile;
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::transaction::{
    ObjectId, TransactionConfig, TransactionRegionRuntime, TxDurableLog,
};
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

mod verifier;
pub(super) use verifier::{stress_graph, verify_stress};

fn backend(
    runtime: &TransactionRegionRuntime,
    paths: &[std::path::PathBuf],
    create: bool,
    blocks: u32,
    selected: usize,
) -> Result<TxDurableLog> {
    let owner = runtime.storage_execution_owner()?;
    let natives = paths
        .iter()
        .map(|path| {
            if create {
                FileBackedMemoryBlockRegion::create_for_execution_owner(path, blocks, owner.clone())
            } else {
                FileBackedMemoryBlockRegion::open_with_execution_owner(path, Some(owner.clone()))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let mut backend =
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(natives)?;
    backend.select_region_for_test(selected)?;
    let mut log = TxDurableLog::with_backend(backend);
    log.restore_control_writer_authority()?;
    log.bootstrap_publication_allocator(runtime)?;
    Ok(log)
}
pub(in crate::runtime::transaction) fn route(
    store: &mut Store<()>,
    paths: &[std::path::PathBuf],
    blocks: u32,
    selected: usize,
) -> Result<()> {
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .context("stress Store lacks runtime")?
        .clone();
    let log = backend(&runtime, paths, false, blocks, selected)
        .with_context(|| format!("stress route open/restore/bootstrap region {selected}"))?;
    store
        .transaction_state_mut()
        .install_durable_log(log)
        .with_context(|| format!("stress route install region {selected}"))
}

/// Private backend fixture for a fresh, otherwise unexposed Store. Uses the
/// production metadata scan, strict root-driven body materialization, layouts,
/// allocation/version floors and exact global bindings before instantiation.
pub(in crate::runtime::transaction) fn multi_store(
    engine: &Engine,
    module: &Module,
    paths: &[std::path::PathBuf],
    create: bool,
    blocks: u32,
) -> Result<Store<()>> {
    // Apply the same exact-module checks and on-disk manifest as public single
    // region storage. Only backend construction/recovery below is private: the
    // real checked namespace binds roots during Instance::new and public GC
    // gathers host/guest roots and obtains its normal Runtime admission.
    let mut checked = crate::runtime::transaction::reopen::CheckedModule::new(
        engine,
        module,
        Default::default(),
    )?;
    if create {
        checked.create_manifest(&paths[0])?;
    } else {
        checked.verify_manifest(&paths[0])?;
    }
    let runtime = TransactionRegionRuntime::default();
    let mut store = Store::new(engine, ());
    store.transaction_attach_region_runtime_for_test(
        runtime.clone(),
        TransactionConfig::default(),
    )?;
    let log = backend(&runtime, paths, create, blocks, 0)?;
    store.transaction_state_mut().install_durable_log(log)?;
    if !create {
        let recovered = store
            .transaction_state()
            .durable_log
            .recover_region_snapshot()?
            .context("stress recovery snapshot missing")?;
        store.transaction_state_mut().gc_epoch_floor =
            recovered.selected_control().map_or(0, |selected| {
                selected
                    .floors()
                    .map(|floor| floor.next_gc_epoch)
                    .max()
                    .unwrap_or(0)
            });
        store.transaction_state_mut().prepare_durable_gc_recovery(
            &recovered,
            checked.collector == crate::TransactionPersistentCollector::ParallelSnapshot,
        )?;
        let required = store
            .transaction_state_mut()
            .durable_gc_recovery_required_roots()?;
        let winners = recovered.materialize_reachable_objects_with_roots(&required)?;
        let source = recovered
            .cloned_mapped_region_source()
            .context("stress recovery mapping missing")?;
        let (frontier, versions) = recovered.committed_object_floors()?;
        runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        runtime.install_recovered_persistent_object_directory_entries(&winners, source.clone())?;
        runtime.observe_persistent_object_allocation_frontier(frontier)?;
        runtime.observe_recovered_object_versions(
            versions
                .iter()
                .map(|(&object_index, &version)| (ObjectId { object_index }, version)),
        )?;
        {
            let objects = store.transaction_object_table_mut();
            objects.rebuild_from_mapped_recovered_object_winners(
                &recovered.type_layouts,
                &winners,
                source,
            )?;
            objects.observe_object_allocation_frontier(frontier)?;
            objects.next_record_version = objects
                .next_record_version
                .max(versions.values().copied().max().unwrap_or(0));
            objects.set_shared_region_runtime(Some(runtime.clone()));
        }
        let roots = recovered
            .root_object_ids
            .iter()
            .map(|&object_index| ObjectId { object_index })
            .collect::<Vec<_>>();
        let root_versions = recovered
            .root_winners
            .iter()
            .map(|winner| (winner.logical_id, winner.version))
            .collect::<Vec<_>>();
        store
            .transaction_state_mut()
            .install_recovered_persistent_root_state(roots, root_versions)?;
        store
            .transaction_state_mut()
            .install_recovered_global_bindings(recovered.committed_global_root_bindings()?)?;
    }
    checked.ready = true;
    store.as_context_mut().0.transaction_checked_module = Some(checked);
    Ok(store)
}

#[derive(Default)]
pub(super) struct Generations {
    seen: BTreeMap<(u64, u64, u32, u32), u32>,
    reused: BTreeSet<(u64, u64, u32, u32)>,
    advances: u64,
}
impl Generations {
    pub(super) fn observe(&mut self, store: &Store<()>) -> Result<Value> {
        let reader = store.transaction_state().durable_log.gc_page_reader()?;
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                let inc = view.storage_incarnation()?;
                for block in 0..view.num_blocks() {
                    let block = u32::try_from(block)?;
                    let generation = view.block_meta(block)?.generation;
                    let key = (inc.high, inc.low, region, block);
                    if let Some(old) = self.seen.insert(key, generation) {
                        ensure!(generation >= old, "durable generation regressed/wrapped");
                        if generation > old {
                            self.reused.insert(key);
                            self.advances = self
                                .advances
                                .checked_add(u64::from(generation - old))
                                .context("generation advance count overflow")?;
                        }
                    }
                }
                Ok(())
            })?;
        }
        Ok(
            json!({"observed_generation_advances": self.advances, "distinct_reused_block_keys": self.reused.len(),
            "observer_tracked_block_keys": self.seen.len(),
            "scope": "same durable incarnation/region/block across observations; generation advances, not inferred file growth or device writes"}),
        )
    }
}
pub(super) fn bounds(
    sample: &Value,
    population: usize,
    regions: usize,
    blocks: u32,
    require_two: bool,
) -> Result<()> {
    let total_blocks = u64::from(blocks)
        .checked_mul(regions as u64)
        .context("stress capacity overflow")?;
    ensure!(
        sample["totals"]["total_blocks"].as_u64() == Some(total_blocks),
        "backing grew beyond declared fixed mapped capacity"
    );
    ensure!(
        sample["runtime_current"]["records"].as_u64() == Some(population as u64),
        "fixed live record population changed"
    );
    ensure!(
        sample["runtime_current"]["max_encoded_record_bytes"]
            .as_u64()
            .is_some_and(|n| n > 65536),
        "fixture did not exercise an actual >64KiB persistent record"
    );
    ensure!(
        sample["store_objects"]["resident_object_table_live_count"].as_u64()
            == Some(population as u64),
        "Store live population changed"
    );
    ensure!(
        sample["store_objects"]["object_table_actual_metadata_entries"]
            .as_u64()
            .is_some_and(|n| n <= (2 * population + 8) as u64),
        "actual sparse table entries exceeded declared transient bound"
    );
    ensure!(
        sample["store_objects"]["heap_usage"]["record_cells"]
            .as_u64()
            .is_some_and(|n| n <= (8 * population + 64) as u64),
        "heap cell pool exceeded declared fixed-population bound"
    );
    ensure!(
        sample["runtime_current"]["distinct_backing_chunks"]
            .as_u64()
            .is_some_and(|n| n <= population as u64),
        "current records use too many distinct extents"
    );
    if require_two {
        ensure!(
            sample["runtime_current"]["regions_with_current_records"] == json!([0, 1]),
            "two-region fixture did not preserve actual current sources in both slots"
        );
    }
    Ok(())
}

#[test]
#[ignore = "opt-in sustained physical reuse measurement; parent controls the test build"]
fn durable_gc_physical_stress() -> Result<()> {
    let profile = allocation_profile::Run::begin_from_env()?;
    let settings = Settings::read_with_defaults("4,8", "40")?;
    ensure!(
        settings
            .sizes
            .iter()
            .all(|n| [4, 8, 32, 128, 512].contains(n)),
        "stress SIZES must select populations 4,8,32,128,512"
    );
    let length: usize = setting("STRESS_ARRAY_LENGTH", "4096")?;
    ensure!(
        length >= 4096
            && length <= i32::MAX as usize
            && settings.sizes.iter().all(|&n| length >= n - 1),
        "stress array length must cover population minus one and exercise >64KiB records"
    );
    let requested: String = setting("STRESS_BACKENDS", "file,multi")?;
    let backends = requested.split(',').collect::<Vec<_>>();
    ensure!(
        !backends.is_empty()
            && backends.iter().all(|name| ["file", "multi"].contains(name))
            && backends
                .iter()
                .enumerate()
                .all(|(i, name)| !backends[..i].contains(name)),
        "STRESS_BACKENDS must contain file and/or multi without duplicates"
    );
    let ledger_path =
        std::env::var_os(format!("{PREFIX}LEDGER")).context("stress needs a new LEDGER path")?;
    let mut ledger = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(ledger_path)?;
    emit(
        &mut ledger,
        json!({"record": "run", "format": "transaction-gc-physical-stress-v1", "settings": settings.json(),
        "allocation_profile": profile.configuration(),
        "mutation_schedule": {"populations_4_8": "all indices 2..population-1, existing RNG schedule", "populations_32_128_512": "four rotating indices from 2..population-1 per round; one transaction per node, each rewrites the root array", "permanent_anchor_indices": [0, 1]},
        "backends": backends, "array_length": length, "actual_fixed_live_populations": settings.sizes,
        "source_commit_at_execution": git(&["rev-parse", "HEAD"]), "source_status_at_execution": git(&["status", "--porcelain=v1"]),
        "test_binary": std::env::current_exe()?.to_string_lossy(), "compiled_relevant_features": features(),
        "provenance": std::env::var(format!("{PREFIX}PROVENANCE")).ok(),
        "build_environment": {"CARGO_NET_OFFLINE": std::env::var("CARGO_NET_OFFLINE").ok(), "CARGO_BUILD_JOBS": std::env::var("CARGO_BUILD_JOBS").ok(), "CARGO_TARGET_DIR": std::env::var("CARGO_TARGET_DIR").ok()},
        "declared_bounds": {"mapped_blocks_per_region": settings.log_blocks, "table_metadata_entries": "2 * population + 8", "record_cells": "8 * population + 64", "current_chunks": "population"},
        "scope": "finite sustained workload, no extrapolated storage/RAM bound; generation observer and physical snapshots add scenario overhead; process RSS/HWM includes observer/guest/recovery and prior rounds; no component RSS/device traffic claim"}),
    )?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, stress_graph()?)?;
    for backend_name in backends {
        for &population in &settings.sizes {
            let scenario_start = Instant::now();
            let directory = match std::env::var_os(format!("{PREFIX}STORAGE_DIR")) {
                Some(path) => tempfile::tempdir_in(path)?,
                None => tempfile::tempdir()?,
            };
            let memory_path = directory.path().join("memory");
            let paths = if backend_name == "multi" {
                vec![directory.path().join("zero"), directory.path().join("one")]
            } else {
                vec![directory.path().join("log")]
            };
            let io_guard = io_measurement::begin();
            let io_before = io_snapshot(&io_measurement::snapshot());
            let mut store = if backend_name == "multi" {
                multi_store(&engine, &module, &paths, true, settings.log_blocks)?
            } else {
                let mut store = Store::new(&engine, ());
                store.create_transaction_storage(
                    &module,
                    &memory_path,
                    &paths[0],
                    settings.log_blocks,
                )?;
                store
            };
            let mut instance = Instance::new(&mut store, &module, &[])?;
            let nodes = population - 1;
            let mut expected = (0..nodes)
                .map(|i| Some(settings.seed as i32 ^ i as i32))
                .collect::<Vec<_>>();
            instance
                .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
                .call(
                    &mut store,
                    (nodes as i32, length as i32, settings.seed as i32),
                )?;
            if backend_name == "multi" {
                route(&mut store, &paths, settings.log_blocks, 1)?;
                instance
                    .get_typed_func::<(i32, i32), ()>(&mut store, "replace")?
                    .call(&mut store, (1, expected[1].unwrap()))?;
                route(&mut store, &paths, settings.log_blocks, 0)?;
            }
            let mut generations = Generations::default();
            generations.observe(&store)?;
            let setup_gc = collect(&mut store, &settings, directory.path())?;
            verify_stress(&mut store, &instance, &expected, length)?;
            let setup_physical = snapshot(&store)?;
            bounds(
                &setup_physical,
                population,
                paths.len(),
                settings.log_blocks,
                backend_name == "multi",
            )?;
            emit(
                &mut ledger,
                json!({"record": "setup", "backend": backend_name, "population": population, "gc": setup_gc,
                "physical": setup_physical, "generation_reuse": generations.observe(&store)?}),
            )?;
            let mut rng = settings.seed ^ population as u64;
            for round in 0..settings.rounds {
                let round_start = Instant::now();
                if backend_name == "multi" {
                    route(&mut store, &paths, settings.log_blocks, round % 2).with_context(
                        || {
                            format!(
                                "stress {backend_name} population {population} round {round} route"
                            )
                        },
                    )?;
                }
                let mutation_count = if population <= 8 { nodes - 2 } else { 4 };
                for offset in 0..mutation_count {
                    // Keep the original small workload and RNG sequence. Large
                    // populations rotate four changes through the mutable tail;
                    // traversal and reopen still check every array slot.
                    let i = if population <= 8 {
                        2 + offset
                    } else {
                        2 + (round % (nodes - 2) * mutation_count + offset) % (nodes - 2)
                    };
                    let value = random(&mut rng) as i32;
                    instance
                        .get_typed_func::<(i32, i32), ()>(&mut store, "replace")?
                        .call(&mut store, (i as i32, value))
                        .with_context(|| format!("stress {backend_name} population {population} round {round} replace index {i}"))?;
                    expected[i] = Some(value);
                }
                let before_checks = verify_stress(&mut store, &instance, &expected, length)
                    .with_context(|| format!("stress {backend_name} population {population} round {round} validate before GC"))?;
                let measurement =
                    collect(&mut store, &settings, directory.path()).with_context(|| {
                        format!("stress {backend_name} population {population} round {round} GC")
                    })?;
                let after_checks = verify_stress(&mut store, &instance, &expected, length)
                    .with_context(|| format!("stress {backend_name} population {population} round {round} validate after GC"))?;
                let after_gc = snapshot(&store)?;
                bounds(
                    &after_gc,
                    population,
                    paths.len(),
                    settings.log_blocks,
                    backend_name == "multi",
                )?;
                let reuse = generations.observe(&store)?;
                drop(store);
                let reopen = Instant::now();
                let recovery_profile = allocation_profile::recovery_phase()?;
                store = if backend_name == "multi" {
                    multi_store(&engine, &module, &paths, false, settings.log_blocks)
                } else {
                    let mut store = Store::new(&engine, ());
                    store
                        .open_transaction_storage(&module, &memory_path, &paths[0])
                        .map(|()| store)
                }
                .with_context(|| {
                    format!("stress {backend_name} population {population} round {round} reopen")
                })?;
                drop(recovery_profile);
                let reopen_ns = nanos(reopen)?;
                let recovery_allocations = allocation_profile::snapshot()?;
                instance = Instance::new(&mut store, &module, &[])?;
                let reopen_checks = verify_stress(&mut store, &instance, &expected, length)
                    .with_context(|| format!("stress {backend_name} population {population} round {round} validate after reopen"))?;
                let after_reopen = snapshot(&store)?;
                bounds(
                    &after_reopen,
                    population,
                    paths.len(),
                    settings.log_blocks,
                    backend_name == "multi",
                )?;
                generations.observe(&store)?;
                emit(
                    &mut ledger,
                    json!({"record": "measurement", "backend": backend_name, "population": population, "round": round,
                    "mutations": {"nodes_updated": mutation_count, "guest_transactions": mutation_count, "array_mutating_transactions": mutation_count},
                    "allocation_profile_after_reopen": recovery_allocations,
                    "gc": measurement, "physical_after_gc": after_gc, "physical_after_reopen": after_reopen,
                    "generation_reuse": reuse, "validation_counts": {"before_gc": before_checks, "after_gc": after_checks, "after_reopen": reopen_checks},
                    "reopen_elapsed_ns": reopen_ns, "round_elapsed_ns": nanos(round_start)?, "process_memory": process_memory(),
                    "semantic_checks": {"all_values": true, "self_identity": true, "root_aliases": true, "reopen": true,
                        "fixed_population": true, "both_actual_source_regions": backend_name == "multi"}}),
                )?;
            }
            let reuse = generations.observe(&store)?;
            if settings.rounds >= 40 {
                ensure!(
                    generations.advances > 0 && !generations.reused.is_empty(),
                    "sustained run observed no physical generation reuse"
                );
            }
            drop(store);
            let io_after = io_snapshot(&io_measurement::snapshot());
            drop(io_guard);
            emit(
                &mut ledger,
                json!({"record": "scenario_complete", "backend": backend_name, "population": population,
                "rounds": settings.rounds, "qualification": settings.rounds >= 40, "generation_reuse": reuse,
                "scenario_elapsed_ns": nanos(scenario_start)?, "storage": storage(directory.path())?,
                "application_io": io_delta(&io_before, &io_after)?, "process_memory": process_memory()}),
            )?;
        }
    }
    let (allocation_profile, profile_valid) = profile.finish()?;
    emit(
        &mut ledger,
        json!({"record": "complete", "format": "transaction-gc-physical-stress-v1", "allocation_profile": allocation_profile}),
    )?;
    ensure!(
        profile_valid,
        "allocation profile INVALID; see final ledger"
    );
    Ok(())
}
