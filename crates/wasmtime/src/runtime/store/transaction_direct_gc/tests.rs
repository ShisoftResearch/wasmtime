//! Native-file qualification of moving selected-offset collection.
//!
//! The persistent fixture uses the checked public storage and GC APIs. A host
//! table below exercises physical selected-width root slots only; it does not
//! claim that checked storage accepts or persists Wasm transactional tables.
#![cfg(all(feature = "cranelift", feature = "wat", unix))]

use crate::prelude::*;
use crate::runtime::gc::TransactionRootSlot;
use crate::runtime::transaction::direct_address::DirectRef;
use crate::{
    AsContextMut, Config, Engine, HeapType, Instance, Module, OwnedTransactionAnyRef, Ref, RefType,
    RootScope, Store, Table, TableType, TransactionAnyRef, TransactionPersistentGcConfig, Val,
};
use alloc::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const GRAPH: &str = r#"(module
  (rec
    (type $N (tstruct
      (field $value (mut i32))
      (field $next (mut (tref null $N)))
      (field $alias (mut (tref null $N)))))
    (type $A (tarray (mut (tref null $N)))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $incoming (mut (tref null $N)) (tref.null $N))
  (pglobal $array (mut (tref null $A)) (tref.null $A))
  (pglobal $orphan (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (global $ordinary (export "ordinary") (mut (tref null $N)) (tref.null $N))
  (global $scalar (export "scalar") (mut i64) (i64.const 0))
  (tfunc (export "seed")
    (local $r (tref null write $N)) (local $c (tref null write $N))
    (local.set $r (tstruct.new $N (i32.const 10) (tref.null $N) (tref.null $N)))
    (local.set $c (tstruct.new $N (i32.const 20) (local.get $r) (local.get $r)))
    (tstruct.set $N $next (local.get $r) (local.get $c))
    (tstruct.set $N $alias (local.get $r) (local.get $c))
    (tglobal.set $root (local.get $r))
    (tglobal.set $incoming
      (tstruct.new $N (i32.const 30) (local.get $c) (local.get $c)))
    (tglobal.set $array (tarray.new_fixed $A 3
      (local.get $r) (local.get $c) (local.get $c))))
  (tfunc (export "read") (result i32 i32 i32 i32 i32)
    (local $r (tref null read $N)) (local $c (tref null read $N))
    (local $p (tref null read $N)) (local $a (tref null read $A))
    (local.set $r (tref.cast_read (tglobal.get $root)))
    (local.set $c (tref.cast_read (tstruct.get $N $next (local.get $r))))
    (local.set $p (tref.cast_read (tglobal.get $incoming)))
    (local.set $a (tref.cast_read (tglobal.get $array)))
    (tstruct.get $N $value (local.get $r))
    (tstruct.get $N $value (local.get $c))
    (i32.and
      (i32.and
        (tref.eq (local.get $r) (tstruct.get $N $next (local.get $c)))
        (tref.eq (local.get $c) (tstruct.get $N $alias (local.get $r))))
      (i32.and
        (i32.and
          (tref.eq (local.get $c) (tstruct.get $N $next (local.get $p)))
          (tref.eq (local.get $c) (tstruct.get $N $alias (local.get $p))))
        (i32.and
          (tref.eq (local.get $r) (tarray.get $A (local.get $a) (i32.const 0)))
          (tref.eq (tarray.get $A (local.get $a) (i32.const 1))
            (tarray.get $A (local.get $a) (i32.const 2))))))
    (tarray.len (local.get $a))
    ;; This parent is semantically unchanged when only its child is updated.
    (tstruct.get $N $value (tref.cast_read (tstruct.get $N $next (local.get $p)))))
  (tfunc (export "mutate-child") (param $v i32)
    (tstruct.set $N $value
      (tref.cast_write (tstruct.get $N $next (tref.cast_read (tglobal.get $root))))
      (local.get $v)))
  (tfunc (export "get") (result (tref null $N)) (tglobal.get $root))
  (tfunc (export "get-child") (result (tref null $N))
    (tstruct.get $N $next (tref.cast_read (tglobal.get $root))))
  (tfunc (export "read-host") (param (tref null $N)) (result i32)
    (tstruct.get $N $value (tref.cast_read (local.get 0))))
  (func (export "save-ordinary") (param (tref null $N))
    (global.set $ordinary (local.get 0)))
  (tfunc (export "make-orphan")
    (tglobal.set $orphan
      (tstruct.new $N (i32.const 909) (tref.null $N) (tref.null $N))))
  (tfunc (export "get-orphan") (result (tref null $N)) (tglobal.get $orphan))
  (tfunc (export "hold-only-volatile")
    (tglobal.set $volatile
      (tstruct.new $N (i32.const 515) (tglobal.get $orphan) (tref.null $N)))
    (tglobal.set $orphan (tref.null $N)))
  (tfunc (export "get-volatile") (result (tref null $N)) (tglobal.get $volatile))
  (tfunc (export "get-only-volatile-child") (result (tref null $N))
    (tstruct.get $N $next (tref.cast_read (tglobal.get $volatile))))
  (tfunc (export "read-only-volatile-child") (result i32)
    (tstruct.get $N $value (tref.cast_read
      (tstruct.get $N $next (tref.cast_read (tglobal.get $volatile)))))))"#;

const CHILD_TEST: &str =
    "runtime::store::transaction_direct_gc::tests::moving_offset_gc_crash_child";
const TEST_DIRECTORY: &str = "WASMTIME_DIRECT_MOVE_TEST_DIRECTORY";
const TEST_MODE: &str = "WASMTIME_DIRECT_MOVE_TEST_MODE";
const CRASH_ENV: &str = "WASMTIME_DIRECT_MOVE_CRASH_AT";
const CUTS: [&str; 4] = ["before-seal", "after-seal", "after-ram", "during-retire"];
const COLLECTOR_ENV: &str = "WASMTIME_DIRECT_MOVE_TEST_COLLECTOR";

std::thread_local! {
    static FIXTURE_COLLECTOR: core::cell::Cell<Option<crate::TransactionPersistentCollector>> =
        const { core::cell::Cell::new(None) };
}

/// The collector the fixtures bind: a test's explicit choice, else the
/// subprocess environment (crash children inherit the parent's choice), else
/// the build default if it runs the moving epoch (in-place homes default to
/// the reference collector, which does not: `RetainedGraph` then). Every
/// collector with `MOVING_EPOCH` must pass this suite.
fn fixture_collector() -> crate::TransactionPersistentCollector {
    use crate::TransactionPersistentCollector as C;
    FIXTURE_COLLECTOR.with(|c| c.get()).unwrap_or_else(|| {
        match std::env::var(COLLECTOR_ENV).as_deref() {
            Ok("parallel") => C::ParallelSnapshot,
            Ok("retained") => C::RetainedGraph,
            _ if C::default().runs_moving_epoch() => C::default(),
            _ => C::RetainedGraph,
        }
    })
}

fn collector_env_name(collector: crate::TransactionPersistentCollector) -> &'static str {
    match collector {
        crate::TransactionPersistentCollector::ParallelSnapshot => "parallel",
        _ => "retained",
    }
}
const OFFSET_MASK: u64 = (1 << 51) - 4;

fn engine_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    Ok((engine, module))
}

