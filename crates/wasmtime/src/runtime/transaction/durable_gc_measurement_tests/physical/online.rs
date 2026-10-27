//! One Store/Instance per population, with one final cold reopen.
use super::stress::{Generations, bounds, stress_graph, verify_stress};
use super::*;
use crate::runtime::transaction::durable_gc_measurement_tests::allocation_profile;

#[test]
#[ignore = "opt-in long-lived single-file workload; parent controls the test build"]
fn durable_gc_physical_online() -> Result<()> {
    let profile = allocation_profile::Run::begin_from_env()?;
    let settings = Settings::read_with_defaults("32,128", "40")?;
    ensure!(
        settings.sizes.iter().all(|n| [32, 128].contains(n)),
        "online SIZES must select 32 and/or 128"
    );
    let length: usize = setting("STRESS_ARRAY_LENGTH", "4096")?;
    ensure!(
        length >= 4096
            && length <= i32::MAX as usize
            && settings.sizes.iter().all(|&n| length >= n - 1),
        "invalid online array length"
    );
    let mut ledger = OpenOptions::new().write(true).create_new(true).open(
        std::env::var_os(format!("{PREFIX}LEDGER")).context("online needs a new LEDGER path")?,
    )?;
    emit(
        &mut ledger,
        json!({"record": "run", "format": "transaction-gc-online-v1",
        "settings": settings.json(), "backend": "file", "array_length": length,
        "allocation_profile": profile.configuration(), "compiled_relevant_features": features(),
        "source_commit_at_execution": git(&["rev-parse", "HEAD"]),
        "source_status_at_execution": git(&["status", "--porcelain=v1"]),
        "test_binary": std::env::current_exe()?.to_string_lossy(),
        "mutation_schedule": "four rotating nodes per round; one transaction/root-array rewrite per node; indices 0 and 1 remain anchors",
        "lifetime": "one Store and Instance through all update/GC rounds; one cold reopen after the loop per population",
        "scope": "finite constant-live workload; existing stress cell/table formulas only, no new RAM cap; allocation samples follow serialization/drop of GC reports and precede post-GC validation/physical observers; origins are process-wide requested bytes, not pure GC workspace/RSS"}),
    )?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, stress_graph()?)?;
    for &population in &settings.sizes {
        let directory = match std::env::var_os(format!("{PREFIX}STORAGE_DIR")) {
            Some(path) => tempfile::tempdir_in(path)?,
            None => tempfile::tempdir()?,
        };
        let memory = directory.path().join("memory");
        let log = directory.path().join("log");
        let io_guard = io_measurement::begin();
        let io_before = io_snapshot(&io_measurement::snapshot());
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, settings.log_blocks)?;
        let instance = Instance::new(&mut store, &module, &[])?;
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
        verify_stress(&mut store, &instance, &expected, length)?;
        let mut generations = Generations::default();
        generations.observe(&store)?;
        let setup = collect(&mut store, &settings, directory.path())?;
        emit(
            &mut ledger,
            json!({"record": "setup_gc", "population": population, "gc": setup}),
        )?;
        drop(setup);
        let allocation_initial = allocation_profile::snapshot()?;
        let initial_requested = allocation_initial["snapshot"]["requested"]["current"].as_u64();
        let initial = snapshot(&store)?;
        bounds(&initial, population, 1, settings.log_blocks, false)?;
        let initial_entries = initial["store_objects"]["object_table_actual_metadata_entries"]
            .as_i64()
            .context("missing initial table count")?;
        let initial_cells = initial["store_objects"]["heap_usage"]["record_cells"]
            .as_i64()
            .context("missing initial cell count")?;
        emit(
            &mut ledger,
            json!({"record": "steady_initial", "population": population,
            "physical": initial, "allocation_profile": allocation_initial,
            "validation_counts": verify_stress(&mut store, &instance, &expected, length)?}),
        )?;
        drop(initial);
        drop(allocation_initial);
        let mut rng = settings.seed ^ population as u64;
        for round in 0..settings.rounds {
            let start = Instant::now();
            for offset in 0..4 {
                let i = 2 + (round % (nodes - 2) * 4 + offset) % (nodes - 2);
                let value = random(&mut rng) as i32;
                instance
                    .get_typed_func::<(i32, i32), ()>(&mut store, "replace")?
                    .call(&mut store, (i as i32, value))?;
                expected[i] = Some(value);
            }
            let before = verify_stress(&mut store, &instance, &expected, length)?;
            let gc = collect(&mut store, &settings, directory.path())
                .with_context(|| format!("online population {population} round {round} GC"))?;
            // Serialize and drop potentially large per-call reports before
            // sampling retained allocations; no report history stays in RAM.
            emit(
                &mut ledger,
                json!({"record": "round_gc", "population": population,
                "round": round, "gc": gc, "validation_before_gc": before}),
            )?;
            drop(gc);
            drop(before);
            let allocation = allocation_profile::snapshot()?;
            let requested = allocation["snapshot"]["requested"]["current"].as_u64();
            let checks = verify_stress(&mut store, &instance, &expected, length)?;
            let physical = snapshot(&store)?;
            bounds(&physical, population, 1, settings.log_blocks, false)?;
            let entries = physical["store_objects"]["object_table_actual_metadata_entries"]
                .as_i64()
                .context("missing table count")?;
            let cells = physical["store_objects"]["heap_usage"]["record_cells"]
                .as_i64()
                .context("missing cell count")?;
            emit(
                &mut ledger,
                json!({"record": "measurement", "population": population,
                "round": round, "same_store": true, "same_instance": true, "cold_reopens_so_far": 0,
                "mutations": {"nodes_updated": 4, "guest_transactions": 4, "array_mutating_transactions": 4},
                "physical_after_gc": physical, "validation_after_gc": checks,
                "generation_reuse": generations.observe(&store)?, "allocation_profile_after_gc": allocation,
                "delta_from_initial_steady": {"table_entries": entries - initial_entries,
                    "record_cells": cells - initial_cells, "requested_current_bytes": requested.zip(initial_requested).map(|(a,b)| i128::from(a)-i128::from(b))},
                "round_elapsed_ns": nanos(start)?, "process_memory": process_memory()}),
            )?;
        }
        let reuse = generations.observe(&store)?;
        ensure!(
            reuse["distinct_reused_block_keys"]
                .as_u64()
                .is_some_and(|n| n > 0),
            "online run observed no exact physical reuse"
        );
        drop(store);
        let recovery = allocation_profile::recovery_phase()?;
        let mut reopened = Store::new(&engine, ());
        reopened.open_transaction_storage(&module, &memory, &log)?;
        drop(recovery);
        let reopened_instance = Instance::new(&mut reopened, &module, &[])?;
        let checks = verify_stress(&mut reopened, &reopened_instance, &expected, length)?;
        let physical = snapshot(&reopened)?;
        bounds(&physical, population, 1, settings.log_blocks, false)?;
        drop(reopened);
        let io_after = io_snapshot(&io_measurement::snapshot());
        drop(io_guard);
        emit(
            &mut ledger,
            json!({"record": "scenario_complete", "population": population,
            "rounds": settings.rounds, "cold_reopens": 1, "validation_after_cold_reopen": checks,
            "physical_after_cold_reopen": physical, "generation_reuse": reuse,
            "application_io": io_delta(&io_before, &io_after)?, "storage": storage(directory.path())?}),
        )?;
    }
    let (allocation_profile, valid) = profile.finish()?;
    emit(
        &mut ledger,
        json!({"record": "complete", "format": "transaction-gc-online-v1", "allocation_profile": allocation_profile}),
    )?;
    ensure!(valid, "allocation profile INVALID; see final ledger");
    Ok(())
}
