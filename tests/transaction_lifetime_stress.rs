#![cfg(all(feature = "transaction", unix))]

use wasmtime::_internal::transaction_persistence::reopen_and_recover_file_backed_region;
use wasmtime::{
    Caller, Collector, Config, Engine, Func, Instance, Module, OptLevel, OwnedTransactionAnyRef,
    Store, TransactionAnyRef, TransactionPersistentGcConfig, TypedFunc,
};

const NODE_COUNT: usize = 6;
const EDGE_COUNT: usize = 4;

const GRAPH: &str = r#"
(module
  (tfunc $observe (import "host" "observe") (param (tref tany)))
  (rec
    (type $Node (tstruct (field $tag i32) (field $value (mut i32))
      (field $edges (tref $Edges))))
    (type $Edges (tarray (mut (tref null $Node)))))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (tfunc $make (export "make") (param i32 i32) (result (tref $Node))
    (tstruct.new $Node (local.get 0) (local.get 1)
      (tarray.new_default $Edges (i32.const 4))))
  (tfunc (export "snapshot") (param (tref $Node)) (result i32 i32)
    (tstruct.get $Node $tag (tref.cast_read (local.get 0)))
    (tstruct.get $Node $value (tref.cast_read (local.get 0))))
  (tfunc (export "edge") (param (tref $Node) i32) (result (tref null $Node))
    (tarray.get $Edges
      (tref.cast_read (tstruct.get $Node $edges (tref.cast_read (local.get 0))))
      (local.get 1)))
  (func (export "same") (param (tref null $Node) (tref null $Node)) (result i32)
    (tref.eq (local.get 0) (local.get 1)))
  (tfunc (export "root") (result (tref null $Node)) (tglobal.get $root))
  (func (export "publish") (param (tref null $Node) i32) (result i32)
    (tblock (result i32)
      ((tglobal.set $root (local.get 0))
       (if (local.get 1) (then (tfail (i32.const 7)))) (i32.const 0))
      (else)))
  (func (export "mutate") (param (tref $Node) (tref null $Node) i32 i32 i32)
    (result i32)
    (tblock (result i32)
      ((tstruct.set $Node $value (tref.cast_write (local.get 0)) (local.get 3))
       (tarray.set $Edges
         (tref.cast_write (tstruct.get $Node $edges (tref.cast_read (local.get 0))))
         (local.get 2) (local.get 1))
       (if (local.get 4) (then (tfail (i32.const 7)))) (i32.const 0))
      (else)))
  (func (export "fill") (param (tref $Node) (tref null $Node) i32 i32 i32)
    (result i32)
    (tblock (result i32)
      ((tarray.fill $Edges
         (tref.cast_write (tstruct.get $Node $edges (tref.cast_read (local.get 0))))
         (local.get 2) (local.get 1) (local.get 3))
       (if (local.get 4) (then (tfail (i32.const 7)))) (i32.const 0))
      (else)))
  (func (export "copy") (param (tref $Node) (tref $Node) i32 i32 i32 i32)
    (result i32)
    (tblock (result i32)
      ((tarray.copy $Edges $Edges
         (tref.cast_write (tstruct.get $Node $edges (tref.cast_read (local.get 0))))
         (local.get 2)
         (tref.cast_read (tstruct.get $Node $edges (tref.cast_read (local.get 1))))
         (local.get 3) (local.get 4))
       (if (local.get 5) (then (tfail (i32.const 7)))) (i32.const 0))
      (else)))
  (func (export "abort_fresh") (param (tref $Node) i32 i32) (result i32)
    (local $fresh (tref null $Node))
    (tblock (result i32)
      ((local.set $fresh (tcall $make (local.get 2) (i32.const 999)))
       (tarray.fill $Edges
         (tref.cast_write (tstruct.get $Node $edges (tref.cast_read (local.get $fresh))))
         (i32.const 0) (local.get $fresh) (i32.const 4))
       (tstruct.set $Node $value (tref.cast_write (local.get 0)) (i32.const 999))
       (tglobal.set $root (local.get $fresh))
       (tcall $observe (tref.as_non_null (local.get $fresh)))
       (if (i32.eq (local.get 1) (i32.const 2)) (then unreachable))
       (tfail (local.get 1)))
      (else))))
"#;

fn engine(collector: Collector, optimization: OptLevel) -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .wasm_tail_call(true)
        .retain_wasm_bytecode(true)
        .cranelift_opt_level(optimization)
        .collector(collector);
    Engine::new(&config)
}