fn paths(directory: &Path) -> (PathBuf, PathBuf) {
    (directory.join("memory"), directory.join("objects"))
}

fn open_fixture(directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let (engine, module) = engine_module()?;
    let (memory, log) = paths(directory);
    let mut store = Store::new(&engine, ());
    let collector = fixture_collector();
    if create {
        store.create_transaction_storage_with_collector(&module, &memory, &log, 256, collector)?;
    } else {
        store.open_transaction_storage_with_collector(&module, &memory, &log, collector)?;
    }
    let instance = Instance::new(&mut store, &module, &[])?;
    if create {
        call_void(&mut store, &instance, "seed")?;
    }
    Ok((store, instance))
}

fn call_void(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<()> {
    instance
        .get_typed_func::<(), ()>(&mut *store, name)?
        .call(store, ())
}

fn read(store: &mut Store<()>, instance: &Instance, child: i32) -> Result<()> {
    let actual = instance
        .get_typed_func::<(), (i32, i32, i32, i32, i32)>(&mut *store, "read")?
        .call(store, ())?;
    assert_eq!(actual, (10, child, 1, 3, child));
    Ok(())
}

fn mutate(store: &mut Store<()>, instance: &Instance, value: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, "mutate-child")?
        .call(store, value)
}

fn collect(store: &mut Store<()>) -> Result<crate::TransactionPersistentGcReport> {
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(
        report.complete,
        "unbounded public collection did not finish"
    );
    ensure!(
        report.copied_objects >= 4,
        "moving feature did not move the entire live graph"
    );
    ensure!(
        report.copied_bytes > 0,
        "moving collection copied no record bytes"
    );
    Ok(report)
}

