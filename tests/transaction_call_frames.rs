#![cfg(all(feature = "transaction", unix))]

use wasmtime::_internal::transaction_persistence::reopen_and_recover_file_backed_region;
use wasmtime::{
    Caller, Collector, Config, Engine, Func, Instance, Module, OwnedTransactionAnyRef, Store,
    TransactionAnyRef,
};

/// Recovers a byte copy of the durable log, as a restart after a crash at this
/// point would. The live Store keeps execution ownership of the original files,
/// which rejects recovering them in place.
fn recover_crash_image(
    log: &std::path::Path,
) -> wasmtime::Result<wasmtime::_internal::transaction_persistence::TransactionPersistenceRecoveredRegion>
{
    let directory = tempfile::tempdir()?;
    let image = directory.path().join("log");
    std::fs::copy(log, &image)?;
    reopen_and_recover_file_backed_region(&image)
}

#[test]
fn ordinary_cross_module_tail_target_finishes_transferred_transaction() -> wasmtime::Result<()> {
    let source = r#"
        (module
          (import "other" "identity" (func $identity (param i32) (result i32)))
          (type $Node (tstruct (field i32)))
          (pglobal $counter (mut (tref null $Node)) (tref.null $Node))
          (tfunc (export "run") (result i32)
            (tglobal.set $counter (tstruct.new $Node (i32.const 42)))
            (return_call $identity (i32.const 41)))
          (tfunc (export "read") (result i32)
            (tstruct.get $Node 0 (tref.cast_read (tglobal.get $counter))))
          (func (export "rollback")
            (tblock
              ((tglobal.set $counter (tstruct.new $Node (i32.const 99)))
               (tfail (i32.const 0)))
              (else (drop)))))
    "#;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .wasm_tail_call(true)
            .collector(collector)
            .retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, source)?;
        let directory = tempfile::tempdir()?;
        let memory = directory.path().join("memory");
        let log = directory.path().join("log");
        let other = Module::new(
            &engine,
            "(module (func (export \"identity\") (param i32) (result i32) (local.get 0)))",
        )?;
        let mut store = Store::new(&engine, ());
        let other_instance = Instance::new(&mut store, &other, &[])?;
        let identity = other_instance.get_func(&mut store, "identity").unwrap();
        let instance = Instance::new(&mut store, &module, &[identity.into()])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "run")?
                .call(&mut store, ())?,
            41
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "rollback")?
            .call(&mut store, ())?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "read")?
                .call(&mut store, ())?,
            42
        );
        drop(store);
        let mut durable = Store::new(&engine, ());
        durable.create_transaction_storage(&module, &memory, &log, 64)?;
        let identity = Func::wrap(&mut durable, |value: i32| value);
        let instance = Instance::new(&mut durable, &module, &[identity.into()])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut durable, "run")?
                .call(&mut durable, ())?,
            41
        );
        instance
            .get_typed_func::<(), ()>(&mut durable, "rollback")?
            .call(&mut durable, ())?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut durable, "read")?
                .call(&mut durable, ())?,
            42
        );
        drop(durable);
        let reopened_engine = Engine::new(&config)?;
        let module = Module::new(&reopened_engine, source)?;
        let mut reopened = Store::new(&reopened_engine, ());
        reopened.open_transaction_storage(&module, &memory, &log)?;
        let identity = Func::wrap(&mut reopened, |value: i32| value);
        let recovered = Instance::new(&mut reopened, &module, &[identity.into()])?;
        assert_eq!(
            recovered
                .get_typed_func::<(), i32>(&mut reopened, "read")?
                .call(&mut reopened, ())?,
            42
        );
    }
    Ok(())
}

const CALL_ROUTES: &[(&str, bool, &str)] = &[
    (
        "direct",
        false,
        "(call $target (local.get 0) (local.get 1))",
    ),
    (
        "indirect",
        false,
        "(call_indirect $table (type $signature) (local.get 0) (local.get 1) (i32.const 0))",
    ),
    (
        "reference",
        false,
        "(call_ref $signature (local.get 0) (local.get 1) (ref.func $target))",
    ),
    (
        "tail_direct",
        false,
        "(return_call $target (local.get 0) (local.get 1))",
    ),
    (
        "tail_indirect",
        false,
        "(return_call_indirect $table (type $signature) (local.get 0) (local.get 1) (i32.const 0))",
    ),
    (
        "tail_reference",
        false,
        "(return_call_ref $signature (local.get 0) (local.get 1) (ref.func $target))",
    ),
    (
        "transaction_direct",
        true,
        "(tcall $target (local.get 0) (local.get 1))",
    ),
    (
        "transaction_indirect",
        true,
        "(tcall_indirect flags=0 $table (type $signature) (local.get 0) (local.get 1) (i32.const 0))",
    ),
    (
        "transaction_reference",
        true,
        "(tcall_ref $signature (local.get 0) (local.get 1) (tref.tfunc $target))",
    ),
    (
        "transaction_tail_direct",
        true,
        "(return_tcall $target (local.get 0) (local.get 1))",
    ),
    (
        "transaction_tail_indirect",
        true,
        "(return_tcall_indirect flags=0 $table (type $signature) (local.get 0) (local.get 1) (i32.const 0))",
    ),
    (
        "transaction_tail_reference",
        true,
        "(return_tcall_ref $signature (local.get 0) (local.get 1) (tref.tfunc $target))",
    ),
];

