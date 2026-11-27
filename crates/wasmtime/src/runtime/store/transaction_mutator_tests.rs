//! Mechanism checks for compiled mutator polls and host boundaries.
#![cfg(all(feature = "transaction", feature = "cranelift", feature = "wat", unix))]

use crate::prelude::*;
use crate::{
    AsContext, AsContextMut, Caller, Collector, Config, Engine, Func, Instance, Module, Store,
    TransactionComponentConfig, TransactionPersistentCollector, TransactionPersistentGcConfig,
    TransactionStorageConfig, TransactionStorageMode, Trap,
};
use std::path::Path;

/// The table mutator borrows a current mapped record. Builds whose
/// single-version reads are validated by the home version store (in-place
/// homes under optimistic validation or timestamp ordering) never borrow a
/// mapped home, so their table reads take the owned path: no warm cache to
/// back off from and no mutator segment to hand off.
#[cfg(not(feature = "transaction-address-offset"))]
const BORROWS_MAPPED_HOMES: bool =
    !crate::runtime::transaction::version_store::VALIDATED_HOME_READS;

const GRAPH: &str = r#"
(module
  (import "host" "probe" (func $probe (param i32)))
  (type $N (tstruct (field $value (mut i32))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (tglobal.set $root (tstruct.new $N (i32.const 17))))
  (tfunc (export "read") (result i32)
    (tstruct.get $N $value (tref.cast_read (tglobal.get $root))))
  (tfunc (export "backoff") (result i32 i32 i32 i32)
    (local $raw (tref null $N)) (local $reader (tref null read $N))
    (local $first i32) (local $warm i32) (local $fallback i32)
    (local $i i32)
    (local.set $raw (tglobal.get $root))
    (local.set $reader (tref.cast_read (local.get $raw)))
    (local.set $first (tstruct.get $N $value (local.get $reader)))
    (local.set $warm (tstruct.get $N $value (local.get $reader)))
    ;; A second cast touches authority without changing the object version.
    ;; The old reader's warm witness must now fail and use the full reader.
    (drop (tref.cast_read (local.get $raw)))
    (local.set $fallback (tstruct.get $N $value (local.get $reader)))
    (call $probe (i32.const 4))
    (loop $again
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $i) (i32.const 4097))))
    (local.get $first) (local.get $warm) (local.get $fallback)
    (tstruct.get $N $value (local.get $reader))
    (call $probe (i32.const 5)))
  (tfunc (export "integers") (param $count i32) (result i32 i32 i32 i32)
    (local $raw (tref null $N)) (local $node (tref null read $N))
    (local $before i32) (local $i i32) (local $sum i32)
    (local.set $raw (tglobal.get $root))
    (local.set $node (tref.cast_read (local.get $raw)))
    (local.set $before (tstruct.get $N $value (local.get $node)))
    (block $done
      (br_if $done (i32.eqz (local.get $count)))
      (loop $again
        (local.set $sum (i32.add (local.get $sum) (local.get $i)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $again (i32.lt_u (local.get $i) (local.get $count)))))
    (local.get $before)
    (tstruct.get $N $value (local.get $node))
    (tref.eq (local.get $raw) (tglobal.get $root))
    (local.get $sum))
  (tfunc (export "host") (result i32 i32 i32)
    (local $node (tref null read $N)) (local $before i32) (local $middle i32)
    (local.set $node (tref.cast_read (tglobal.get $root)))
    (local.set $before (tstruct.get $N $value (local.get $node)))
    (call $probe (i32.const 1))
    (local.set $middle (tstruct.get $N $value (local.get $node)))
    (call $probe (i32.const 2))
    (local.get $before) (local.get $middle)
    (tstruct.get $N $value (local.get $node)))
  (tfunc (export "host_error")
    (drop (tstruct.get $N $value (tref.cast_read (tglobal.get $root))))
    (call $probe (i32.const 3)))
  (tfunc (export "trap")
    (drop (tstruct.get $N $value (tref.cast_read (tglobal.get $root))))
    unreachable)
  (func (export "abort") (result i32)
    (tblock (result i32)
      ((drop (tstruct.get $N $value (tref.cast_read (tglobal.get $root))))
       (tfail (i32.const 7)))
      (else)))
)
"#;

#[derive(Default)]
struct Observations {
    host_entries: Vec<i32>,
}

