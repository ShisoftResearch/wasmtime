use super::*;
use crate::runtime::vm::block_region::{BLOCK_SIZE, io_measurement};
use std::time::Instant;

mod pause_audit;

#[cfg(all(
    feature = "transaction-mvcc",
    feature = "transaction-gc-retained",
    not(feature = "transaction-gc-offset-moving")
))]
mod trace_admission;

#[cfg(all(
    feature = "transaction-mvcc",
    feature = "transaction-gc-retained",
    not(feature = "transaction-gc-offset-moving")
))]
mod snapshot_gc;

#[test]
#[ignore = "manual file-backed collector baseline"]
fn retained_collector_baseline() -> Result<()> {
    let (engine, module) = engine()?;
    for writes in [false, true] {
        for trial in 1..=3 {
            measure(&engine, &module, writes, trial)?;
        }
    }
    Ok(())
}

fn measure(engine: &Engine, module: &Module, writes: bool, trial: u32) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(
        module,
        &file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
        ),
    )?;
    let instance = Instance::new(&mut store, module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 4096)?;
    let extra = instance.get_typed_func::<(), ()>(&mut store, "extra")?;
    let clear = instance.get_typed_func::<(), ()>(&mut store, "clear_extra")?;
    for _ in 0..8 {
        extra.call(&mut store, ())?;
        clear.call(&mut store, ())?;
    }
    let read = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    let write = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
    let config = TransactionPersistentGcConfig {
        interleave_transactions: true,
        slice_bytes: 4096,
        slice_work: 64,
        slices_per_batch: 4,
        max_slices: Some(1),
        ..Default::default()
    };
    let initial_objects = all_versions(&store)?.len();
    let initial_blocks = occupied_payload_blocks(&store)?;
    let mut peak_blocks = initial_blocks;
    let mut transaction_times = Vec::new();
    let mut gc_times = Vec::new();
    let mut exclusive_max_ns = 0;
    let mut gc_bytes = 0;
    let mut transaction_bytes = 0;
    let mut retired_bytes = 0;
    let mut reclaimed_chunks = 0;
    let _measure = io_measurement::begin();
    let mut io = io_measurement::snapshot().write_successful_bytes;
    for _ in 0..100_000 {
        let started = Instant::now();
        let report = store.transaction_persistent_gc(config)?;
        let elapsed = started.elapsed().as_nanos();
        gc_times.push(elapsed);
        if !report.transactions_allowed || report.complete {
            exclusive_max_ns = exclusive_max_ns.max(elapsed);
        }
        let next = io_measurement::snapshot().write_successful_bytes;
        gc_bytes += next - io;
        io = next;
        retired_bytes += report.control_retired_bytes;
        reclaimed_chunks += report.reclaimed_chunks.len();
        peak_blocks = peak_blocks.max(occupied_payload_blocks(&store)?);
        if report.complete {
            assert_eq!(transaction_times.len(), 16);
            assert_eq!(read.call(&mut store, ())?, if writes { 115 } else { 10 });
            println!(
                "retained_collector_baseline {}",
                serde_json::json!({
                    "workload": if writes { "writes" } else { "quiet" },
                    "trial": trial,
                    "transaction_ns": percentiles(&mut transaction_times),
                    "gc_step_ns": percentiles(&mut gc_times),
                    "gc_calls": gc_times.len(),
                    "exclusive_max_ns": exclusive_max_ns,
                    "transaction_write_bytes": transaction_bytes,
                    "gc_write_bytes": gc_bytes,
                    "gc_control_retired_bytes": retired_bytes,
                    "gc_reclaimed_chunk_entries": reclaimed_chunks,
                    "initial_occupied_bytes": initial_blocks * BLOCK_SIZE as u64,
                    "sampled_peak_occupied_bytes": peak_blocks * BLOCK_SIZE as u64,
                    "final_occupied_bytes": occupied_payload_blocks(&store)? * BLOCK_SIZE as u64,
                    "initial_objects": initial_objects,
                    "final_objects": all_versions(&store)?.len(),
                })
            );
            return Ok(());
        }
        if report.transactions_allowed && transaction_times.len() < 16 {
            let started = Instant::now();
            if writes {
                write.call(&mut store, 100 + transaction_times.len() as i32)?;
            } else {
                assert_eq!(read.call(&mut store, ())?, 10);
            }
            transaction_times.push(started.elapsed().as_nanos());
            let next = io_measurement::snapshot().write_successful_bytes;
            transaction_bytes += next - io;
            io = next;
            peak_blocks = peak_blocks.max(occupied_payload_blocks(&store)?);
        }
    }
    bail!("baseline cycle did not complete")
}