const TRANSACTION_TABLE_ROUTES: &[(&str, bool, &str)] = &[
    (
        "transaction_table",
        true,
        "(tcall_indirect $transaction_table (type $signature) (local.get 0) (local.get 1) (i32.const 0))",
    ),
    (
        "transaction_table_tail",
        true,
        "(return_tcall_indirect $transaction_table (type $signature) (local.get 0) (local.get 1) (i32.const 0))",
    ),
];

fn call_frame_module(
    transactional: bool,
    invocation: &str,
    transactional_dispatch: bool,
) -> String {
    let target_body = r#"
        (local.set $root (tstruct.new $Node (i32.const 42) (tref.null $Node) (tref.null $References)))
        (local.set $child (tstruct.new $Node (i32.const 43) (local.get $root) (tref.null $References)))
        (tstruct.set $Node $next (tref.cast_write (local.get $root)) (local.get $child))
        (tstruct.set $Node $references (tref.cast_write (local.get $root))
          (tarray.new_fixed $References 3 (local.get $root) (local.get $child) (local.get $child)))
        (tstruct.set $Node $value (tref.cast_write (local.get 0)) (i32.const 11))
        (call $collect)
        (if (local.get 1)
          (then (tcall $observe (local.get $root)) (tfail (i32.const 7))))
        (local.get $root)
    "#;
    let kind = if transactional { "tfunc" } else { "func" };
    let dispatch_kind = if transactional_dispatch {
        "tfunc"
    } else {
        "func"
    };
    let dispatch_call = if transactional_dispatch {
        "tcall"
    } else {
        "call"
    };
    let bridge = if transactional_dispatch && invocation.contains("flags=0") {
        format!(
            "(func $indirect_bridge (param (tref null $Node) i32) (result (tref null $Node)) {invocation})"
        )
    } else {
        String::new()
    };
    let invocation = if bridge.is_empty() {
        invocation
    } else if invocation.starts_with("(return_") {
        "(return_call $indirect_bridge (local.get 0) (local.get 1))"
    } else {
        "(call $indirect_bridge (local.get 0) (local.get 1))"
    };
    let table = if invocation.contains("$transaction_table") {
        "(ttable $transaction_table 1 tfuncref) (telem (ttable $transaction_table) (i32.const 0) tfuncref (tref.tfunc $target))"
    } else if transactional {
        "(table $table 1 tfuncref) (elem (i32.const 0) tfuncref (tref.tfunc $target))"
    } else {
        "(table $table 1 funcref) (elem (i32.const 0) func $target)"
    };
    let body = if transactional {
        target_body.to_owned()
    } else {
        format!(
            "(tblock (result (tref null $Node)) ({target_body}) (else (drop) (tref.null $Node)))"
        )
    };
    format!(
        r#"
        (module
          (import "host" "collect" (func $collect))
          (tfunc $observe (import "host" "observe") (param (tref null tany)))
          (rec
            (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))
              (field $references (mut (tref null $References)))))
            (type $References (tarray (mut (tref null $Node)))))
          (type $signature ({kind} (param (tref null $Node) i32) (result (tref null $Node))))
          {table}
          (telem declare tfunc $seed $read $graph)
          ({kind} $target (type $signature)
            (local $root (tref null $Node))
            (local $child (tref null $Node))
            {body})
          {bridge}
          ({dispatch_kind} $dispatch (param (tref null $Node) i32) (result (tref null $Node))
            {invocation})
          (tfunc $seed (param i32) (result (tref null $Node))
            (tstruct.new $Node (local.get 0) (tref.null $Node) (tref.null $References)))
          (tfunc $read (export "read") (param (tref null $Node)) (result i32)
            (if (result i32) (tref.is_null (local.get 0))
              (then (i32.const -1))
              (else (tstruct.get $Node $value (tref.cast_read (local.get 0))))))
          (tfunc $graph (param (tref null $Node)) (result i32 i32)
            (local $child (tref null $Node))
            (local $references (tref null read $References))
            (if (result i32 i32) (tref.is_null (local.get 0))
              (then (i32.const -1) (i32.const 1))
              (else
                (local.set $child (tstruct.get $Node $next (tref.cast_read (local.get 0))))
                (local.set $references (tref.cast_read (tstruct.get $Node $references (tref.cast_read (local.get 0)))))
                (tstruct.get $Node $value (tref.cast_read (local.get $child)))
                (i32.and
                  (tref.eq (local.get 0) (tstruct.get $Node $next (tref.cast_read (local.get $child))))
                  (i32.and
                    (tref.eq (local.get 0) (tarray.get $References (local.get $references) (i32.const 0)))
                    (i32.and
                      (tref.eq (local.get $child) (tarray.get $References (local.get $references) (i32.const 1)))
                      (tref.eq (local.get $child) (tarray.get $References (local.get $references) (i32.const 2)))))))))
          (func (export "owned") (param $abort i32) (result i32 i32 i32 i32 i32 i32)
            (local $argument (tref null $Node))
            (local $caller_only (tref null $Node))
            (local $returned (tref null $Node))
            (local $operand_value i32)
            (local.set $argument (tcall $seed (i32.const 10)))
            (local.set $caller_only (tcall $seed (i32.const 88)))
            (tcall $seed (i32.const 77))
            (ttry (result (tref null $Node))
              (({dispatch_call} $dispatch (local.get $argument) (local.get $abort)))
              (else (drop) (tref.null $Node)))
            (local.set $returned)
            (call $collect)
            (tcall $read)
            (local.set $operand_value)
            (local.get $operand_value)
            (tcall $read (local.get $caller_only))
            (tcall $read (local.get $argument))
            (tcall $read (local.get $returned))
            (tcall $graph (local.get $returned)))
          (func (export "joined") (param $abort i32) (result i32 i32 i32 i32 i32 i32 i32)
            (local $argument (tref null $Node))
            (local $caller_only (tref null $Node))
            (local $returned (tref null $Node))
            (local $writer (tref null write $Node))
            (local $reader (tref null read $Node))
            (local $operand_value i32)
            (local.set $argument (tcall $seed (i32.const 10)))
            (tblock
              ((local.set $caller_only (tcall $seed (i32.const 88)))
               (local.set $writer (tref.cast_write (local.get $caller_only)))
               (local.set $reader (local.get $writer))
               (tcall $seed (i32.const 77))
               ({dispatch_call} $dispatch (local.get $argument) (local.get $abort))
               (local.set $returned)
               (call $collect)
               (tcall $read)
               (local.set $operand_value)
               (if (i32.ne (tstruct.get $Node $value (local.get $reader)) (i32.const 88))
                 (then unreachable))
               (tstruct.set $Node $value (local.get $writer) (i32.const 89)))
              (else (drop)))
            (call $collect)
            (local.get $operand_value)
            (tcall $read (local.get $caller_only))
            (tcall $read (local.get $argument))
            (tcall $read (local.get $returned))
            (tcall $graph (local.get $returned))
            (i32.and (tref.is_null (local.get $reader)) (tref.is_null (local.get $writer)))))
        "#
    )
}

