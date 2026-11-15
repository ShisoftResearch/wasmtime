//! Process exits at real automatically committed checkpoints, not power loss.
use super::*;

const CHILD: &str =
    "runtime::store::transaction_gc_schedule::tests::crash::automatic_gc_crash_child";
const DIRECTORY: &str = "WASMTIME_AUTOMATIC_GC_CRASH_DIR";
const ROUND: &str = "WASMTIME_AUTOMATIC_GC_CRASH_ROUND";
const SLICES: &str = "WASMTIME_AUTOMATIC_GC_CRASH_SLICES";

fn crash_engine_module() -> Result<(Engine, Module)> {
    let (engine, _) = engine_module()?;
    // Extend the shared fixture without changing its write/read semantics. A
    // long persistent array exercises retained mark checkpoints and the
    // parallel completed-E checkpoint before F. Its slots alias the root.
    let graph = GRAPH
        .trim_end()
        .strip_suffix(')')
        .context("scheduler graph lacks module delimiter")?;
    let module = Module::new(
        &engine,
        format!(
            r#"{graph}
  (type $A (tarray (mut (tref null $N))))
  (pglobal $alias (mut (tref null $N)) (tref.null $N))
  (pglobal $array (mut (tref null $A)) (tref.null $A))
  (tfunc (export "init_array")
    (tglobal.set $alias (tglobal.get $root))
    (tglobal.set $array (tarray.new $A (tglobal.get $root) (i32.const 4096))))
  (tfunc (export "alias") (result i32)
    (i32.and
      (tref.eq (tglobal.get $root) (tglobal.get $alias))
      (i32.and
        (tref.eq (tglobal.get $root)
          (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 0)))
        (tref.eq (tglobal.get $root)
          (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 4095))))))
)"#
        ),
    )?;
    Ok((engine, module))
}

fn schedule(slices: u64) -> TransactionPersistentGcSchedule {
    let mut config = configured();
    config.interval_calls = 1;
    config.gc.max_slices = Some(slices);
    // With the default 16K buffered-work threshold this 4096-slot graph need
    // not publish again until mark completion. Its initial manifest can be
    // committed by pre-call maintenance and hidden in last_report by the same
    // call's post-call invocation. Keep checkpoint publication frequent without
    // treating a previous epoch or uncommitted dirty progress as a crash target.
    config.gc.slice_bytes = 256;
    config.gc.slice_work = 8;
    config.gc.metadata_work = 64;
    config.gc.slices_per_batch = 8;
    config
}

fn has_committed_manifest(store: &Store<()>, epoch: u64) -> Result<bool> {
    use crate::runtime::transaction::GcManifestScanCursor;
    let log = store.transaction_state().durable_gc_log_for_test();
    let mut cursor = GcManifestScanCursor::default();
    loop {
        let scan = log.scan_gc_manifests_step(&mut cursor, 256)?;
        for candidate in scan.candidates {
            if candidate.reference.epoch == epoch {
                // Discovery requires the committed manifest LP; readback also
                // checks the actual addressed data envelope, not just status.
                assert!(!log.read_gc_page_ref(candidate.reference)?.is_empty());
                return Ok(true);
            }
        }
        if scan.done {
            return Ok(false);
        }
        ensure!(scan.work > 0, "committed manifest scan stalled");
    }
}