fn probe(mut caller: Caller<'_, Observations>, tag: i32) -> Result<()> {
    {
        let context = caller.as_context_mut();
        let state = context.0.transaction_state();
        assert!(
            state.active_transaction().is_some(),
            "probe must run inside the outer transaction"
        );
        assert!(
            !state.mutator_segment_active_for_test(),
            "HostCall retained a mutator segment"
        );
        #[cfg(all(
            not(feature = "transaction-address-offset"),
            not(feature = "transaction-mvcc")
        ))]
        if (tag == 4 || tag == 5) && BORROWS_MAPPED_HOMES {
            assert!(state.table_mutator_backed_off_for_test());
            assert_eq!(state.table_mutator_warm_hits_for_test(), 1);
        }
    }
    let nested = caller
        .get_export("read")
        .and_then(|export| export.into_func())
        .context("missing nested reader")?
        .typed::<(), i32>(&caller)?;
    assert_eq!(nested.call(&mut caller, ())?, 17);
    {
        let context = caller.as_context_mut();
        let state = context.0.transaction_state();
        assert!(
            state.active_transaction().is_some(),
            "nested return lost the outer transaction"
        );
        assert!(
            !state.mutator_segment_active_for_test(),
            "nested ReturningFromWasm retained a segment"
        );
        #[cfg(all(
            not(feature = "transaction-address-offset"),
            not(feature = "transaction-mvcc")
        ))]
        if (tag == 4 || tag == 5) && BORROWS_MAPPED_HOMES {
            assert!(state.table_mutator_backed_off_for_test());
            assert_eq!(state.table_mutator_warm_hits_for_test(), 1);
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
    assert!(
        !caller
            .as_context_mut()
            .0
            .transaction_state()
            .mutator_segment_active_for_test()
    );
    if tag == 3 {
        bail!("probe failure after reentry");
    }
    caller.data_mut().host_entries.push(tag);
    Ok(())
}

#[test]
#[cfg(all(
    not(feature = "transaction-address-offset"),
    not(feature = "transaction-mvcc")
))]
fn native_repeated_read_cast_backs_off_and_next_transaction_warms() -> Result<()> {
    if !BORROWS_MAPPED_HOMES {
        return Ok(());
    }
    let (_directory, mut store, instance) = primed()?;
    let backoff = instance.get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "backoff")?;
    assert_eq!(
        store.transaction_state().table_mutator_warm_hits_for_test(),
        0
    );
    assert_eq!(backoff.call(&mut store, ())?, (17, 17, 17, 17));
    assert_eq!(store.data().host_entries, vec![4, 5]);
    assert_eq!(
        store.transaction_state().table_mutator_warm_hits_for_test(),
        1
    );
    assert_outside(&store)?;

    // A newly activated transaction can build a fresh current-record view.
    let integers = instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&mut store, "integers")?;
    assert_eq!(integers.call(&mut store, 0)?, (17, 17, 1, 0));
    assert!(store.transaction_state().table_mutator_warm_hits_for_test() > 1);
    assert_outside(&store)?;
    Ok(())
}

fn open(path: &Path, create: bool) -> Result<(Store<Observations>, Instance)> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(Collector::Copying);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, Observations::default());
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: path.join("memory"),
        log_path: path.join("log"),
        mode: if create {
            TransactionStorageMode::Create { log_blocks: 32 }
        } else {
            TransactionStorageMode::Open
        },
    });
    components.persistent_collector = [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::ParallelSnapshot,
    ]
    .into_iter()
    .find(|collector| collector.is_available())
    .context("enable a transaction-gc-* collector")?;
    store.configure_transaction_components(&module, &components)?;
    let callback = Func::wrap(&mut store, probe);
    let instance = Instance::new(&mut store, &module, &[callback.into()])?;
    Ok((store, instance))
}

fn primed() -> Result<(tempfile::TempDir, Store<Observations>, Instance)> {
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(directory.path(), true)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
    }
    // Reopen to ensure the getter's receiver is genuinely persistent, not just
    // an allocation still available from the seed transaction's RAM workspace.
    let (store, instance) = open(directory.path(), false)?;
    Ok((directory, store, instance))
}

fn assert_outside(store: &Store<Observations>) -> Result<()> {
    let state = store.transaction_state();
    assert!(state.active_transaction().is_none());
    assert!(
        !state.mutator_segment_active_for_test(),
        "return/unwind retained a mutator segment"
    );
    let live = store
        .as_context()
        .0
        .transaction_region_runtime()
        .source_lease_usage()?
        .map_or(0, |usage| usage.live_leases);
    assert_eq!(live, 0);
    Ok(())
}