fn reference_raw(store: &mut Store<()>, reference: &OwnedTransactionAnyRef) -> Result<u64> {
    let mut scope = RootScope::new(store);
    let Val::TransactionRef(reference) = reference.to_val(&mut scope)? else {
        bail!("native object reference required")
    };
    reference
        .object_raw(scope.as_context_mut().0)
        .context("missing owned object root")
}

fn export_raw(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<u64> {
    let mut scope = RootScope::new(store);
    let reference = instance
        .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, name)?
        .call(&mut scope, ())?
        .context("expected non-null native object")?;
    let Val::TransactionRef(reference) = reference.into_val() else {
        bail!("native object reference required")
    };
    reference
        .object_raw(scope.as_context_mut().0)
        .context("missing scoped object root")
}

fn object_id(store: &mut Store<()>, raw: u64) -> Result<u64> {
    let opaque = store.as_context_mut().0;
    Ok(opaque
        .transaction_state()
        .object_id_for_transaction_ref_handle(opaque.transaction_object_table(), raw)?
        .object_index)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Facts {
    objects: BTreeMap<u64, u32>,
    roots: BTreeMap<u64, (u32, Vec<u64>)>,
    application_commits: u64,
    locations: BTreeMap<u64, usize>,
}

impl Facts {
    fn logical_json(&self) -> serde_json::Value {
        serde_json::json!({
            "objects": self.objects.iter().collect::<Vec<_>>(),
            "roots": self.roots.iter().collect::<Vec<_>>(),
            "application_commits": self.application_commits,
        })
    }
}

fn facts(store: &mut Store<()>) -> Result<Facts> {
    let opaque = store.as_context_mut().0;
    let mut result = None;
    let supported = opaque
        .transaction_state()
        .durable_gc_log_for_test()
        .with_recovered_region_snapshot(&mut |recovered, _| {
            let winners = recovered.committed_object_winners()?;
            result = Some(Facts {
                objects: winners.iter().map(|w| (w.object_id, w.version)).collect(),
                locations: winners
                    .iter()
                    .map(|w| (w.object_id, w.data_record_offset))
                    .collect(),
                roots: recovered
                    .root_winners
                    .iter()
                    .map(|w| (w.logical_id, (w.version, w.roots.clone())))
                    .collect(),
                application_commits: recovered.total_application_commits()?,
            });
            Ok(())
        })?;
    ensure!(supported, "fixture does not have native recovered storage");
    result.context("recovered storage callback did not run")
}

fn assert_physical_only(before: &Facts, after: &Facts) {
    assert_eq!(
        before.logical_json(),
        after.logical_json(),
        "maintenance changed identity, record/root versions or application commit count"
    );
    assert_eq!(before.objects.len(), 4);
    assert_eq!(before.locations.len(), after.locations.len());
    for (id, old) in &before.locations {
        assert_ne!(
            Some(old),
            after.locations.get(id),
            "object {id} was not moved"
        );
    }
}

fn host_alias(
    store: &mut Store<()>,
    instance: &Instance,
    name: &str,
) -> Result<OwnedTransactionAnyRef> {
    let mut scope = RootScope::new(store);
    instance
        .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, name)?
        .call(&mut scope, ())?
        .context("missing root")?
        .to_owned_rooted(&mut scope)
}

fn read_host(
    store: &mut Store<()>,
    instance: &Instance,
    alias: &OwnedTransactionAnyRef,
    expected: i32,
) -> Result<()> {
    let mut scope = RootScope::new(store);
    let alias = alias.to_rooted(&mut scope)?;
    assert_eq!(
        instance
            .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read-host")?
            .call(&mut scope, Some(alias))?,
        expected
    );
    Ok(())
}

