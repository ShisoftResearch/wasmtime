use super::*;

// Exercise publication through the supported Wasm/Store API, before any GC.
// Compilation and instantiation use the normal test stack; seed and verification
// run on a smaller native stack. Neither the Wasm nor native stack is enlarged.
#[test]
fn deep_chain_shared_cycle_publication_uses_bounded_native_stack() -> Result<()> {
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = crate::Engine::new(&config)?;
    let module = crate::Module::new(
        &engine,
        wat::parse_str(
            r#"(module
              (rec (type $N (tstruct
                (field $value (mut i32))
                (field $next (mut (tref null $N)))
                (field $alias (mut (tref null $N))))))
              (type $A (tarray (mut (tref null $N))))
              (pglobal $roots (mut (tref null $A)) (tref.null $A))
              (tfunc (export "seed") (param $count i32)
                (local $head (tref null $N)) (local $tail (tref null $N))
                (local $i i32)
                (local.set $tail (tstruct.new $N
                  (i32.const 0) (tref.null $N) (tref.null $N)))
                (local.set $head (local.get $tail))
                (local.set $i (i32.const 1))
                (loop $build
                  (local.set $head (tstruct.new $N
                    (local.get $i) (local.get $head) (local.get $head)))
                  (local.set $i (i32.add (local.get $i) (i32.const 1)))
                  (br_if $build (i32.lt_u (local.get $i) (local.get $count))))
                (tstruct.set $N $next (tref.cast_write (local.get $tail)) (local.get $head))
                (tstruct.set $N $alias (tref.cast_write (local.get $tail)) (local.get $head))
                (tglobal.set $roots (tarray.new $A (local.get $head) (i32.const 2))))
              (tfunc (export "verify") (param $count i32) (result i32)
                (local $root (tref null $N)) (local $n (tref null $N))
                (local.set $root
                  (tarray.get $A (tref.cast_read (tglobal.get $roots)) (i32.const 0)))
                (if (i32.eqz (tref.eq (local.get $root)
                  (tarray.get $A (tref.cast_read (tglobal.get $roots)) (i32.const 1))))
                  (then unreachable))
                (local.set $n (local.get $root))
                (loop $walk
                  (local.set $count (i32.sub (local.get $count) (i32.const 1)))
                  (if (i32.ne (local.get $count)
                    (tstruct.get $N $value (tref.cast_read (local.get $n))))
                    (then unreachable))
                  (if (i32.eqz (tref.eq
                    (tstruct.get $N $next (tref.cast_read (local.get $n)))
                    (tstruct.get $N $alias (tref.cast_read (local.get $n)))))
                    (then unreachable))
                  (local.set $n (tstruct.get $N $next (tref.cast_read (local.get $n))))
                  (br_if $walk (local.get $count)))
                (tref.eq (local.get $n) (local.get $root))))"#,
        )?,
    )?;
    let directory = tempfile::tempdir()?;
    let mut store = crate::Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let instance = crate::Instance::new(&mut store, &module, &[])?;
    let seed = instance.get_typed_func::<i32, ()>(&mut store, "seed")?;
    let verify = instance.get_typed_func::<i32, i32>(&mut store, "verify")?;
    std::thread::Builder::new()
        .name("iterative-promotion".into())
        .stack_size(1024 * 1024)
        .spawn(move || -> Result<()> {
            seed.call(&mut store, 4096)?;
            assert_eq!(verify.call(&mut store, 4096)?, 1);
            Ok(())
        })?
        .join()
        .unwrap()?;
    Ok(())
}