fn percentiles(samples: &mut [u128]) -> [u128; 3] {
    samples.sort_unstable();
    [50, 95, 100].map(|p| samples[(p * samples.len()).div_ceil(100) - 1])
}

#[cfg(all(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel",
    not(feature = "transaction-address-offset")
))]
#[test]
#[ignore = "manual object-table parallel versus retained latency comparison"]
fn parallel_gc_latency_comparison() -> Result<()> {
    let (engine, module) = engine()?;
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        for trial in 1..=3 {
            let directory = tempfile::tempdir()?;
            let mut profile = file_profile(
                directory.path(),
                TransactionStorageMode::Create { log_blocks: 256 },
            );
            profile.persistent_collector = collector;
            let mut store = Store::new(&engine, ());
            store.configure_transaction_components(&module, &profile)?;
            let instance = Instance::new(&mut store, &module, &[])?;
            instance
                .get_typed_func::<i32, ()>(&mut store, "seed")?
                .call(&mut store, 65_536)?;
            let write = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
            let config = TransactionPersistentGcConfig {
                interleave_transactions: true,
                slice_bytes: 4096,
                slice_work: 256,
                slices_per_batch: 4,
                max_slices: Some(1),
                ..Default::default()
            };
            let mut exclusive_max = 0;
            loop {
                let start = Instant::now();
                let report = store.transaction_persistent_gc(config)?;
                let ns = start.elapsed().as_nanos();
                if report.transactions_allowed {
                    break;
                }
                exclusive_max = exclusive_max.max(ns);
            }
            // Give both policies one poll at the start of the same admitted
            // window. Only the parallel worker can trace during guest calls.
            let start = Instant::now();
            assert!(
                store
                    .transaction_persistent_gc(config)?
                    .transactions_allowed
            );
            let mut open_steps = vec![start.elapsed().as_nanos()];
            let mut guest = Vec::new();
            for value in 100..116 {
                let start = Instant::now();
                write.call(&mut store, value)?;
                guest.push(start.elapsed().as_nanos());
            }
            let start = Instant::now();
            let mut calls = 0;
            loop {
                let step = Instant::now();
                let report = store.transaction_persistent_gc(config)?;
                let ns = step.elapsed().as_nanos();
                calls += 1;
                if report.complete || !report.transactions_allowed {
                    exclusive_max = exclusive_max.max(ns);
                } else {
                    open_steps.push(ns);
                }
                if report.complete {
                    break;
                }
                ensure!(calls < 100_000, "comparison cycle stalled");
                std::thread::yield_now();
            }
            let tail_ns = start.elapsed().as_nanos();
            assert_eq!(result(&mut store, &instance, "value")?, 115);
            println!(
                "parallel_gc_latency {}",
                serde_json::json!({
                    "collector": format!("{collector:?}"),
                    "trial": trial,
                    "guest_ns": percentiles(&mut guest),
                    "open_gc_step_ns": percentiles(&mut open_steps),
                    "max_exclusive_step_ns": exclusive_max,
                    "drain_ns": tail_ns,
                    "drain_calls": calls,
                })
            );
        }
    }
    Ok(())
}

#[cfg(all(
    feature = "transaction-gc-parallel",
    not(feature = "transaction-gc-offset-moving")
))]
mod optimization;

mod root_inventory;
mod root_source;

mod closing_preparation;