#[test]
fn moving_offset_gc_preserves_graph_versions_and_owned_aliases_across_two_reopens() -> Result<()> {
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open_fixture(directory.path(), true)?;
        read(&mut store, &instance, 20)?;
        let alias = host_alias(&mut store, &instance, "get")?;
        let clone = alias.clone();
        let child_alias = host_alias(&mut store, &instance, "get-child")?;
        let child_raw = reference_raw(&mut store, &child_alias)?;
        let child_id = object_id(&mut store, child_raw)?;
        {
            let mut scope = RootScope::new(&mut store);
            let reference = alias.to_rooted(&mut scope)?;
            instance
                .get_typed_func::<Option<TransactionAnyRef>, ()>(&mut scope, "save-ordinary")?
                .call(&mut scope, Some(reference))?;
        }
        let scalar = instance.get_global(&mut store, "scalar").unwrap();
        let ordinary = instance.get_global(&mut store, "ordinary").unwrap();
        for child in [20, 71] {
            if child != 20 {
                let before_update_facts = facts(&mut store)?;
                let before_updates = reference_raw(&mut store, &alias)?;
                let child_before_updates = reference_raw(&mut store, &child_alias)?;
                for value in [69, child] {
                    mutate(&mut store, &instance, value)?;
                    assert_eq!(
                        reference_raw(&mut store, &alias)?,
                        before_updates,
                        "ordinary child update rewrote the parent alias"
                    );
                    assert_eq!(reference_raw(&mut store, &clone)?, before_updates);
                    assert_eq!(export_raw(&mut store, &instance, "get")?, before_updates);
                    assert_eq!(
                        reference_raw(&mut store, &child_alias)?,
                        child_before_updates,
                        "ordinary update rewrote an existing child alias"
                    );
                    assert_eq!(
                        export_raw(&mut store, &instance, "get-child")?,
                        child_before_updates,
                        "ordinary update rewrote the parent's stored child edge"
                    );
                    let Val::TransactionRef(reference) = ordinary.get(&mut store) else {
                        bail!("ordinary TRef global did not return its typed value")
                    };
                    assert_eq!(
                        reference.object_raw(store.as_context_mut().0),
                        Some(before_updates)
                    );
                    read_host(&mut store, &instance, &child_alias, value)?;
                    read(&mut store, &instance, value)?;
                }
                let after_updates = facts(&mut store)?;
                assert!(
                    before_update_facts
                        .objects
                        .keys()
                        .eq(after_updates.objects.keys()),
                    "ordinary update changed object identities"
                );
                // In-place homes (Undo/Redo) overwrite the child's one record:
                // no new version, no new location.
                let in_place = crate::TransactionLoggingScheme::compiled().in_place_objects();
                for (&id, &version) in &before_update_facts.objects {
                    if id == child_id && in_place {
                        assert_eq!(
                            after_updates.objects[&id], version,
                            "an in-place child update changed its record version"
                        );
                        assert_eq!(
                            after_updates.locations[&id], before_update_facts.locations[&id],
                            "an in-place child update moved its home"
                        );
                    } else if id == child_id {
                        assert_eq!(
                            after_updates.objects[&id],
                            version + 2,
                            "two child updates did not advance its record version twice"
                        );
                        assert_ne!(
                            after_updates.locations[&id], before_update_facts.locations[&id],
                            "child updates did not append a new physical version"
                        );
                    } else {
                        assert_eq!(
                            after_updates.objects[&id], version,
                            "child updates changed unchanged object {id}'s version"
                        );
                        assert_eq!(
                            after_updates.locations[&id], before_update_facts.locations[&id],
                            "child updates moved unchanged object {id}"
                        );
                    }
                }
                assert_eq!(
                    after_updates.roots, before_update_facts.roots,
                    "child updates changed durable root identities or publication versions"
                );
            }
            let old_raw = reference_raw(&mut store, &alias)?;
            let old_child_raw = reference_raw(&mut store, &child_alias)?;
            let id = object_id(&mut store, old_raw)?;
            scalar.set(&mut store, Val::I64(old_raw as i64))?;
            let before = facts(&mut store)?;
            collect(&mut store)?;
            let after = facts(&mut store)?;
            assert_physical_only(&before, &after);
            let raw = reference_raw(&mut store, &alias)?;
            assert_ne!(old_raw, raw);
            assert_eq!(object_id(&mut store, raw)?, id);
            assert_eq!(reference_raw(&mut store, &clone)?, raw);
            assert_eq!((raw & OFFSET_MASK) as usize, after.locations[&id]);
            let child_raw = reference_raw(&mut store, &child_alias)?;
            assert_ne!(
                old_child_raw, child_raw,
                "GC did not rewrite the child alias"
            );
            assert_eq!(object_id(&mut store, child_raw)?, child_id);
            assert_eq!(
                (child_raw & OFFSET_MASK) as usize,
                after.locations[&child_id]
            );
            read_host(&mut store, &instance, &child_alias, child)?;
            assert_eq!(
                scalar.get(&mut store).unwrap_i64() as u64,
                old_raw,
                "pointer-shaped scalar was treated as a reference"
            );
            let Val::TransactionRef(reference) = ordinary.get(&mut store) else {
                bail!("ordinary TRef global did not return its typed value")
            };
            assert_eq!(reference.object_raw(store.as_context_mut().0), Some(raw));
            read_host(&mut store, &instance, &alias, 10)?;
            read(&mut store, &instance, child)?;
        }
    }
    {
        let (mut store, instance) = open_fixture(directory.path(), false)?;
        read(&mut store, &instance, 71)?;
        mutate(&mut store, &instance, 84)?;
        let before = facts(&mut store)?;
        collect(&mut store)?;
        assert_physical_only(&before, &facts(&mut store)?);
        read(&mut store, &instance, 84)?;
    }
    let (mut store, instance) = open_fixture(directory.path(), false)?;
    read(&mut store, &instance, 84)
}