#[test]
fn caller_frames_preserve_volatile_graphs_and_transaction_authority() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .wasm_tail_call(true)
                .collector(collector)
                .retain_wasm_bytecode(true);
            let engine = Engine::new(&config)?;
            for &(route, transactional, invocation) in
                CALL_ROUTES.iter().chain(TRANSACTION_TABLE_ROUTES)
            {
                if durable && invocation.contains("$transaction_table") {
                    continue;
                }
                for transactional_dispatch in [false, true] {
                    let source =
                        call_frame_module(transactional, invocation, transactional_dispatch);
                    let module = Module::new(&engine, &source)
                    .map_err(|error| error.context(format!("route {route}, transactional_dispatch={transactional_dispatch}: compilation")))?;
                    let directory = tempfile::tempdir()?;
                    let memory = directory.path().join("memory");
                    let log = directory.path().join("log");
                    let mut store = Store::new(&engine, None::<OwnedTransactionAnyRef>);
                    if durable {
                        store.create_transaction_storage(&module, &memory, &log, 64)?;
                    }
                    let collect = Func::wrap(
                        &mut store,
                        |mut caller: Caller<'_, Option<OwnedTransactionAnyRef>>| caller.gc(None),
                    );
                    let observe = Func::wrap(
                        &mut store,
                        |mut caller: Caller<'_, Option<OwnedTransactionAnyRef>>,
                         reference: Option<TransactionAnyRef>|
                         -> wasmtime::Result<()> {
                            let reference = reference
                                .map(|reference| reference.to_owned_rooted(&mut caller))
                                .transpose()?;
                            *caller.data_mut() = reference;
                            Ok(())
                        },
                    );
                    let instance =
                        Instance::new(&mut store, &module, &[collect.into(), observe.into()])?;
                    let read =
                        instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "read")?;
                    let owned = instance.get_typed_func::<i32, (i32, i32, i32, i32, i32, i32)>(
                        &mut store, "owned",
                    )?;
                    let joined = instance
                        .get_typed_func::<i32, (i32, i32, i32, i32, i32, i32, i32)>(
                            &mut store, "joined",
                        )?;
                    for abort in [0, 1, 0, 1] {
                        let expected = if abort == 0 {
                            (77, 88, 11, 42, 43, 1)
                        } else {
                            (77, 88, 10, -1, -1, 1)
                        };
                        assert_eq!(owned.call(&mut store, abort)
                        .map_err(|error| error.context(format!("route {route}, transactional_dispatch={transactional_dispatch}, owned, abort={abort}, collector={collector:?}, durable={durable}")))?, expected, "route {route}, transactional_dispatch={transactional_dispatch}, owned, abort={abort}");
                        if abort != 0 {
                            let invalid = store.data().clone().unwrap().to_rooted(&mut store)?;
                            let error = read.call(&mut store, invalid).unwrap_err();
                            assert!(
                                format!("{error:#}")
                                    .contains("unknown transaction object reference handle"),
                                "route {route}, owned: {error:#}"
                            );
                        }
                        let expected = if abort == 0 {
                            (77, 89, 11, 42, 43, 1, 1)
                        } else {
                            (0, -1, 10, -1, -1, 1, 1)
                        };
                        assert_eq!(joined.call(&mut store, abort)
                        .map_err(|error| error.context(format!("route {route}, transactional_dispatch={transactional_dispatch}, joined, abort={abort}, collector={collector:?}, durable={durable}")))?, expected, "route {route}, transactional_dispatch={transactional_dispatch}, joined, abort={abort}");
                        if abort != 0 {
                            let invalid = store.data().clone().unwrap().to_rooted(&mut store)?;
                            let error = read.call(&mut store, invalid).unwrap_err();
                            assert!(
                                format!("{error:#}")
                                    .contains("unknown transaction object reference handle"),
                                "route {route}, joined: {error:#}"
                            );
                        }
                        store.gc(None)?;
                        if durable {
                            let recovered = recover_crash_image(&log)?;
                            assert!(recovered.root_object_ids.is_empty(), "route {route}");
                            assert!(recovered.object_winners.is_empty(), "route {route}");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn host_tail_results_retain_fresh_joined_allocations() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .wasm_tail_call(true)
                .collector(collector)
                .retain_wasm_bytecode(true);
            let engine = Engine::new(&config)?;
            for ((route, transactional, invocation), dynamic) in CALL_ROUTES
                .iter()
                .flat_map(|route| [false, true].map(move |dynamic| (*route, dynamic)))
            {
                let kind = if transactional { "tfunc" } else { "func" };
                let source = format!(
                    r#"
                    (module
                      (type $Node (tstruct (field i32)))
                      (type $signature ({kind} (param (tref null tany) i32) (result (tref null tany))))
                      ({kind} $target (import "host" "make") (type $signature))
                      (table $table 1 {reference_type})
                      (elem (i32.const 0) {element})
                      (func $bridge (param (tref null tany) i32) (result (tref null tany))
                        {invocation})
                      (tfunc $forward (param (tref null tany) i32) (result (tref null tany))
                        (return_call $bridge (local.get 0) (local.get 1)))
                      (tfunc (export "seed") (result (tref tany))
                        (tstruct.new $Node (i32.const 42)))
                      (func (export "run") (result i32)
                        (local $result (tref null $Node))
                        (local.set $result (tref.cast (tref null $Node)
                          (tcall $forward (tref.null tany) (i32.const 0))))
                        (tblock (result i32)
                          ((tstruct.get $Node 0 (tref.cast_read (local.get $result))))
                          (else (drop) (i32.const -1)))))
                    "#,
                    reference_type = if transactional { "tfuncref" } else { "funcref" },
                    element = if transactional {
                        "tfuncref (tref.tfunc $target)"
                    } else {
                        "func $target"
                    },
                );
                let module = Module::new(&engine, source)?;
                let directory = tempfile::tempdir()?;
                let log = directory.path().join("log");
                let mut store = Store::new(&engine, ());
                if durable {
                    store.create_transaction_storage(
                        &module,
                        directory.path().join("memory"),
                        &log,
                        64,
                    )?;
                }
                let make = Func::wrap(
                    &mut store,
                    |mut caller: Caller<'_, ()>,
                     _argument: Option<TransactionAnyRef>,
                     _abort: i32|
                     -> wasmtime::Result<Option<TransactionAnyRef>> {
                        let seed = caller
                            .get_export("seed")
                            .unwrap()
                            .into_func()
                            .unwrap()
                            .typed::<(), TransactionAnyRef>(&caller)?;
                        let reference = seed.call(&mut caller, ())?;
                        caller.gc(None)?;
                        Ok(Some(reference))
                    },
                );
                let make = if dynamic {
                    let signature = make.ty(&store);
                    Func::new(&mut store, signature, |mut caller, _params, results| {
                        let seed = caller.get_export("seed").unwrap().into_func().unwrap();
                        seed.call(&mut caller, &[], results)?;
                        caller.gc(None)?;
                        Ok(())
                    })
                } else {
                    make
                };
                let instance = Instance::new(&mut store, &module, &[make.into()])?;
                let run = instance.get_typed_func::<(), i32>(&mut store, "run")?;
                assert_eq!(
                    run.call(&mut store, ())
                        .map_err(|error| error.context(format!(
                            "host route {route}, dynamic={dynamic}, collector={collector:?}, durable={durable}"
                        )))?,
                    42
                );
                if durable {
                    assert!(
                        recover_crash_image(&log)?
                            .object_winners
                            .is_empty(),
                        "host route {route}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn structured_frame_exits_preserve_results_and_clear_authority() -> wasmtime::Result<()> {
    let exits = [
        ("fallthrough", ""),
        ("branch", "(br $tx (local.get $object))"),
        (
            "conditional",
            "(br_if $tx (local.get $object) (i32.const 1)) (drop)",
        ),
        (
            "conditional_fallthrough",
            "(br_if $tx (local.get $object) (i32.const 0)) (drop)",
        ),
        (
            "table",
            "(br_table $tx $outer (local.get $object) (i32.const 0))",
        ),
        (
            "table_default",
            "(br_table $tx $outer (local.get $object) (i32.const 1))",
        ),
        ("outer", "(br $outer (local.get $object))"),
        ("return", "(return (local.get $object))"),
    ];
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .collector(collector)
                .retain_wasm_bytecode(true);
            let engine = Engine::new(&config)?;
            for (name, exit) in exits {
                let source = format!(
                    r#"
                    (module
                      (import "host" "collect" (func $collect))
                      (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))))
                      (func $allocate (param $abort i32) (result (tref null $Node))
                        (local $object (tref null $Node))
                        (local $escaped (tref null $Node))
                        (local $writer (tref null write $Node))
                        (local $reader (tref null read $Node))
                        (local.set $escaped
                          (block $outer (result (tref null $Node))
                            (tblock $tx (result (tref null $Node))
                              ((local.set $object (local.tee $writer
                                (tstruct.new $Node (i32.const 42) (tref.null $Node))))
                               (local.set $reader (local.get $writer))
                               (tstruct.set $Node $next (local.get $writer) (local.get $object))
                               (call $collect)
                               (if (local.get $abort) (then (tfail (i32.const 0))))
                               {exit}
                               (local.get $object))
                              (else (drop) (tref.null $Node)))))
                        (if (i32.eqz (i32.and (tref.is_null (local.get $writer)) (tref.is_null (local.get $reader))))
                          (then unreachable))
                        (local.get $escaped))
                      (tfunc $inspect (param (tref null $Node)) (result i32 i32)
                        (tstruct.get $Node $value (tref.cast_read (local.get 0)))
                        (tref.eq (local.get 0) (tstruct.get $Node $next (tref.cast_read (local.get 0)))))
                      (func (export "run") (param $abort i32) (result i32 i32 i32 i32)
                        (local $anchor (tref null $Node))
                        (local $other (tref null $Node))
                        (local.set $anchor (call $allocate (i32.const 0)))
                        (local.get $anchor)
                        (call $allocate (local.get $abort))
                        (local.set $other)
                        (call $collect)
                        (tref.eq (local.get $anchor))
                        (tcall $inspect (local.get $anchor))
                        (tref.is_null (local.get $other))))
                    "#
                );
                let module = Module::new(&engine, source)?;
                let directory = tempfile::tempdir()?;
                let log = directory.path().join("log");
                let mut store = Store::new(&engine, ());
                if durable {
                    store.create_transaction_storage(
                        &module,
                        directory.path().join("memory"),
                        &log,
                        64,
                    )?;
                }
                let collect = Func::wrap(&mut store, |mut caller: Caller<'_, ()>| caller.gc(None));
                let instance = Instance::new(&mut store, &module, &[collect.into()])?;
                let run =
                    instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&mut store, "run")?;
                for abort in [0, 1, 0] {
                    assert_eq!(run.call(&mut store, abort)
                        .map_err(|error| error.context(format!("exit {name}, abort={abort}, collector={collector:?}, durable={durable}")))?,
                        (1, 42, 1, abort), "exit {name}, abort={abort}");
                    if durable {
                        assert!(
                            recover_crash_image(&log)?
                                .object_winners
                                .is_empty(),
                            "exit {name}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn permission_results_require_reacquisition_and_stale_locals_cannot_access_objects()
-> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .collector(collector)
            .retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        for invocation in [
            "(tcall $make)",
            "(tcall_ref $signature (tref.tfunc $make))",
            "(tcall_indirect flags=0 $table (type $signature) (i32.const 0))",
        ] {
            let source = format!(
                r#"
                (module
                  (type $Node (tstruct (field (mut i32))))
                  (type $signature (tfunc (result (tref null write $Node))))
                  (tfunc $make (type $signature) (tstruct.new $Node (i32.const 42)))
                  (table $table 1 tfuncref)
                  (elem (i32.const 0) tfuncref (tref.tfunc $make))
                  (func
                    (local $writer (tref null write $Node))
                    (local.set $writer {invocation})))
                "#
            );
            let error = Module::new(&engine, source).unwrap_err();
            assert!(
                format!("{error:#}").contains("type mismatch"),
                "{invocation}: {error:#}"
            );
        }
        let source = r#"
            (module
              (type $Node (tstruct (field $value (mut i32))))
              (func $use_parameters (param $writer (tref null write $Node))
                (param $reader (tref null read $Node))
                (tblock
                  ((if (i32.ne (tstruct.get $Node $value (local.get $reader)) (i32.const 42)) (then unreachable))
                   (tstruct.set $Node $value (local.get $writer) (i32.const 43)))
                  (else (drop) unreachable)))
              (func (export "joined_parameters") (result i32 i32)
                (local $object (tref null $Node))
                (local $writer (tref null write $Node))
                (local $reader (tref null read $Node))
                (tblock
                  ((local.set $object (local.tee $writer (tstruct.new $Node (i32.const 42))))
                   (local.set $reader (local.get $writer))
                   (call $use_parameters (local.get $writer) (local.get $reader))
                   (tstruct.set $Node $value (local.get $writer) (i32.const 44)))
                  (else (drop) unreachable))
                (i32.and (tref.is_null (local.get $writer)) (tref.is_null (local.get $reader)))
                (tblock (result i32)
                  ((tstruct.get $Node $value (tref.cast_read (local.get $object))))
                  (else (drop) (i32.const -1))))
              (func (export "stale_writer")
                (local $object (tref null $Node))
                (local $writer (tref null write $Node))
                (tblock
                  ((local.set $object (local.tee $writer (tstruct.new $Node (i32.const 42)))))
                  (else (drop) unreachable))
                (tblock
                  ((tstruct.set $Node $value (local.get $writer) (i32.const 99)))
                  (else (drop) unreachable)))
              (func (export "stale_reader") (result i32)
                (local $object (tref null $Node))
                (local $reader (tref null read $Node))
                (tblock
                  ((local.set $object (tstruct.new $Node (i32.const 42)))
                   (local.set $reader (tref.cast_read (local.get $object))))
                  (else (drop) unreachable))
                (tblock (result i32)
                  ((tstruct.get $Node $value (local.get $reader)))
                  (else (drop) (i32.const -1)))))
        "#;
        let module = Module::new(&engine, source)?;
        for durable in [false, true] {
            let directory = tempfile::tempdir()?;
            let log = directory.path().join("log");
            let mut store = Store::new(&engine, ());
            if durable {
                store.create_transaction_storage(
                    &module,
                    directory.path().join("memory"),
                    &log,
                    64,
                )?;
            }
            let instance = Instance::new(&mut store, &module, &[])?;
            assert_eq!(
                instance
                    .get_typed_func::<(), (i32, i32)>(&mut store, "joined_parameters")?
                    .call(&mut store, ())?,
                (1, 44)
            );
            let writer = instance.get_typed_func::<(), ()>(&mut store, "stale_writer")?;
            let reader = instance.get_typed_func::<(), i32>(&mut store, "stale_reader")?;
            for error in [
                writer.call(&mut store, ()).unwrap_err(),
                reader.call(&mut store, ()).unwrap_err(),
            ] {
                assert!(format!("{error:#}").contains("null"), "{error:#}");
            }
            assert_eq!(
                instance
                    .get_typed_func::<(), (i32, i32)>(&mut store, "joined_parameters")?
                    .call(&mut store, ())?,
                (1, 44)
            );
            if durable {
                assert!(
                    recover_crash_image(&log)?
                        .object_winners
                        .is_empty()
                );
            }
        }
    }
    Ok(())
}

#[test]
fn mixed_ordinary_transactional_tail_chain_keeps_owner_without_growing_frames()
-> wasmtime::Result<()> {
    let source = r#"
        (module
          (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))))
          (func $bridge (param (tref null $Node) i32) (result (tref null $Node))
            (return_tcall $recur (local.get 0) (local.get 1)))
          (tfunc $recur (param (tref null $Node) i32) (result (tref null $Node))
            (if (result (tref null $Node)) (i32.eqz (local.get 1))
              (then (local.get 0))
              (else (return_call $bridge (local.get 0) (i32.sub (local.get 1) (i32.const 1))))))
          (tfunc $entry (result (tref null $Node))
            (local $object (tref null write $Node))
            (local.set $object (tstruct.new $Node (i32.const 42) (tref.null $Node)))
            (tstruct.set $Node $next (local.get $object) (local.get $object))
            (return_call $bridge (local.get $object) (i32.const 10000)))
          (tfunc $read (param (tref null $Node)) (result i32)
            (tstruct.get $Node $value (tref.cast_read (local.get 0))))
          (func (export "owned") (result i32)
            (tcall $entry)
            (tcall $read))
          (func (export "joined") (result i32 i32 i32 i32)
            (local $caller_only (tref null $Node))
            (local $result (tref null $Node))
            (local $writer (tref null write $Node))
            (local $cycle i32)
            (tblock
              ((local.set $caller_only (local.tee $writer
                (tstruct.new $Node (i32.const 88) (tref.null $Node))))
               (local.set $result (tcall $entry))
               (tstruct.set $Node $value (local.get $writer) (i32.const 89))
               (local.set $cycle (tref.eq (local.get $result)
                 (tstruct.get $Node $next (tref.cast_read (local.get $result))))))
              (else (drop) unreachable))
            (tref.is_null (local.get $writer))
            (tcall $read (local.get $caller_only))
            (tcall $read (local.get $result))
            (local.get $cycle)))
    "#;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .wasm_tail_call(true)
                .max_wasm_stack(32 * 1024)
                .collector(collector)
                .retain_wasm_bytecode(true);
            let engine = Engine::new(&config)?;
            let module = Module::new(&engine, source)?;
            let directory = tempfile::tempdir()?;
            let log = directory.path().join("log");
            let mut store = Store::new(&engine, ());
            if durable {
                store.create_transaction_storage(
                    &module,
                    directory.path().join("memory"),
                    &log,
                    64,
                )?;
            }
            let instance = Instance::new(&mut store, &module, &[])?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut store, "owned")?
                    .call(&mut store, ())?,
                42
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "joined")?
                    .call(&mut store, ())?,
                (1, 89, 42, 1)
            );
            store.gc(None)?;
            if durable {
                assert!(
                    recover_crash_image(&log)?
                        .object_winners
                        .is_empty()
                );
            }
        }
    }
    Ok(())
}

