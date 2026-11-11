use super::*;
use crate::runtime::transaction::{CommitState, MvccCommitTestHook};
use crate::{AsContextMut, Config, Engine, Instance, Module, Store};
use std::time::Duration;

#[test]
fn native_force_commit_retry_keeps_accepted_publication_and_lp_unchanged() -> Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
      (type $N (tstruct (field i32)))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (tfunc (export "publish") (tglobal.set $root (tstruct.new $N (i32.const 23))))
      (tfunc (export "resume")))"#,
    )?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        128,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let runtime = store
        .as_context_mut()
        .0
        .transaction_region_runtime()
        .clone();
    let visibility = runtime.visibility_for_test();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::AfterDurableLp)?;
    runtime.fail_apply_persistent_root_delta_once_for_test();
    let error = instance
        .get_typed_func::<(), ()>(&mut store, "publish")?
        .call(&mut store, ())
        .unwrap_err();
    assert!(format!("{error:#}").contains("force-completion also failed"));
    let stream = store
        .transaction_state()
        .retained_terminal_stream_for_test()
        .context("terminal missing")?;
    let before = store
        .transaction_state()
        .durable_log_entries_for_test(stream);
    assert!(!before.is_empty());
    assert_eq!(
        before.iter().filter(|entry| entry.tx_meta & 1 != 0).count(),
        1
    );
    // Entry resumes the retained terminal before the new read-only transaction.
    instance
        .get_typed_func::<(), ()>(&mut store, "resume")?
        .call(&mut store, ())?;
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert_eq!(
        store
            .transaction_state()
            .durable_log_entries_for_test(stream),
        before
    );
    assert!(matches!(
        visibility
            .runtime()
            .last_commit_for_test()?
            .unwrap()
            .state(),
        CommitState::Committed(_)
    ));
    Ok(())
}

#[test]
fn markerless_force_commit_retry_completes_without_creating_an_lp() -> Result<()> {
    let engine = Engine::default();
    let module = Module::new(
        &engine,
        r#"(module
      (tmemory $m 1)
      (tfunc (export "write") (i32.tstore $m (i32.const 0) (i32.const 17)))
      (tfunc (export "resume")))"#,
    )?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    let runtime = store
        .as_context_mut()
        .0
        .transaction_region_runtime()
        .clone();
    let visibility = runtime.visibility_for_test();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::AfterRecordTransition)?;
    visibility.runtime().set_commit_hooks_for_test(
        None,
        Some(Arc::new(MvccCommitTestHook::new_with_timeout_for_test(
            1,
            Duration::from_millis(10),
        ))),
        None,
    )?;
    let error = instance
        .get_typed_func::<(), ()>(&mut store, "write")?
        .call(&mut store, ())
        .unwrap_err();
    assert!(format!("{error:#}").contains("committed irrevocably"));
    assert!(store.transaction_state().has_mvcc_terminal_commit());
    let stream = store
        .transaction_state()
        .retained_terminal_stream_for_test()
        .unwrap();
    assert!(
        store
            .transaction_state()
            .durable_log_entries_for_test(stream)
            .is_empty()
    );
    instance
        .get_typed_func::<(), ()>(&mut store, "resume")?
        .call(&mut store, ())?;
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert!(
        store
            .transaction_state()
            .durable_log_entries_for_test(stream)
            .is_empty()
    );
    assert!(matches!(
        visibility
            .runtime()
            .last_commit_for_test()?
            .unwrap()
            .state(),
        CommitState::Committed(_)
    ));
    Ok(())
}