#[test]
fn moving_offset_gc_consecutive_cycles_without_application_transactions() -> Result<()> {
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open_fixture(directory.path(), true)?;
        let before = facts(&mut store)?;
        collect(&mut store)?;
        let first = facts(&mut store)?;
        assert_physical_only(&before, &first);

        // No guest call, mutation or instantiation occurs between these two
        // collections. The second move must carry the first move's authority.
        collect(&mut store)?;
        let second = facts(&mut store)?;
        assert_physical_only(&first, &second);
        assert_eq!(second.logical_json(), before.logical_json());
        read(&mut store, &instance, 20)?;
    }
    let (mut store, instance) = open_fixture(directory.path(), false)?;
    read(&mut store, &instance, 20)
}

// Capture only numbers, never a mapped source or retained graph view that
// could itself pin the old chunks across the next collection.
fn object_chunk_blocks(
    store: &mut Store<()>,
    objects: &Facts,
) -> Result<BTreeMap<u32, (u32, u32)>> {
    store
        .as_context_mut()
        .0
        .transaction_state()
        .durable_gc_log_for_test()
        .gc_page_reader()?
        .with_region_view(0, |view| {
            let mut blocks = BTreeMap::new();
            for &offset in objects.locations.values() {
                let block = u32::try_from(offset / view.block_size())?;
                let meta = view.block_meta(block)?;
                ensure!(
                    meta.is_active_or_sealed()?,
                    "live record has no allocated chunk"
                );
                ensure!(meta.chunk_blocks > 0, "live record has an empty chunk span");
                let end = meta
                    .chunk_start
                    .checked_add(meta.chunk_blocks)
                    .context("object chunk extent overflow")?;
                ensure!(
                    (meta.chunk_start..end).contains(&block),
                    "record is outside its allocator chunk"
                );
                for member in meta.chunk_start..end {
                    let generation = view.block_generation(member)?;
                    blocks.insert(member, (generation, meta.chunk_start));
                }
            }
            Ok(blocks)
        })
}

fn old_object_chunks_retired_and_reused(
    store: &mut Store<()>,
    old: &BTreeMap<u32, (u32, u32)>,
) -> Result<bool> {
    store
        .as_context_mut()
        .0
        .transaction_state()
        .durable_gc_log_for_test()
        .gc_page_reader()?
        .with_region_view(0, |view| {
            let mut reused = false;
            for (&block, &(generation, chunk)) in old {
                let meta = view.block_meta(block)?;
                let active = meta.is_active_or_sealed()?;
                ensure!(!active || meta.generation != generation,
                    "old object chunk {chunk}, block {block}, remains allocated at generation {generation}");
                ensure!(meta.generation >= generation,
                    "old block {block} allocation generation went backwards");
                // Native allocation advances a retired extent's generation;
                // retirement and orphan repair preserve it. A later allocation
                // may already have retired again before this observation.
                reused |= meta.generation > generation;
            }
            Ok(reused)
        })
}