#[test]
fn failed_call_and_tail_targets_abort_graphs_and_clear_pending_ownership() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .wasm_tail_call(true)
                .retain_wasm_bytecode(true)
                .collector(collector);
            let engine = Engine::new(&config)?;
            for &(route, transactional, invocation) in CALL_ROUTES {
                for failure in ["target_trap", "null", "signature", "bounds"] {
                    if failure != "target_trap" && !invocation.contains("indirect") {
                        if failure != "null" || !invocation.contains("_ref") {
                            continue;
                        }
                    }
                    let invocation = match failure {
                        "null" if invocation.contains("indirect") => {
                            invocation.replace("(i32.const 0)", "(i32.const 1)")
                        }
                        "null" if transactional => {
                            invocation.replace("(tref.tfunc $target)", "(tref.null $signature)")
                        }
                        "null" => invocation.replace("(ref.func $target)", "(ref.null $signature)"),
                        "signature" => invocation.replace("(i32.const 0)", "(i32.const 2)"),
                        "bounds" => invocation.replace("(i32.const 0)", "(i32.const 3)"),
                        _ => invocation.to_owned(),
                    };
                    let kind = if transactional { "tfunc" } else { "func" };
                    let target = r#"
                        (tstruct.set $Node 0 (tref.cast_write (local.get 0)) (i32.const 88))
                        (tcall $observe (tstruct.new $Node (i32.const 77)))
                        unreachable
                    "#;
                    let target = if transactional {
                        target.to_owned()
                    } else {
                        format!(
                            "(tblock (result (tref null $Node)) ({target}) (else (drop) unreachable))"
                        )
                    };
                    let source = format!(
                        r#"
                        (module
                          (tfunc $observe (import "host" "observe") (param (tref tany)))
                          (type $Node (tstruct (field (mut i32))))
                          (type $signature ({kind} (param (tref null $Node) i32)
                            (result (tref null $Node))))
                          (table $table 3 {reference_type})
                          (elem (i32.const 0) {target_element})
                          (elem (i32.const 2) {wrong_element})
                          ({kind} $wrong (param i64) (result (tref null $Node)) (tref.null $Node))
                          ({kind} $target (type $signature) {target})
                          (func $bridge (type $ordinary_signature) {invocation})
                          (type $ordinary_signature (func (param (tref null $Node) i32)
                            (result (tref null $Node))))
                          (pglobal $root (mut (tref null $Node)) (tref.null $Node))
                          (tfunc (export "make") (result (tref $Node))
                            (local $original (tref $Node))
                            (local.set $original (tstruct.new $Node (i32.const 42)))
                            (tglobal.set $root (local.get $original))
                            (local.get $original))
                          (tfunc $run (param (tref null $Node)) (result (tref null $Node))
                            (tstruct.set $Node 0 (tref.cast_write (local.get 0)) (i32.const 99))
                            (tglobal.set $root (tstruct.new $Node (i32.const 66)))
                            (return_call $bridge (local.get 0) (i32.const 0)))
                          (func (export "owned") (param (tref null $Node))
                            (drop (tcall $run (local.get 0))))
                          (func (export "joined") (param (tref null $Node))
                            (tblock ((drop (tcall $run (local.get 0)))) (else (drop))))
                          (tfunc (export "read") (param (tref null $Node)) (result i32)
                            (tstruct.get $Node 0 (tref.cast_read (local.get 0))))
                          (tfunc (export "root_is") (param (tref null $Node)) (result i32)
                            (tref.eq (tglobal.get $root) (local.get 0)))
                          (tfunc (export "advance") (param (tref null $Node))
                            (tstruct.set $Node 0 (tref.cast_write (local.get 0))
                              (i32.add (tstruct.get $Node 0 (tref.cast_read (local.get 0)))
                                (i32.const 1)))))
                        "#,
                        reference_type = if transactional { "tfuncref" } else { "funcref" },
                        target_element = if transactional {
                            "tfuncref (tref.tfunc $target)"
                        } else {
                            "func $target"
                        },
                        wrong_element = if transactional {
                            "tfuncref (tref.tfunc $wrong)"
                        } else {
                            "func $wrong"
                        },
                    );
                    let context = format!(
                        "route={route}, failure={failure}, collector={collector:?}, durable={durable}"
                    );
                    let module = Module::new(&engine, source)
                        .map_err(|error| error.context(context.clone()))?;
                    let directory = tempfile::tempdir()?;
                    let log = directory.path().join("log");
                    let mut store = Store::new(&engine, None::<OwnedTransactionAnyRef>);
                    if durable {
                        store.create_transaction_storage(
                            &module,
                            directory.path().join("memory"),
                            &log,
                            64,
                        )?;
                    }
                    let observe = Func::wrap(
                        &mut store,
                        |mut caller: Caller<'_, Option<OwnedTransactionAnyRef>>,
                         reference: TransactionAnyRef|
                         -> wasmtime::Result<()> {
                            let reference = reference.to_owned_rooted(&mut caller)?;
                            *caller.data_mut() = Some(reference);
                            caller.gc(None)
                        },
                    );
                    let instance = Instance::new(&mut store, &module, &[observe.into()])?;
                    let original = instance
                        .get_typed_func::<(), TransactionAnyRef>(&mut store, "make")?
                        .call(&mut store, ())?;
                    let read =
                        instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "read")?;
                    let root_is =
                        instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "root_is")?;
                    let advance =
                        instance.get_typed_func::<TransactionAnyRef, ()>(&mut store, "advance")?;
                    let roots = if durable {
                        Some(recover_crash_image(&log)?.root_object_ids)
                    } else {
                        None
                    };
                    for (attempt, export) in ["owned", "joined", "owned", "joined"]
                        .into_iter()
                        .enumerate()
                    {
                        *store.data_mut() = None;
                        let run =
                            instance.get_typed_func::<TransactionAnyRef, ()>(&mut store, export)?;
                        let error = run.call(&mut store, original).unwrap_err();
                        let expected = match failure {
                            "target_trap" => wasmtime::Trap::UnreachableCodeReached,
                            "signature" => wasmtime::Trap::BadSignature,
                            "bounds" => wasmtime::Trap::TableOutOfBounds,
                            "null" if invocation.contains("indirect") => {
                                wasmtime::Trap::IndirectCallToNull
                            }
                            "null" => wasmtime::Trap::NullReference,
                            _ => unreachable!(),
                        };
                        assert_eq!(
                            error.downcast_ref::<wasmtime::Trap>(),
                            Some(&expected),
                            "{context}, {export}: {error:#}"
                        );
                        store.gc(None)?;
                        if failure == "target_trap" {
                            let captured = store
                                .data()
                                .clone()
                                .expect("target was reached")
                                .to_rooted(&mut store)?;
                            let error = read.call(&mut store, captured).unwrap_err();
                            assert!(
                                format!("{error:#}")
                                    .contains("unknown transaction object reference handle"),
                                "{context}: {error:#}"
                            );
                        } else {
                            assert!(store.data().is_none(), "{context}: target must not run");
                        }
                        assert_eq!(
                            read.call(&mut store, original)?,
                            42 + attempt as i32,
                            "{context}, {export}"
                        );
                        assert_eq!(
                            root_is.call(&mut store, original)?,
                            1,
                            "{context}, {export}"
                        );
                        advance.call(&mut store, original)?;
                        assert_eq!(
                            read.call(&mut store, original)?,
                            43 + attempt as i32,
                            "{context}, {export}: subsequent owner"
                        );
                        if let Some(roots) = &roots {
                            let recovered = recover_crash_image(&log)?;
                            assert_eq!(&recovered.root_object_ids, roots, "{context}");
                            assert_eq!(recovered.object_winners.len(), 1, "{context}");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