#[test]
#[ignore = "subprocess helper; requires test-scoped crash directory/round/budget"]
fn automatic_gc_crash_child() -> Result<()> {
    use std::io::Write;
    let directory = std::path::PathBuf::from(
        std::env::var_os(DIRECTORY).context("automatic crash child directory missing")?,
    );
    let round: u32 = std::env::var(ROUND)?.parse()?;
    let slices: u64 = std::env::var(SLICES)?.parse()?;
    ensure!(
        round < 3 && [1, 8].contains(&slices),
        "invalid crash round/budget"
    );
    let (engine, module) = crash_engine_module()?;
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, directory.join("memory"), directory.join("log"))?;
    store.set_transaction_persistent_gc_schedule(Some(schedule(slices)))?;
    let instance = retry(&mut store, |s| Instance::new(s, &module, &[]))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    let previous = if round == 0 { 10 } else { 499 + round as i32 };
    assert_eq!(retry(&mut store, |s| value.call(s, ()))?, previous);
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    let expected = 500 + round as i32;
    // Success acknowledges an ordinary application commit before any exit.
    // Retrying only pre-entry backpressure cannot duplicate an executed write.
    retry(&mut store, |s| write.call(s, expected))?;

    let mut observed_publications = 0u64;
    let mut attempt = 0u64;
    wait_for_automatic_gc(
        &format!("automatic durable checkpoint, round {round}"),
        || {
            // Inspect the initial state and every advancing attempt. retry() would
            // hide intermediate checkpoint states before guest admission.
            if attempt > 0 {
                match value.call(&mut store, ()) {
                    Ok(actual) => assert_eq!(actual, expected),
                    Err(error) => ensure!(
                        error.is::<TransactionPersistentGcBackpressure>(),
                        "{error:#}"
                    ),
                }
            }
            let status = store.transaction_persistent_gc_status();
            ensure!(
                status.last_error.is_none(),
                "automatic maintenance error: {status:?}"
            );
            if let Some(report) = &status.last_report {
                if report.durable_batches > 0 {
                    observed_publications += 1;
                    if observed_publications <= 8 {
                        eprintln!(
                            "automatic_gc_crash_publication round={round} attempt={attempt} epoch={} batches={} phase={} complete={}",
                            report.epoch, report.durable_batches, status.phase, report.complete
                        );
                    }
                }
                if report.durable_batches > 0
                    && !report.complete
                    && matches!(status.phase, "mark" | "seal")
                    && has_committed_manifest(&store, report.epoch)?
                {
                    println!(
                        "automatic_gc_crash_checkpoint round={round} value={expected} slices={slices} attempt={attempt} epoch={} batches={} phase={} completed_cycles={}",
                        report.epoch, report.durable_batches, status.phase, status.completed_cycles
                    );
                    std::io::stdout().flush()?;
                    // Deliberately bypass Store/Engine/mapping destructors. This
                    // tests process restart from acknowledged disk state, not
                    // interrupted device writes or arbitrary power failure.
                    std::process::exit(73);
                }
            }
            attempt += 1;
            Ok((status, None::<()>))
        },
    )
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn automatic_gc_repeated_process_exit_recovers_checkpoints_and_latest_aliases() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = crash_engine_module()?;
    let (mut store, instance) = seed(&engine, &module, directory.path())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "init_array")?
        .call(&mut store, ())?;
    drop(store);
    for (round, slices) in [1u64, 8, 1].into_iter().enumerate() {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                CHILD,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(DIRECTORY, directory.path())
            .env(ROUND, round.to_string())
            .env(SLICES, slices.to_string())
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(73),
            "round {round}: stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let witness = String::from_utf8(output.stdout)?;
        assert!(witness.contains(&format!(
            "automatic_gc_crash_checkpoint round={round} value={}",
            500 + round
        )));
    }

    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
    )?;
    let mut drain = schedule(8);
    // Drain the recovered automatic cycle without immediately requesting a
    // replacement cycle after each validation read. Pending durable work is
    // serviced automatically even with periodic starts disabled.
    drain.interval_calls = 0;
    store.set_transaction_persistent_gc_schedule(Some(drain))?;
    let instance = retry(&mut store, |s| Instance::new(s, &module, &[]))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    let status = wait_for_automatic_gc("automatic crash recovery drain", || {
        match value.call(&mut store, ()) {
            Ok(actual) => assert_eq!(actual, 502),
            Err(error) => ensure!(
                error.is::<TransactionPersistentGcBackpressure>(),
                "{error:#}"
            ),
        }
        let status = store.transaction_persistent_gc_status();
        ensure!(
            status.last_error.is_none(),
            "automatic recovery failed: {status:?}"
        );
        let done = (status.completed_cycles > 0).then(|| status.clone());
        Ok((status, done))
    })?;
    assert!(
        status.completed_cycles > 0 && status.transactions_allowed,
        "{status:?}"
    );
    let alias = instance.get_typed_func::<(), i32>(&mut store, "alias")?;
    assert_eq!(retry(&mut store, |s| value.call(s, ()))?, 502);
    assert_eq!(retry(&mut store, |s| alias.call(s, ()))?, 1);
    drop(store);

    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
    )?;
    store.set_transaction_persistent_gc_schedule(Some(drain))?;
    let instance = retry(&mut store, |s| Instance::new(s, &module, &[]))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    let alias = instance.get_typed_func::<(), i32>(&mut store, "alias")?;
    assert_eq!(retry(&mut store, |s| value.call(s, ()))?, 502);
    assert_eq!(retry(&mut store, |s| alias.call(s, ()))?, 1);
    Ok(())
}