#[test]
fn moving_offset_gc_retires_and_reuses_old_object_chunks() -> Result<()> {
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open_fixture(directory.path(), true)?;
        // Initial ordinary object chunks can also carry type layouts. Move
        // once first so the sources under test are dedicated moving copies.
        collect(&mut store)?;
        let copied = facts(&mut store)?;
        let old = object_chunk_blocks(&mut store, &copied)?;
        assert!(!old.is_empty());

        let report = collect(&mut store)?;
        assert_physical_only(&copied, &facts(&mut store)?);
        for &(_, chunk) in old.values() {
            assert!(
                report.reclaimed_chunks.contains(&chunk),
                "moving collection did not report retiring source chunk {chunk}"
            );
        }
        let mut reused = old_object_chunks_retired_and_reused(&mut store, &old)?;
        // Observe subsequent real native allocations, without requesting a
        // particular address or changing allocator metadata in the fixture.
        for _ in 0..8 {
            if reused {
                break;
            }
            let before = facts(&mut store)?;
            collect(&mut store)?;
            assert_physical_only(&before, &facts(&mut store)?);
            reused = old_object_chunks_retired_and_reused(&mut store, &old)?;
        }
        assert!(
            reused,
            "retired object chunks were never reused by later allocations"
        );
        read(&mut store, &instance, 20)?;
    }
    let (mut store, instance) = open_fixture(directory.path(), false)?;
    read(&mut store, &instance, 20)
}

#[test]
fn moving_offset_gc_updates_selected_width_host_table_slots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open_fixture(directory.path(), true)?;
    let alias = host_alias(&mut store, &instance, "get")?;
    let old = reference_raw(&mut store, &alias)?;
    let table = Table::new(
        &mut store,
        TableType::new(RefType::new_transactional(true, HeapType::Any), 2, None),
        Ref::Any(None),
    )?;
    // Checked Wasm TTables are deliberately unsupported. Seed an independently
    // allocated host table's actual selected-width slots to qualify the common
    // physical table-root fixup visitor without claiming durable table support.
    {
        let opaque = store.as_context_mut().0;
        // SAFETY: exclusive quiescent Store; no calls, growth, GC or removal
        // occur while these disclosed slots are held.
        let slots = unsafe { table.transaction_root_slots(opaque) };
        assert_eq!(slots.len(), 2);
        for slot in slots {
            let TransactionRootSlot::Native(slot) = slot else {
                bail!("native table slot required")
            };
            unsafe { slot.as_ptr().write(old) };
        }
    }
    let before = facts(&mut store)?;
    collect(&mut store)?;
    assert_physical_only(&before, &facts(&mut store)?);
    let fresh = reference_raw(&mut store, &alias)?;
    assert_ne!(old, fresh);
    assert_eq!(
        table.transaction_root_handles(store.as_context_mut().0),
        [fresh, fresh]
    );
    read_host(&mut store, &instance, &alias, 10)
}

fn make_volatile_only_child(store: &mut Store<()>, instance: &Instance) -> Result<(u64, u64)> {
    call_void(store, instance, "make-orphan")?;
    let child_raw = export_raw(store, instance, "get-orphan")?;
    let child = object_id(store, child_raw)?;
    call_void(store, instance, "hold-only-volatile")?;
    assert!(
        matches!(
            DirectRef::decode(export_raw(store, instance, "get-volatile")?)?,
            DirectRef::Volatile(_)
        ),
        "owner was promoted; fixture does not isolate a volatile edge"
    );
    let retained_child_raw = export_raw(store, instance, "get-only-volatile-child")?;
    assert_eq!(
        retained_child_raw, child_raw,
        "clearing the durable root rewrote the volatile owner's child edge"
    );
    assert_eq!(object_id(store, retained_child_raw)?, child);
    Ok((child, retained_child_raw))
}