fn instantiate(
    store: &mut Store<Option<OwnedTransactionAnyRef>>,
    module: &Module,
) -> wasmtime::Result<Instance> {
    let observe = Func::wrap(
        &mut *store,
        |mut caller: Caller<'_, Option<OwnedTransactionAnyRef>>, reference: TransactionAnyRef| {
            let owned = reference.to_owned_rooted(&mut caller)?;
            *caller.data_mut() = Some(owned);
            caller.gc(None)
        },
    );
    Instance::new(store, module, &[observe.into()])
}

struct GraphApi {
    make: TypedFunc<(i32, i32), TransactionAnyRef>,
    snapshot: TypedFunc<TransactionAnyRef, (i32, i32)>,
    edge: TypedFunc<(TransactionAnyRef, i32), Option<TransactionAnyRef>>,
    same: TypedFunc<(Option<TransactionAnyRef>, Option<TransactionAnyRef>), i32>,
    root: TypedFunc<(), Option<TransactionAnyRef>>,
    publish: TypedFunc<(Option<TransactionAnyRef>, i32), i32>,
    mutate: TypedFunc<(TransactionAnyRef, Option<TransactionAnyRef>, i32, i32, i32), i32>,
    fill: TypedFunc<(TransactionAnyRef, Option<TransactionAnyRef>, i32, i32, i32), i32>,
    copy: TypedFunc<(TransactionAnyRef, TransactionAnyRef, i32, i32, i32, i32), i32>,
    abort_fresh: TypedFunc<(TransactionAnyRef, i32, i32), i32>,
}

impl GraphApi {
    fn new(
        store: &mut Store<Option<OwnedTransactionAnyRef>>,
        instance: Instance,
    ) -> wasmtime::Result<Self> {
        Ok(Self {
            make: instance.get_typed_func(&mut *store, "make")?,
            snapshot: instance.get_typed_func(&mut *store, "snapshot")?,
            edge: instance.get_typed_func(&mut *store, "edge")?,
            same: instance.get_typed_func(&mut *store, "same")?,
            root: instance.get_typed_func(&mut *store, "root")?,
            publish: instance.get_typed_func(&mut *store, "publish")?,
            mutate: instance.get_typed_func(&mut *store, "mutate")?,
            fill: instance.get_typed_func(&mut *store, "fill")?,
            copy: instance.get_typed_func(&mut *store, "copy")?,
            abort_fresh: instance.get_typed_func(&mut *store, "abort_fresh")?,
        })
    }
}

#[derive(Clone)]
struct ModelNode {
    value: i32,
    edges: [Option<usize>; EDGE_COUNT],
}

fn verify_model(
    api: &GraphApi,
    store: &mut Store<Option<OwnedTransactionAnyRef>>,
    references: &[TransactionAnyRef],
    model: &[ModelNode],
    root: Option<usize>,
    context: &str,
) -> wasmtime::Result<()> {
    let actual_root = api.root.call(&mut *store, ())?;
    assert_eq!(
        api.same.call(
            &mut *store,
            (actual_root, root.map(|index| references[index]))
        )?,
        1,
        "{context}: root identity"
    );
    for (index, node) in model.iter().enumerate() {
        assert_eq!(
            api.snapshot.call(&mut *store, references[index])?,
            (index as i32, node.value),
            "{context}: node {index}"
        );
        for (slot, target) in node.edges.iter().enumerate() {
            let actual = api
                .edge
                .call(&mut *store, (references[index], slot as i32))?;
            assert_eq!(
                api.same.call(
                    &mut *store,
                    (actual, target.map(|target| references[target]))
                )?,
                1,
                "{context}: node {index}, edge {slot}"
            );
        }
        for (other, reference) in references.iter().enumerate() {
            assert_eq!(
                api.same
                    .call(&mut *store, (Some(references[index]), Some(*reference)))?,
                i32::from(index == other),
                "{context}: distinct identity {index}/{other}"
            );
        }
    }
    Ok(())
}