#[test]
fn deep_failed_child_rolls_back_mixed_promotions_and_retries() {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::default();
    state.begin().unwrap();

    // A successful earlier attempt must survive rollback of the deep graph.
    let earlier = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(99)], None)
        .unwrap();
    let earlier_promoted = state
        .promote_transaction_object_graph(&mut objects, earlier)
        .unwrap();
    let good_child = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], None)
        .unwrap();
    let good_parent = objects
        .allocate_workspace_shared_payload_with_type_layout_id(
            ObjectPayload::Struct(vec![ObjectValue::Ref(None), ObjectValue::I32(0)]),
            TypeLayoutId::DEFAULT_STRUCT,
        )
        .unwrap();
    // This sibling finishes before the deep child fails. Rollback must restore
    // its staged source refs, rather than retaining its rewritten destination.
    state
        .stage_object_payload(
            &objects,
            good_parent,
            ObjectPayload::Struct(vec![
                ObjectValue::Ref(Some(good_child)),
                ObjectValue::I32(42),
            ]),
        )
        .unwrap();

    let mut sources = Vec::new();
    let mut next = None;
    for i in 0..4096 {
        let values = vec![
            ObjectValue::I32(i),
            ObjectValue::Ref(next),
            ObjectValue::Ref(next),
        ];
        let runtime_type = wasmtime_environ::VMSharedTypeIndex::new(i as u32 + 7);
        let source = if i % 2 == 0 {
            let source = objects
                .allocate_workspace_shared_payload_with_type_layout_id(
                    ObjectPayload::Array(values),
                    TypeLayoutId::DEFAULT_ARRAY,
                )
                .unwrap();
            objects
                .set_runtime_type_index(source, runtime_type)
                .unwrap();
            source
        } else {
            state
                .allocate_transaction_local_struct(values, Some(runtime_type))
                .unwrap()
        };
        sources.push(source);
        next = Some(source);
    }
    let root = state
        .allocate_transaction_local_struct(
            vec![ObjectValue::Ref(Some(good_parent)), ObjectValue::Ref(next)],
            None,
        )
        .unwrap();
    let missing = ObjectId {
        object_index: u64::MAX / 4,
    };
    let tail = sources[0];
    state
        .stage_object_payload(
            &objects,
            tail,
            ObjectPayload::Array(vec![
                ObjectValue::I32(0),
                ObjectValue::Ref(Some(root)),
                ObjectValue::Ref(Some(missing)),
            ]),
        )
        .unwrap();
    let initial_staged = state.staged_objects.clone();
    let initial_promoted = state.promoted_objects.clone();
    let initial_allocated = state.allocated_objects.clone();
    let initial_live = objects.live_count();
    let error = state
        .promote_transaction_object_graph(&mut objects, root)
        .unwrap_err();
    assert!(
        error.to_string().contains("object table slot is not live"),
        "{error:?}"
    );
    assert_eq!(state.staged_objects, initial_staged);
    assert_eq!(state.promoted_objects, initial_promoted);
    assert_eq!(state.allocated_objects, initial_allocated);
    assert_eq!(objects.live_count(), initial_live);
    assert_eq!(state.promoted_objects[&earlier], earlier_promoted);
    assert!(state.active_transaction().is_some());

    // Repair through the normal staging API and retry the same transaction.
    state
        .stage_object_payload(
            &objects,
            tail,
            ObjectPayload::Array(vec![
                ObjectValue::I32(0),
                ObjectValue::Ref(Some(root)),
                ObjectValue::Ref(Some(root)),
            ]),
        )
        .unwrap();
    let promoted_root = state
        .promote_transaction_object_graph(&mut objects, root)
        .unwrap();
    let promoted_good_child = state.promoted_objects[&good_child];
    assert_eq!(state.promoted_objects[&good_parent], good_parent);
    assert_eq!(
        state.staged_objects[&good_parent].payload(),
        &ObjectPayload::Struct(vec![
            ObjectValue::Ref(Some(promoted_good_child)),
            ObjectValue::I32(42)
        ])
    );
    assert_eq!(
        state.staged_objects[&promoted_root].payload(),
        &ObjectPayload::Struct(vec![
            ObjectValue::Ref(Some(good_parent)),
            ObjectValue::Ref(Some(state.promoted_objects[&sources[4095]]))
        ])
    );
    for (i, &source) in sources.iter().enumerate() {
        let promoted = state.promoted_objects[&source];
        let target = if i == 0 {
            promoted_root
        } else {
            state.promoted_objects[&sources[i - 1]]
        };
        let values = vec![
            ObjectValue::I32(i as i32),
            ObjectValue::Ref(Some(target)),
            ObjectValue::Ref(Some(target)),
        ];
        let expected = if i % 2 == 0 {
            assert_eq!(promoted, source, "workspace-volatile identity changed");
            assert!(objects.is_workspace_shared_volatile(source).unwrap());
            ObjectPayload::Array(values)
        } else {
            assert_ne!(promoted, source);
            assert!(objects.is_persistent(promoted).unwrap());
            ObjectPayload::Struct(values)
        };
        assert_eq!(state.staged_objects[&promoted].payload(), &expected);
        assert_eq!(
            objects.runtime_type_index(promoted).unwrap(),
            Some(wasmtime_environ::VMSharedTypeIndex::new(i as u32 + 7))
        );
        let layout = if i % 2 == 0 {
            TypeLayoutId::DEFAULT_ARRAY
        } else {
            TypeLayoutId::DEFAULT_STRUCT
        };
        assert_eq!(
            objects.live_slot(promoted).unwrap().type_layout_id,
            layout.get()
        );
    }
    assert_eq!(state.promoted_objects[&earlier], earlier_promoted);
    state.abort_allocated_objects(&mut objects).unwrap();
}