#[test]
fn moving_offset_gc_protects_persistent_child_reachable_only_through_volatile_owner() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let child;
    let old;
    {
        let (mut store, instance) = open_fixture(directory.path(), true)?;
        (child, old) = make_volatile_only_child(&mut store, &instance)?;
        assert!(
            !facts(&mut store)?.objects.contains_key(&child),
            "child still has a durable root; this would not test the volatile-only path"
        );
        let report = collect(&mut store)?;
        assert!(report.marked_objects >= 5);
        let fresh = export_raw(&mut store, &instance, "get-only-volatile-child")?;
        assert_ne!(
            old, fresh,
            "volatile object's stored incoming edge was not rewritten"
        );
        assert_eq!(object_id(&mut store, fresh)?, child);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "read-only-volatile-child")?
                .call(&mut store, ())?,
            909
        );
    }
    // Dropping the old Store loses the volatile owner. Recovery must not turn
    // that runtime edge into a durable root or resurrect its former child.
    let (mut store, instance) = open_fixture(directory.path(), false)?;
    read(&mut store, &instance, 20)?;
    collect(&mut store)?;
    assert!(!facts(&mut store)?.objects.contains_key(&child));
    assert!(object_id(&mut store, old).is_err());
    Ok(())
}

fn child(directory: &Path, mode: &str, cut: Option<&str>) -> Result<Output> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            CHILD_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(TEST_DIRECTORY, directory)
        .env(TEST_MODE, mode)
        .env(COLLECTOR_ENV, collector_env_name(fixture_collector()))
        .env_remove(CRASH_ENV);
    if let Some(cut) = cut {
        command.env(CRASH_ENV, cut);
    }
    Ok(command.output()?)
}

fn child_succeeded(output: &Output) {
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "ignored child entry was not selected"
    );
}

#[test]
#[ignore = "subprocess entry; invoked with a private directory and crash boundary"]
fn moving_offset_gc_crash_child() -> Result<()> {
    let directory =
        PathBuf::from(std::env::var_os(TEST_DIRECTORY).context("missing child directory")?);
    let mode = std::env::var(TEST_MODE)?;
    let create = mode != "second";
    let (mut store, instance) = open_fixture(&directory, create)?;
    if mode == "second" {
        mutate(&mut store, &instance, 71)?;
    }
    if mode == "volatile" {
        let (id, raw) = make_volatile_only_child(&mut store, &instance)?;
        std::fs::write(
            directory.join("volatile.json"),
            serde_json::to_vec(&[id, raw])?,
        )?;
    }
    std::fs::write(
        directory.join("before.json"),
        serde_json::to_vec(&facts(&mut store)?.logical_json())?,
    )?;
    collect(&mut store)?;
    ensure!(
        mode == "prepare-second",
        "coordinator did not terminate at the requested crash cut"
    );
    Ok(())
}

