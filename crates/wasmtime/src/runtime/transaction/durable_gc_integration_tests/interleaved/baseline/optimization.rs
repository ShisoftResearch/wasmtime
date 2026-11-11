use super::*;
use std::time::Duration;

const ALIAS_ARRAY: &str =
    "(tglobal.set $array (tarray.new $A (tglobal.get $left) (local.get $length))))";
const DISTINCT_ARRAY: &str = r#"
    (tglobal.set $array (tarray.new $A (tref.null $N) (local.get $length)))
    (loop $fill
      (tarray.set $A (tref.cast_write (tglobal.get $array)) (local.get $i)
        (tstruct.new $N (local.get $i) (tglobal.get $left)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $fill (i32.lt_u (local.get $i) (local.get $length)))))"#;

#[derive(Default, serde::Serialize)]
struct PhaseSample {
    calls: u64,
    nanos: u128,
    max_step_nanos: u128,
    mapped_reads: u64,
}

impl PhaseSample {
    fn observe(&mut self, elapsed: Duration, mapped_reads: u64) {
        self.calls += 1;
        self.nanos += elapsed.as_nanos();
        self.max_step_nanos = self.max_step_nanos.max(elapsed.as_nanos());
        self.mapped_reads += mapped_reads;
    }
}

#[test]
#[ignore = "file-backed parallel GC optimization baseline"]
fn parallel_gc_optimization_baseline() -> Result<()> {
    let (engine, alias) = engine()?;
    let distinct_wat = INTERLEAVED
        .replace(
            "(local $x (tref null $N))",
            "(local $x (tref null $N)) (local $i i32)",
        )
        .replace(ALIAS_ARRAY, DISTINCT_ARRAY);
    let distinct = Module::new(&engine, distinct_wat)?;
    for (name, module, count) in [("alias", &alias, 32_768), ("distinct", &distinct, 1_024)] {
        for trial in 1..=3 {
            measure_trial(&engine, module, name, count, trial)?;
        }
    }
    Ok(())
}

fn measure_trial(
    engine: &Engine,
    module: &Module,
    workload: &str,
    elements: i32,
    trial: u32,
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut profile = file_profile(
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 512 },
    );
    profile.persistent_collector = TransactionPersistentCollector::ParallelSnapshot;
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(module, &profile)?;
    let instance = Instance::new(&mut store, module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, elements)?;
    let write = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
    let config = TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        slice_bytes: 4096,
        slice_work: 128,
        ..Default::default()
    };
    let mut capture = PhaseSample::default();
    let mut marking = PhaseSample::default();
    let mut seal = PhaseSample::default();
    let mut reclaim = PhaseSample::default();
    let mut open_at = None;
    let mut closed_at = None;
    let mut guest = Vec::new();
    let _measure = io_measurement::begin();
    let cycle_start = Instant::now();
    loop {
        let phase = store.transaction_state().durable_gc_phase();
        let reads_before = io_measurement::snapshot().read_successful_calls;
        let step = Instant::now();
        let report = store.transaction_persistent_gc(config)?;
        let finished = Instant::now();
        let elapsed = finished.duration_since(step);
        let reads = io_measurement::snapshot().read_successful_calls - reads_before;
        if open_at.is_none() {
            capture.observe(elapsed, reads);
            if report.transactions_allowed {
                open_at = Some(finished);
            }
        } else if closed_at.is_none() && report.transactions_allowed && !report.complete {
            marking.observe(elapsed, reads);
        } else {
            closed_at.get_or_insert(step);
            if phase == "reclaim" {
                reclaim.observe(elapsed, reads);
            } else {
                seal.observe(elapsed, reads);
            }
        }
        if report.complete {
            assert_eq!(guest.len(), 8);
            assert_eq!(result(&mut store, &instance, "value")?, 107);
            println!(
                "parallel_gc_optimization {}",
                serde_json::json!({
                    "workload": workload, "elements": elements, "trial": trial,
                    "initial_pause_nanos": open_at.context("no open marking")?.duration_since(cycle_start).as_nanos(),
                    "final_pause_nanos": finished.duration_since(closed_at.context("no final closing")?).as_nanos(),
                    "guest_nanos": percentiles(&mut guest),
                    "capture": capture, "marking": marking, "seal": seal, "reclaim": reclaim,
                    "marked_objects": report.marked_objects,
                })
            );
            return Ok(());
        }
        if report.transactions_allowed && guest.is_empty() && marking.calls > 0 {
            for value in 100..108 {
                let start = Instant::now();
                write.call(&mut store, value)?;
                guest.push(start.elapsed().as_nanos());
            }
        }
        if report.slices == 0 {
            std::thread::sleep(Duration::from_micros(100));
        }
        ensure!(
            cycle_start.elapsed() < Duration::from_secs(120),
            "GC benchmark timed out"
        );
    }
}