fn next_random(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state ^ (*state >> 32)
}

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
fn seeded_graph_histories_preserve_identity_through_gc_rollback_and_reopen() -> wasmtime::Result<()>
{
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            for (seed, optimization) in (1..=8).flat_map(|seed| {
                [OptLevel::None, OptLevel::Speed, OptLevel::SpeedAndSize]
                    .map(move |optimization| (seed, optimization))
            }) {
                let directory = tempfile::tempdir()?;
                let memory = directory.path().join("memory");
                let log = directory.path().join("log");
                let engine = engine(collector, optimization)?;
                let module = Module::new(&engine, GRAPH)?;
                let mut store = Store::new(&engine, None);
                if durable {
                    store.create_transaction_storage(&module, &memory, &log, 64)?;
                }
                let instance = instantiate(&mut store, &module)?;
                let api = GraphApi::new(&mut store, instance)?;
                let mut references = Vec::new();
                let mut model = Vec::new();
                for index in 0..NODE_COUNT {
                    references.push(api.make.call(&mut store, (index as i32, index as i32))?);
                    model.push(ModelNode {
                        value: index as i32,
                        edges: [None; EDGE_COUNT],
                    });
                }
                store.gc(None)?;
                if durable {
                    let recovered = recover_crash_image(&log)?;
                    assert!(recovered.root_object_ids.is_empty());
                    assert!(recovered.object_winners.is_empty());
                }
                let mut root = None;
                let mut random = seed;
                let mut operation_counts = [0; 4];
                let mut abort_counts = [0; 4];
                for step in 0..64 {
                    let operation = (next_random(&mut random) % 4) as usize;
                    let owner = (next_random(&mut random) % NODE_COUNT as u64) as usize;
                    let source = (next_random(&mut random) % NODE_COUNT as u64) as usize;
                    let target = (next_random(&mut random) % (NODE_COUNT as u64 + 1)) as usize;
                    let target = (target < NODE_COUNT).then_some(target);
                    let slot = (next_random(&mut random) % EDGE_COUNT as u64) as usize;
                    let abort = i32::from(next_random(&mut random) % 3 == 0);
                    let value = (next_random(&mut random) & 0xffff) as i32;
                    operation_counts[operation] += 1;
                    abort_counts[operation] += abort;
                    let result = match operation {
                        0 => {
                            let result = api.mutate.call(
                                &mut store,
                                (
                                    references[owner],
                                    target.map(|index| references[index]),
                                    slot as i32,
                                    value,
                                    abort,
                                ),
                            )?;
                            if abort == 0 {
                                model[owner].value = value;
                                model[owner].edges[slot] = target;
                            }
                            result
                        }
                        1 => {
                            let len = (next_random(&mut random) % (EDGE_COUNT - slot + 1) as u64)
                                as usize;
                            let result = api.fill.call(
                                &mut store,
                                (
                                    references[owner],
                                    target.map(|index| references[index]),
                                    slot as i32,
                                    len as i32,
                                    abort,
                                ),
                            )?;
                            if abort == 0 {
                                model[owner].edges[slot..slot + len].fill(target);
                            }
                            result
                        }
                        2 => {
                            let from = (next_random(&mut random) % EDGE_COUNT as u64) as usize;
                            let limit = (EDGE_COUNT - slot).min(EDGE_COUNT - from);
                            let len = (next_random(&mut random) % (limit + 1) as u64) as usize;
                            let previous = model[source].edges;
                            let result = api.copy.call(
                                &mut store,
                                (
                                    references[owner],
                                    references[source],
                                    slot as i32,
                                    from as i32,
                                    len as i32,
                                    abort,
                                ),
                            )?;
                            if abort == 0 {
                                model[owner].edges[slot..slot + len]
                                    .copy_from_slice(&previous[from..from + len]);
                            }
                            result
                        }
                        3 => {
                            let result = api
                                .publish
                                .call(&mut store, (target.map(|index| references[index]), abort))?;
                            if abort == 0 {
                                root = target;
                            }
                            result
                        }
                        _ => unreachable!(),
                    };
                    assert_eq!(result, if abort == 0 { 0 } else { 7 });
                    store.gc(None)?;
                    // Every committed object transaction writes its own durable
                    // stream, so the 64-block log lasts only while durable
                    // collection reclaims superseded chunks.
                    if durable && step % 8 == 7 {
                        let report = store.transaction_persistent_gc(
                            TransactionPersistentGcConfig::default(),
                        )?;
                        assert!(report.complete, "{seed}/{step}");
                    }
                    let context = format!(
                        "seed={seed}, step={step}, collector={collector:?}, optimization={optimization:?}, durable={durable}, operation={operation}, abort={abort}"
                    );
                    verify_model(&api, &mut store, &references, &model, root, &context)?;
                }
                assert!(operation_counts.iter().all(|count| *count > 0));
                assert!(abort_counts.iter().all(|count| *count > 0));
                assert!(
                    abort_counts
                        .iter()
                        .zip(operation_counts)
                        .all(|(aborts, count)| *aborts < count)
                );
                for index in 0..NODE_COUNT {
                    let target = (index + 1) % NODE_COUNT;
                    api.mutate.call(
                        &mut store,
                        (
                            references[index],
                            Some(references[target]),
                            0,
                            model[index].value,
                            0,
                        ),
                    )?;
                    model[index].edges[0] = Some(target);
                }
                api.publish.call(&mut store, (Some(references[0]), 0))?;
                verify_model(
                    &api,
                    &mut store,
                    &references,
                    &model,
                    Some(0),
                    "final cycle",
                )?;
                drop(store);
                if durable {
                    let roots = recover_crash_image(&log)?.root_object_ids;
                    for round in 0..2 {
                        let reopened_engine = self::engine(collector, optimization)?;
                        let _unrelated =
                            Module::new(&reopened_engine, "(module (type (struct (field f64))))")?;
                        let module = Module::new(&reopened_engine, GRAPH)?;
                        let mut reopened = Store::new(&reopened_engine, None);
                        reopened.open_transaction_storage(&module, &memory, &log)?;
                        let instance = instantiate(&mut reopened, &module)?;
                        let api = GraphApi::new(&mut reopened, instance)?;
                        let first = api.root.call(&mut reopened, ())?.unwrap();
                        let mut current = first;
                        let mut restored = Vec::new();
                        for index in 0..NODE_COUNT {
                            assert_eq!(api.snapshot.call(&mut reopened, current)?.0, index as i32);
                            restored.push(current);
                            current = api.edge.call(&mut reopened, (current, 0))?.unwrap();
                        }
                        assert_eq!(
                            api.same.call(&mut reopened, (Some(current), Some(first)))?,
                            1
                        );
                        reopened.gc(None)?;
                        verify_model(&api, &mut reopened, &restored, &model, Some(0), "reopened")?;
                        let error = api.snapshot.call(&mut reopened, references[0]).unwrap_err();
                        assert!(format!("{error:#}").contains("cross-`Store`"), "{error:#}");
                        let value = model[0].value + 1;
                        assert_eq!(
                            api.mutate.call(
                                &mut reopened,
                                (restored[0], Some(restored[1]), 0, value + 100, 1)
                            )?,
                            7
                        );
                        verify_model(
                            &api,
                            &mut reopened,
                            &restored,
                            &model,
                            Some(0),
                            "reopened abort",
                        )?;
                        api.mutate
                            .call(&mut reopened, (restored[0], Some(restored[1]), 0, value, 0))?;
                        model[0].value = value;
                        verify_model(
                            &api,
                            &mut reopened,
                            &restored,
                            &model,
                            Some(0),
                            &format!("reopened commit round {round}"),
                        )?;
                        drop(reopened);
                        assert_eq!(
                            recover_crash_image(&log)?.root_object_ids,
                            roots
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn aborted_graph_handles_never_resurrect_during_allocation_churn() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let directory = tempfile::tempdir()?;
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let engine = engine(collector, OptLevel::Speed)?;
            let module = Module::new(&engine, GRAPH)?;
            let mut store = Store::new(&engine, None);
            if durable {
                store.create_transaction_storage(&module, &memory, &log, 64)?;
            }
            let instance = instantiate(&mut store, &module)?;
            let api = GraphApi::new(&mut store, instance)?;
            let original = api.make.call(&mut store, (0, 42))?;
            api.publish.call(&mut store, (Some(original), 0))?;
            let roots = if durable {
                Some(recover_crash_image(&log)?.root_object_ids)
            } else {
                None
            };
            let mut invalid = Vec::new();
            for round in 0..64 {
                for mode in [0, 7, 2] {
                    let tag = 1000 + round * 3 + mode;
                    let result = api.abort_fresh.call(&mut store, (original, mode, tag));
                    if mode == 2 {
                        assert!(format!("{:#}", result.unwrap_err()).contains("unreachable"));
                    } else {
                        assert_eq!(result?, mode);
                    }
                    let aborted = store.data().as_ref().unwrap().clone();
                    invalid.push(aborted.clone());
                    let fresh = api.make.call(&mut store, (tag + 10000, round))?;
                    store.gc(None)?;
                    assert_eq!(api.snapshot.call(&mut store, fresh)?, (tag + 10000, round));
                    for stale in [&invalid[0], &aborted] {
                        let stale = stale.to_rooted(&mut store)?;
                        let error = api
                            .same
                            .call(&mut store, (Some(stale), Some(fresh)))
                            .unwrap_err();
                        assert!(
                            format!("{error:#}")
                                .contains("unknown transaction object reference handle")
                        );
                        let error = api.snapshot.call(&mut store, stale).unwrap_err();
                        assert!(
                            format!("{error:#}")
                                .contains("unknown transaction object reference handle")
                        );
                    }
                    assert_eq!(api.snapshot.call(&mut store, original)?, (0, 42));
                    let root = api.root.call(&mut store, ())?;
                    assert_eq!(api.same.call(&mut store, (root, Some(original)))?, 1);
                }
            }
            for stale in invalid {
                let stale = stale.to_rooted(&mut store)?;
                let error = api.snapshot.call(&mut store, stale).unwrap_err();
                assert!(
                    format!("{error:#}").contains("unknown transaction object reference handle")
                );
            }
            if let Some(roots) = roots {
                let recovered = recover_crash_image(&log)?;
                assert_eq!(recovered.root_object_ids, roots);
                assert_eq!(recovered.object_winners.len(), 2);
            }
        }
    }
    Ok(())
}

#[test]
fn wide_caller_frames_and_operand_stacks_keep_aliases_across_promotion() -> wasmtime::Result<()> {
    let width = 96;
    let mut locals = String::new();
    let mut initialize = String::new();
    let mut permissions = String::new();
    let mut operands = String::new();
    let mut verify = String::new();
    let mut sum = String::from("(i32.const 0)");
    for index in 0..width {
        locals.push_str(&format!(
            "(local $object{index} (tref null $Node))
             (local $alias{index} (tref null $Node))
             (local $reader{index} (tref null read $Node))
             (local $writer{index} (tref null write $Node))"
        ));
        initialize.push_str(&format!(
            "(local.set $object{index} (local.tee $writer{index}
               (tstruct.new $Node (i32.const {index}) (tref.null $Node))))
             (local.set $alias{index} (local.get $object{index}))
             (tstruct.set $Node 1 (local.get $writer{index}) (local.get $object{index}))
             (local.set $reader{index} (tref.cast_read (local.get $object{index})))"
        ));
        permissions.push_str(&format!(
            "(if (i32.eqz (i32.and (tref.is_null (local.get $reader{index}))
                                   (tref.is_null (local.get $writer{index}))))
               (then unreachable))"
        ));
        operands.push_str(&format!("(local.get $object{index})"));
        verify.push_str(&format!(
            "(if (i32.eqz (tcall $verify (local.get $object{index}) (local.get $alias{index})))
               (then unreachable))"
        ));
        sum.push_str(&format!(
            "(tstruct.get $Node 0 (tref.cast_read (local.get {index}))) i32.add"
        ));
    }
    let parameters = "(tref null $Node) ".repeat(width);
    let source = format!(
        r#"
        (module
          (import "host" "collect" (func $collect))
          (type $Node (tstruct (field (mut i32)) (field (mut (tref null $Node)))))
          (pglobal $root (mut (tref null $Node)) (tref.null $Node))
          (tfunc $sum (param {parameters}) (result i32) {sum})
          (tfunc $verify (param (tref null $Node) (tref null $Node)) (result i32)
            (i32.and (tref.eq (local.get 0) (local.get 1))
              (tref.eq (local.get 0)
                (tstruct.get $Node 1 (tref.cast_read (local.get 1))))))
          (func $publish (param (tref null $Node) i32)
            (tblock
              ((tstruct.set $Node 0 (tref.cast_write (local.get 0))
                 (i32.add (tstruct.get $Node 0 (tref.cast_read (local.get 0)))
                   (i32.const 1000)))
               (tglobal.set $root (local.get 0))
               (call $collect)
               (if (local.get 1) (then (tfail (i32.const 7)))))
              (else (drop))))
          (func (export "run") (param $abort i32) (result i32)
            (local $total i32)
            {locals}
            (tblock ({initialize}) (else (drop) unreachable))
            {permissions}
            {operands}
            (call $publish (local.get $object48) (local.get $abort))
            (call $collect)
            tcall $sum
            local.set $total
            {verify}
            {permissions}
            (local.get $total)))
        "#,
    );
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            for optimization in [OptLevel::None, OptLevel::Speed, OptLevel::SpeedAndSize] {
                let directory = tempfile::tempdir()?;
                let log = directory.path().join("log");
                let engine = engine(collector, optimization)?;
                let module = Module::new(&engine, &source)?;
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
                let run = instance.get_typed_func::<i32, i32>(&mut store, "run")?;
                for abort in [0, 1, 1] {
                    assert_eq!(
                        run.call(&mut store, abort)?,
                        (width * (width - 1) / 2) as i32 + if abort == 0 { 1000 } else { 0 },
                        "collector={collector:?}, durable={durable}, optimization={optimization:?}, abort={abort}"
                    );
                    store.gc(None)?;
                    if durable {
                        let recovered = recover_crash_image(&log)?;
                        assert_eq!(recovered.root_object_ids.len(), 1);
                        assert_eq!(recovered.object_winners.len(), 1);
                    }
                }
            }
        }
    }
    Ok(())
}