#[test]
fn moving_offset_gc_crash_matrix_recovers_first_and_carried_second_move() -> Result<()> {
    for mode in ["first", "second", "volatile"] {
        for cut in CUTS {
            let directory = tempfile::tempdir()?;
            if mode == "second" {
                child_succeeded(&child(directory.path(), "prepare-second", None)?);
            }
            let output = child(directory.path(), mode, Some(cut))?;
            assert_eq!(
                output.status.code(),
                Some(77),
                "{mode}/{cut} did not reach crash hook:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let before: serde_json::Value =
                serde_json::from_slice(&std::fs::read(directory.path().join("before.json"))?)?;
            let expected = if mode == "second" { 71 } else { 20 };
            {
                let (mut store, instance) = open_fixture(directory.path(), false)?;
                assert_eq!(
                    facts(&mut store)?.logical_json(),
                    before,
                    "{mode}/{cut} changed application versions or published an ordinary root LP"
                );
                read(&mut store, &instance, expected)?;
                if mode == "volatile" {
                    let [id, raw]: [u64; 2] = serde_json::from_slice(&std::fs::read(
                        directory.path().join("volatile.json"),
                    )?)?;
                    collect(&mut store)?;
                    assert!(!facts(&mut store)?.objects.contains_key(&id));
                    assert!(object_id(&mut store, raw).is_err());
                }
                mutate(&mut store, &instance, 84)?;
                let before = facts(&mut store)?;
                collect(&mut store)?;
                assert_physical_only(&before, &facts(&mut store)?);
                read(&mut store, &instance, 84)?;
            }
            let (mut store, instance) = open_fixture(directory.path(), false)?;
            read(&mut store, &instance, 84)?;
        }
    }
    Ok(())
}

#[test]
fn moving_offset_gc_recovery_rejects_corrupted_selected_record_and_edge() -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    for edge in [false, true] {
        let directory = tempfile::tempdir()?;
        let (_, log) = paths(directory.path());
        let offset;
        {
            let (mut store, instance) = open_fixture(directory.path(), true)?;
            collect(&mut store)?;
            let raw = export_raw(&mut store, &instance, "get")?;
            offset = raw & OFFSET_MASK;
        }
        // A selected root addresses the outer 24-byte data header. The struct
        // has a 32-byte object header followed by fixed 20-byte value slots.
        // Leave the committed move proof/checksums unchanged: admission must
        // reject both a changed scalar body and a changed physical edge.
        let at = offset + 24 + 32 + if edge { 20 + 4 } else { 4 };
        let image = std::fs::read(&log)?;
        let mut file = std::fs::OpenOptions::new().write(true).open(&log)?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&[image[usize::try_from(at)?] ^ 0x04])?;
        file.sync_all()?;
        drop(file);
        let what = if edge { "edge" } else { "record body" };
        if crate::runtime::transaction::derived::GC_CERTIFIES_PAYLOAD {
            assert!(
                open_fixture(directory.path(), false).is_err(),
                "corrupt selected {what} was admitted"
            );
        } else if edge {
            // In-place homes: the seal certifies frames only, but recovery's
            // walk from the roots still finds no committed record at the
            // changed word.
            let error = open_fixture(directory.path(), false)
                .err()
                .context("a corrupt edge was admitted")?;
            assert!(
                format!("{error:#}").contains("edge is absent from selected topology"),
                "{error:#}"
            );
        } else {
            // In-place homes: commits after the move overwrite the copies'
            // payloads, so the moving seal certifies frames only and a
            // framing-preserving scalar change is not detected (design
            // 2026-11-20, risk R8).
            open_fixture(directory.path(), false)
                .with_context(|| format!("a frame-only seal refused a changed {what}"))?;
        }
    }
    Ok(())
}

mod overlap;

#[cfg(feature = "transaction-gc-parallel")]
mod parallel_gc {
    use super::*;

    /// Run a fixture test body with `collector` bound.
    fn with_collector(
        collector: crate::TransactionPersistentCollector,
        body: fn() -> Result<()>,
    ) -> Result<()> {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FIXTURE_COLLECTOR.with(|c| c.set(None));
            }
        }
        let _reset = Reset;
        FIXTURE_COLLECTOR.with(|c| c.set(Some(collector)));
        assert!(
            collector.runs_moving_epoch(),
            "{collector:?} runs no moving epoch"
        );
        body()
    }

    /// The completed-cycle moving suite with ParallelSnapshot bound (item E):
    /// the moving epoch is shared, so every fixture above must hold unchanged.
    /// The unfinished-trace rebind is RetainedGraph-cursor specific in `overlap`;
    /// its ParallelSnapshot counterpart is in `state/parallel_snapshot/tests`.
    mod parallel_snapshot {
        macro_rules! with_parallel_snapshot {
            ($($name:ident),* $(,)?) => {$(
                #[test]
                fn $name() -> crate::Result<()> {
                    super::with_collector(
                        crate::TransactionPersistentCollector::ParallelSnapshot,
                        super::$name,
                    )
                }
            )*};
        }
        with_parallel_snapshot!(
            moving_offset_gc_preserves_graph_versions_and_owned_aliases_across_two_reopens,
            moving_offset_gc_consecutive_cycles_without_application_transactions,
            moving_offset_gc_retires_and_reuses_old_object_chunks,
            moving_offset_gc_updates_selected_width_host_table_slots,
            moving_offset_gc_protects_persistent_child_reachable_only_through_volatile_owner,
            moving_offset_gc_crash_matrix_recovers_first_and_carried_second_move,
            moving_offset_gc_recovery_rejects_corrupted_selected_record_and_edge,
        );
    }
}