#[test]
fn native_integer_backedges_produce_repeated_real_segment_handoffs() -> Result<()> {
    // Segments are granted for borrowed current records; a build that never
    // borrows a mapped home (validated reads) has none to hand off.
    #[cfg(not(feature = "transaction-address-offset"))]
    if !BORROWS_MAPPED_HOMES {
        return Ok(());
    }
    // Offset segments serve the managed read caches, which in-place homes
    // switch off (`IMMUTABLE_VERSION_RECORDS`).
    if crate::runtime::transaction::addressing::SELECTED_IS_OFFSET
        && !crate::runtime::transaction::derived::IMMUTABLE_VERSION_RECORDS
    {
        return Ok(());
    }
    let (_directory, mut store, instance) = primed()?;
    assert_outside(&store)?;
    let integers = instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&mut store, "integers")?;
    let before = store.transaction_state().mutator_handoffs_for_test();
    #[cfg(not(feature = "transaction-address-offset"))]
    let warm_before = store.transaction_state().table_mutator_warm_hits_for_test();
    assert_eq!(integers.call(&mut store, 0)?, (17, 17, 1, 0));
    #[cfg(not(feature = "transaction-address-offset"))]
    assert!(
        store.transaction_state().table_mutator_warm_hits_for_test() > warm_before,
        "reopened current mapped receiver never hit the table mutator cache"
    );
    assert_outside(&store)?;
    let short = store.transaction_state().mutator_handoffs_for_test();
    let short_delta = short - before;
    for _ in 0..2 {
        let start = store.transaction_state().mutator_handoffs_for_test();
        assert_eq!(
            integers.call(&mut store, 4097)?,
            (17, 17, 1, 4097 * 4096 / 2)
        );
        let end = store.transaction_state().mutator_handoffs_for_test();
        // Stronger than >0: entry/exit or one lazy suspension cannot satisfy
        // this. The integer-only body must repeatedly poll and regrant a live
        // segment. Do not couple the test to the exact budget constant (64).
        assert!(
            end - start >= short_delta + 2,
            "no repeated backedge handoffs: short={short_delta}, long={}",
            end - start
        );
        assert_outside(&store)?;
    }
    Ok(())
}

#[test]
fn host_entry_nested_return_trap_and_abort_clear_native_mutator_segments() -> Result<()> {
    let (_directory, mut store, instance) = primed()?;
    let host = instance.get_typed_func::<(), (i32, i32, i32)>(&mut store, "host")?;
    assert_eq!(host.call(&mut store, ())?, (17, 17, 17));
    assert_eq!(store.data().host_entries, vec![1, 2]);
    assert_outside(&store)?;
    let error = instance
        .get_typed_func::<(), ()>(&mut store, "host_error")?
        .call(&mut store, ())
        .unwrap_err();
    assert!(format!("{error:#}").contains("probe failure after reentry"));
    assert_outside(&store)?;
    let trap = instance
        .get_typed_func::<(), ()>(&mut store, "trap")?
        .call(&mut store, ())
        .unwrap_err();
    assert_eq!(
        trap.downcast_ref::<Trap>(),
        Some(&Trap::UnreachableCodeReached)
    );
    assert_outside(&store)?;
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(report.complete);
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "abort")?
            .call(&mut store, ())?,
        7
    );
    assert_outside(&store)?;
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(report.complete);
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "read")?
            .call(&mut store, ())?,
        17
    );
    assert_outside(&store)?;
    Ok(())
}

#[cfg(feature = "async")]
#[tokio::test]
async fn dropped_async_host_callback_releases_mutator_segment() -> Result<()> {
    use std::future::Future;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Poll;

    let directory = tempfile::tempdir()?;
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(Collector::Copying)
        .async_support(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    let reached = Arc::new(AtomicBool::new(false));

    for create in [true, false] {
        let mut store = Store::new(&engine, Observations::default());
        let mut components =
            TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
                memory_path: directory.path().join("memory"),
                log_path: directory.path().join("log"),
                mode: if create {
                    TransactionStorageMode::Create { log_blocks: 32 }
                } else {
                    TransactionStorageMode::Open
                },
            });
        components.persistent_collector = [
            TransactionPersistentCollector::RetainedGraph,
            TransactionPersistentCollector::Reference,
            TransactionPersistentCollector::ParallelSnapshot,
        ]
        .into_iter()
        .find(|collector| collector.is_available())
        .context("enable a transaction-gc-* collector")?;
        store.configure_transaction_components(&module, &components)?;
        let reached_callback = reached.clone();
        let callback = Func::wrap_async(
            &mut store,
            move |mut caller: Caller<'_, Observations>, (_tag,): (i32,)| {
                let reached = reached_callback.clone();
                Box::new(async move {
                    assert!(
                        !caller
                            .as_context_mut()
                            .0
                            .transaction_state()
                            .mutator_segment_active_for_test()
                    );
                    reached.store(true, Ordering::SeqCst);
                    std::future::pending::<()>().await;
                    Ok(())
                })
            },
        );
        let instance = Instance::new_async(&mut store, &module, &[callback.into()]).await?;
        if create {
            instance
                .get_typed_func::<(), ()>(&mut store, "seed")?
                .call_async(&mut store, ())
                .await?;
        } else {
            let host = instance.get_typed_func::<(), (i32, i32, i32)>(&mut store, "host")?;
            let mut call = Box::pin(host.call_async(&mut store, ()));
            std::future::poll_fn(|cx| {
                assert!(matches!(call.as_mut().poll(cx), Poll::Pending));
                Poll::Ready(())
            })
            .await;
            assert!(reached.load(Ordering::SeqCst));
            drop(call);
            assert_outside(&store)?;
        }
    }
    Ok(())
}
