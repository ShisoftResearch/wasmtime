//! Public-Store regression for actual allocation exhaustion after setup GC.
//! No fault injection: only successful guest calls advance the expected prefix.
use super::*;

#[test]
fn public_store_capacity_failure_cold_reopen_preserves_committed_prefix() -> Result<()> {
    const NODES: usize = 16;
    const LOG_BLOCKS: u32 = 64;
    const SEED: i32 = 73;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    // An additional persistent root aliases the unchanged anchor at index zero.
    let module = Module::new(&engine, graph(1))?;
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, LOG_BLOCKS)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
        .call(&mut store, (NODES as i32, NODES as i32, SEED))?;
    let mut expected: Vec<_> = (0..NODES).map(|i| Some(SEED ^ i as i32)).collect();
    verify(&mut store, &instance, &expected, NODES)?;
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig {
        max_slices: None,
        ..TransactionPersistentGcConfig::default()
    })?;
    ensure!(report.complete, "setup GC did not complete");
    verify(&mut store, &instance, &expected, NODES)?;

    let replace = instance.get_typed_func::<(i32, i32), ()>(&mut store, "replace")?;
    let mut committed = 0;
    let mut exhausted = false;
    for attempt in 0..4096usize {
        let index = 1 + attempt % (NODES - 1);
        let value = 10_000 + attempt as i32;
        match replace.call(&mut store, (index as i32, value)) {
            Ok(()) => {
                expected[index] = Some(value);
                committed += 1;
            }
            Err(error) => {
                let diagnostic = format!("{error:#}");
                ensure!(
                    diagnostic.contains("out of contiguous chunks"),
                    "unexpected guest failure after {committed} commits: {diagnostic}"
                );
                exhausted = true;
                break;
            }
        }
    }
    ensure!(exhausted, "bounded storage never reached real exhaustion");
    ensure!(
        committed > 0,
        "no successful replacement prefix before exhaustion"
    );
    // Do not require user admission or guest reads from a failed Store. Drop all
    // its execution state and rebuild solely from the same durable files.
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    let checked = verify(&mut reopened, &instance, &expected, NODES)?;
    ensure!(
        checked["slots_checked"] == NODES,
        "incomplete cold verification"
    );
    ensure!(checked["non_null_slots"] == NODES, "lost committed object");
    Ok(())
}
