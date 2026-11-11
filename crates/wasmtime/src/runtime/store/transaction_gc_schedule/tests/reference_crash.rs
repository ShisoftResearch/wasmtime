//! Reference collection has no deliberately unfinished marking checkpoint.
//! Exit after real automatic synchronous completion instead; keep the retained
//! checkpoint/crash tests in their incremental collector module.
use super::*;
use crate::TransactionPersistentCollector;
use std::path::Path;

const CHILD: &str = "runtime::store::transaction_gc_schedule::tests::reference_crash::automatic_gc_reference_completion_child";
const DIRECTORY: &str = "WASMTIME_AUTO_REFERENCE_COMPLETION_DIR";
const ROUND: &str = "WASMTIME_AUTO_REFERENCE_COMPLETION_ROUND";

fn app() -> Result<(Engine, Module)> {
    let (engine, _) = engine_module()?;
    let graph = GRAPH
        .trim_end()
        .strip_suffix(')')
        .context("scheduler graph delimiter")?;
    let module = Module::new(
        &engine,
        format!(
            r#"{graph}
      (pglobal $alias (mut (tref null $N)) (tref.null $N))
      (tfunc (export "init_alias") (tglobal.set $alias (tglobal.get $root)))
      (tfunc (export "alias") (result i32) (tref.eq (tglobal.get $root) (tglobal.get $alias))))"#
        ),
    )?;
    Ok((engine, module))
}
fn storage(engine: &Engine, module: &Module, path: &Path, create: bool) -> Result<Store<()>> {
    let mut store = Store::new(engine, ());
    if create {
        store.create_transaction_storage_with_collector(
            module,
            &path.join("memory"),
            &path.join("log"),
            256,
            TransactionPersistentCollector::Reference,
        )?;
    } else {
        store.open_transaction_storage_with_collector(
            module,
            &path.join("memory"),
            &path.join("log"),
            TransactionPersistentCollector::Reference,
        )?;
    }
    Ok(store)
}
fn synchronous_schedule(interval_calls: u64) -> TransactionPersistentGcSchedule {
    TransactionPersistentGcSchedule {
        gc: TransactionPersistentGcConfig::default(),
        interval_calls,
        ..Default::default()
    }
}
fn value(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(store, ())
}

#[test]
#[ignore = "subprocess helper; requires explicit completion directory and round"]
fn automatic_gc_reference_completion_child() -> Result<()> {
    use std::io::Write;
    let directory = std::path::PathBuf::from(
        std::env::var_os(DIRECTORY).context("reference completion directory missing")?,
    );
    let round: u32 = std::env::var(ROUND)?.parse()?;
    ensure!(round < 3, "reference completion round out of range");
    let (engine, module) = app()?;
    let mut store = storage(&engine, &module, &directory, false)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        value(&mut store, &instance, "value")?,
        if round == 0 { 10 } else { 499 + round as i32 }
    );
    assert_eq!(value(&mut store, &instance, "alias")?, 1);
    store.set_transaction_persistent_gc_schedule(Some(synchronous_schedule(1)))?;
    let expected = 500 + round as i32;
    instance
        .get_typed_func::<i32, ()>(&mut store, "write")?
        .call(&mut store, expected)?;
    let status = store.transaction_persistent_gc_status();
    assert_eq!(
        (
            status.application_calls,
            status.completed_cycles,
            status.deferred_calls
        ),
        (1, 1, 0)
    );
    assert!(
        status.last_error.is_none() && status.transactions_allowed,
        "{status:?}"
    );
    assert_eq!(status.phase, "idle");
    let report = status
        .last_report
        .context("synchronous automatic report missing")?;
    assert!(report.complete);
    // Freeze the completed-cycle witness before validation reads. This is an
    // acknowledged completion cut, not a partial Reference marking result.
    store.set_transaction_persistent_gc_schedule(None)?;
    assert_eq!(value(&mut store, &instance, "value")?, expected);
    assert_eq!(value(&mut store, &instance, "alias")?, 1);
    println!(
        "automatic_gc_reference_completed round={round} value={expected} epoch={} cycles=1",
        report.epoch
    );
    std::io::stdout().flush()?;
    std::process::exit(73);
}

#[test]
fn automatic_gc_reference_repeated_completion_exit_preserves_latest_value_and_alias() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    let mut store = storage(&engine, &module, directory.path(), true)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "init_alias")?
        .call(&mut store, ())?;
    drop(store);
    for round in 0..3 {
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
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(73),
            "round {round}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8(output.stdout)?.contains(&format!(
            "automatic_gc_reference_completed round={round} value={}",
            500 + round
        )));
    }
    for _ in 0..2 {
        let mut store = storage(&engine, &module, directory.path(), false)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        store.set_transaction_persistent_gc_schedule(Some(synchronous_schedule(0)))?;
        store.request_transaction_persistent_gc()?;
        let status = store.poll_transaction_persistent_gc()?;
        assert_eq!(
            (
                status.application_calls,
                status.completed_cycles,
                status.deferred_calls
            ),
            (0, 1, 0)
        );
        assert!(
            status.last_error.is_none() && status.transactions_allowed,
            "{status:?}"
        );
        assert!(status.last_report.as_ref().is_some_and(|r| r.complete));
        assert_eq!(value(&mut store, &instance, "value")?, 502);
        assert_eq!(value(&mut store, &instance, "alias")?, 1);
    }
    Ok(())
}
