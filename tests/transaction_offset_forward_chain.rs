//! Native offset-chain regressions. See the sibling README for observation limits.
#![cfg(all(feature = "transaction-address-offset", unix))]

use std::collections::BTreeMap;
use std::path::Path;
use wasmtime::_internal::transaction_persistence::{
    fail_next_commit_before_lp_for_test, offset_forward_chain_publications_for_test,
    reopen_and_recover_file_backed_region,
};
use wasmtime::{
    Collector, Config, Engine, Instance, Module, OwnedTransactionAnyRef, RootScope, Store,
    TransactionAnyRef, TransactionBuildComponents, TransactionComponentConfig,
    TransactionLoggingScheme, TransactionPersistentCollector, TransactionPersistentGcConfig,
    TransactionStorageConfig, TransactionStorageMode, TransactionVisibilityMode,
};

const GRAPH: &str = include_str!("transaction_offset_forward_chain/graph.wat");
const OBJECTS: usize = 128 + 1 + 1 + 1; // parents, child, parent array, value array

fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(Collector::Copying);
    Engine::new(&config)
}

/// Committed objects keep one home that later commits overwrite (Undo,
/// Redo; design D1 on offsets), instead of appending a physical version.
fn in_place_homes() -> bool {
    TransactionLoggingScheme::compiled() != TransactionLoggingScheme::Zero
}

/// Homes are overwritten before the commit point (Undo). A single-version
/// commit that fails after that point quarantines its Store: recovery
/// restores the homes from the undo images
/// (`CommitRollback::mark_irreversible_install`). The MVCC terminal commit
/// restores the homes it wrote itself and flips their version-store entries
/// back (M02 2.3.6, step 4), so its pre-commit-point failure stays an
/// in-process abort.
fn homes_before_commit() -> bool {
    TransactionLoggingScheme::compiled() == TransactionLoggingScheme::Undo
        && TransactionBuildComponents::compiled().visibility
            == TransactionVisibilityMode::SingleVersion
}

fn collector() -> wasmtime::Result<TransactionPersistentCollector> {
    [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::ParallelSnapshot,
    ]
    .into_iter()
    .find(|collector| collector.is_available())
    .ok_or_else(|| wasmtime::format_err!("enable a transaction-gc-* collector"))
}

fn open(
    directory: &Path,
    create: bool,
    collector: TransactionPersistentCollector,
) -> wasmtime::Result<(Store<()>, Instance)> {
    let engine = engine()?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, ());
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode: if create {
            TransactionStorageMode::Create { log_blocks: 64 }
        } else {
            TransactionStorageMode::Open
        },
    });
    components.persistent_collector = collector;
    store.configure_transaction_components(&module, &components)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    if create {
        instance
            .get_typed_func::<(), ()>(&mut store, "initialize")?
            .call(&mut store, ())?;
    }
    Ok((store, instance))
}

fn check(store: &mut Store<()>, instance: Instance, node: i32, array: i32) -> wasmtime::Result<()> {
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32, i32)>(&mut *store, "read")?
            .call(store, ())?,
        (node, array, 1),
        "all 128 incoming edges, persistent aliases, and the cycle must agree"
    );
    Ok(())
}

fn write(store: &mut Store<()>, instance: Instance, value: i32) -> wasmtime::Result<()> {
    assert_eq!(
        instance
            .get_typed_func::<i32, (i32, i32)>(&mut *store, "write_pair")?
            .call(store, value)?,
        (value, value),
        "struct and array must both read their staged writes"
    );
    Ok(())
}

fn abort(store: &mut Store<()>, instance: Instance) -> wasmtime::Result<()> {
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut *store, "abort_pair")?
            .call(store, ())?,
        7
    );
    Ok(())
}

// Capture before any updates. These roots stay admitted through subsequent
// commits/collections; this tests public host aliases, not raw-word stability.
struct Aliases {
    child: OwnedTransactionAnyRef,
    first: OwnedTransactionAnyRef,
    last: OwnedTransactionAnyRef,
    values: OwnedTransactionAnyRef,
}

impl Aliases {
    fn new(store: &mut Store<()>, instance: Instance) -> wasmtime::Result<Self> {
        let child = instance.get_typed_func::<(), TransactionAnyRef>(&mut *store, "child")?;
        let parent = instance.get_typed_func::<i32, TransactionAnyRef>(&mut *store, "parent")?;
        let values = instance.get_typed_func::<(), TransactionAnyRef>(&mut *store, "values")?;
        let mut scope = RootScope::new(store);
        Ok(Self {
            child: child.call(&mut scope, ())?.to_owned_rooted(&mut scope)?,
            first: parent.call(&mut scope, 0)?.to_owned_rooted(&mut scope)?,
            last: parent.call(&mut scope, 127)?.to_owned_rooted(&mut scope)?,
            values: values.call(&mut scope, ())?.to_owned_rooted(&mut scope)?,
        })
    }

    fn check(
        &self,
        store: &mut Store<()>,
        instance: Instance,
        node: i32,
        array: i32,
    ) -> wasmtime::Result<()> {
        let read =
            instance.get_typed_func::<TransactionAnyRef, (i32, i32)>(&mut *store, "read_alias")?;
        let parent =
            instance.get_typed_func::<TransactionAnyRef, i32>(&mut *store, "read_parent")?;
        let values =
            instance.get_typed_func::<TransactionAnyRef, i32>(&mut *store, "read_values")?;
        let mut scope = RootScope::new(store);
        let child = self.child.to_rooted(&mut scope)?;
        assert_eq!(read.call(&mut scope, child)?, (node, 1));
        for alias in [&self.first, &self.last] {
            let alias = alias.to_rooted(&mut scope)?;
            assert_eq!(parent.call(&mut scope, alias)?, node);
        }
        let array_alias = self.values.to_rooted(&mut scope)?;
        assert_eq!(values.call(&mut scope, array_alias)?, array);
        Ok(())
    }
}

#[test]
fn child_cow_preserves_unchanged_serialized_parent_records() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true, collector()?)?;
    let before = offset_forward_chain_publications_for_test(&mut store)?;
    assert_eq!(before.objects.len(), OBJECTS);
    assert_eq!(
        instance
            .get_typed_func::<i32, i32>(&mut store, "write_child")?
            .call(&mut store, 11)?,
        11
    );
    check(&mut store, instance, 11, 20)?;
    let after = offset_forward_chain_publications_for_test(&mut store)?;
    assert_eq!(before.root_object_ids, after.root_object_ids);
    let after: BTreeMap<_, _> = after
        .objects
        .iter()
        .map(|object| (object.object_id, object))
        .collect();
    assert_eq!(after.len(), OBJECTS);
    let mut changed = Vec::new();
    for old in &before.objects {
        let new = after
            .get(&old.object_id)
            .expect("unchanged logical object set");
        if old.version != new.version || old.record_bytes != new.record_bytes {
            changed.push(old.object_id);
        }
    }
    // Existing eager graph closure rewrites incoming offsets and fails here.
    // Equal bytes alone do NOT prove equal physical publication coordinates.
    assert_eq!(
        changed.len(),
        1,
        "only the child's selected serialized record may change; changed IDs: {changed:?}"
    );
    Ok(())
}

#[test]
fn child_cow_preserves_physical_parent_and_root_publications() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true, collector()?)?;
    let aliases = Aliases::new(&mut store, instance)?;
    let before = offset_forward_chain_publications_for_test(&mut store)?;
    assert_eq!(before.objects.len(), OBJECTS);
    assert!(!before.roots.is_empty());
    for value in [11, 12, 13] {
        assert_eq!(
            instance
                .get_typed_func::<i32, i32>(&mut store, "write_child")?
                .call(&mut store, value)?,
            value
        );
        check(&mut store, instance, value, 20)?;
        aliases.check(&mut store, instance, value, 20)?;
        let after = offset_forward_chain_publications_for_test(&mut store)?;
        assert_eq!(
            after.roots, before.roots,
            "ordinary child COW must preserve exact root body coordinates, versions, bytes, and stored words"
        );
        assert_eq!(after.root_object_ids, before.root_object_ids);
        let selected: BTreeMap<_, _> = after.objects.iter().map(|o| (o.object_id, o)).collect();
        assert_eq!(selected.len(), OBJECTS);
        let mut changed = Vec::new();
        for old in &before.objects {
            let new = selected[&old.object_id];
            if old.record_bytes != new.record_bytes {
                changed.push(old.object_id);
                if in_place_homes() {
                    // D1: the child's one record is its home; the commit
                    // overwrote it in place (its bytes changed above).
                    assert_eq!(
                        new.physical, old.physical,
                        "an in-place commit must overwrite the child's home"
                    );
                } else {
                    assert_ne!(
                        new.physical, old.physical,
                        "child COW must append a physical version"
                    );
                }
            } else {
                assert_eq!(
                    new, old,
                    "unchanged parent/array must keep its physical member, publication key, and stored aliases"
                );
            }
        }
        assert_eq!(changed.len(), 1, "only the child may change: {changed:?}");
    }
    Ok(())
}

#[test]
fn old_host_aliases_arrays_and_cycle_survive_updates_and_abort() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true, collector()?)?;
    let aliases = Aliases::new(&mut store, instance)?;
    check(&mut store, instance, 10, 20)?;
    for value in [21, 22, 23, 24] {
        write(&mut store, instance, value)?;
        aliases.check(&mut store, instance, value, value)?;
        abort(&mut store, instance)?;
        check(&mut store, instance, value, value)?;
        aliases.check(&mut store, instance, value, value)?;
    }
    // The last abort must not stop traversal to a later committed successor.
    write(&mut store, instance, 25)?;
    aliases.check(&mut store, instance, 25, 25)?;
    Ok(())
}

#[test]
fn repeated_file_reopen_preserves_aliases_and_later_commits() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let selected = collector()?;
    {
        let (mut store, instance) = open(directory.path(), true, selected)?;
        write(&mut store, instance, 30)?;
    }
    for value in [30, 31, 32] {
        let (mut store, instance) = open(directory.path(), false, selected)?;
        check(&mut store, instance, value, value)?;
        let aliases = Aliases::new(&mut store, instance)?;
        abort(&mut store, instance)?;
        check(&mut store, instance, value, value)?;
        write(&mut store, instance, value + 1)?;
        aliases.check(&mut store, instance, value + 1, value + 1)?;
    }
    let (mut store, instance) = open(directory.path(), false, selected)?;
    check(&mut store, instance, 33, 33)
}

#[test]
fn unsealed_durable_bodies_do_not_hide_later_commit_after_recovery() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let selected = collector()?;
    {
        let (mut store, instance) = open(directory.path(), true, selected)?;
        let write = instance.get_typed_func::<i32, (i32, i32)>(&mut store, "write_pair")?;
        fail_next_commit_before_lp_for_test(&mut store);
        let error = write.call(&mut store, 999).unwrap_err();
        assert!(
            format!("{error:#}").contains("transaction test failure before commit LP"),
            "unexpected injected failure: {error:#}"
        );
        // Discard this Store: recovery decides authority from the actual log.
    }
    {
        let (mut store, instance) = open(directory.path(), false, selected)?;
        check(&mut store, instance, 10, 20)?;
        let aliases = Aliases::new(&mut store, instance)?;
        write(&mut store, instance, 40)?;
        aliases.check(&mut store, instance, 40, 40)?;
    }
    let (mut store, instance) = open(directory.path(), false, selected)?;
    check(&mut store, instance, 40, 40)
}

fn collect(store: &mut Store<()>) -> wasmtime::Result<usize> {
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(report.complete, "unbounded quiescent cycle must complete");
    Ok(report.reclaimed_chunks.len())
}

fn gc_recovery(selected: TransactionPersistentCollector) -> wasmtime::Result<()> {
    assert!(selected.is_available());
    let directory = tempfile::tempdir()?;
    let mut retired = 0;
    for round in 0..3 {
        let (mut store, instance) = open(directory.path(), round == 0, selected)?;
        if round > 0 {
            check(
                &mut store,
                instance,
                51 + (round - 1) * 2,
                51 + (round - 1) * 2,
            )?;
        }
        let aliases = Aliases::new(&mut store, instance)?;
        let value = 50 + round * 2;
        write(&mut store, instance, value)?;
        abort(&mut store, instance)?;
        write(&mut store, instance, value + 1)?;
        let garbage = instance.get_typed_func::<i32, ()>(&mut store, "garbage")?;
        for tag in 0..8 {
            garbage.call(&mut store, tag)?;
        }
        instance
            .get_typed_func::<(), ()>(&mut store, "clear_trash")?
            .call(&mut store, ())?;
        // No active/suspended transaction or old MVCC snapshot during movement.
        for _ in 0..2 {
            retired += collect(&mut store)?;
            check(&mut store, instance, value + 1, value + 1)?;
            aliases.check(&mut store, instance, value + 1, value + 1)?;
        }
        // Host roots die here; old incoming words in persistent parents remain.
    }
    assert!(
        retired > 0,
        "fixture must exercise real dead-source chunk retirement: {selected:?}"
    );
    {
        let (mut store, instance) = open(directory.path(), false, selected)?;
        check(&mut store, instance, 55, 55)?;
        write(&mut store, instance, 56)?;
        collect(&mut store)?;
        check(&mut store, instance, 56, 56)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())?;
        collect(&mut store)?;
        assert_eq!(store.transaction_gc()?.live_objects, 0);
    }
    let (mut store, instance) = open(directory.path(), false, selected)?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "empty")?
            .call(&mut store, ())?,
        1
    );
    drop(store);
    assert!(
        reopen_and_recover_file_backed_region(&directory.path().join("log"))?
            .root_object_ids
            .is_empty()
    );
    Ok(())
}

#[test]
#[cfg(feature = "transaction-gc-reference")]
fn reference_gc_aliases_source_retirement_and_recovery() -> wasmtime::Result<()> {
    gc_recovery(TransactionPersistentCollector::Reference)
}

#[test]
#[cfg(feature = "transaction-gc-retained")]
fn retained_gc_aliases_source_retirement_and_recovery() -> wasmtime::Result<()> {
    gc_recovery(TransactionPersistentCollector::RetainedGraph)
}

#[test]
#[cfg(feature = "transaction-gc-parallel")]
fn parallel_gc_aliases_source_retirement_and_recovery() -> wasmtime::Result<()> {
    gc_recovery(TransactionPersistentCollector::ParallelSnapshot)
}

#[cfg(feature = "transaction-mvcc")]
#[path = "transaction_offset_forward_chain/snapshots.rs"]
mod snapshots;

#[test]
fn unsealed_member_keeps_its_aborted_outcome_across_gc_and_recovery() -> wasmtime::Result<()> {
    let mut checked = 0;
    for selected in [
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ]
    .into_iter()
    .filter(|c| c.is_available())
    {
        checked += 1;
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(directory.path(), true, selected)?;
            fail_next_commit_before_lp_for_test(&mut store);
            let error = instance
                .get_typed_func::<i32, (i32, i32)>(&mut store, "write_pair")?
                .call(&mut store, 999)
                .unwrap_err();
            assert!(format!("{error:#}").contains("transaction test failure before commit LP"));
        }
        {
            let (mut store, instance) = open(directory.path(), false, selected)?;
            check(&mut store, instance, 10, 20)?;
            collect(&mut store)?;
            check(&mut store, instance, 10, 20)?;
        }
        {
            let (mut store, instance) = open(directory.path(), false, selected)?;
            check(&mut store, instance, 10, 20)?;
            write(&mut store, instance, 41)?;
            collect(&mut store)?;
            check(&mut store, instance, 41, 41)?;
        }
        let (mut store, instance) = open(directory.path(), false, selected)?;
        check(&mut store, instance, 41, 41)?;
    }
    assert!(
        checked > 0,
        "at least one persistent collector must be enabled"
    );
    Ok(())
}

#[test]
fn durable_aborted_member_can_be_traversed_by_a_later_live_commit() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut store, mut instance) = open(directory.path(), true, collector()?)?;
    let mut aliases = Aliases::new(&mut store, instance)?;
    // Keep this Store/stream alive across the checkpoint. Its next body is an
    // uncovered suffix of a known stream, rather than a fresh-stream fixture.
    collect(&mut store)?;
    fail_next_commit_before_lp_for_test(&mut store);
    let error = instance
        .get_typed_func::<i32, (i32, i32)>(&mut store, "write_pair")?
        .call(&mut store, 999)
        .unwrap_err();
    assert!(format!("{error:#}").contains("transaction test failure before commit LP"));
    if homes_before_commit() {
        // Undo overwrote the homes before the failed commit point: the
        // failure is not a RAM-only abort. The Store is quarantined, and
        // recovery rolls the homes back from the aborted transaction's undo
        // images, which stay in the log as its durable members. The later
        // live commits below run on the recovered Store over that suffix.
        assert!(
            format!("{error:#}").contains("requires recovery"),
            "{error:#}"
        );
        assert!(check(&mut store, instance, 10, 20).is_err());
        drop((aliases, store));
        (store, instance) = open(directory.path(), false, collector()?)?;
        aliases = Aliases::new(&mut store, instance)?;
    }
    check(&mut store, instance, 10, 20)?;
    aliases.check(&mut store, instance, 10, 20)?;
    collect(&mut store)?;
    check(&mut store, instance, 10, 20)?;
    write(&mut store, instance, 42)?;
    check(&mut store, instance, 42, 42)?;
    aliases.check(&mut store, instance, 42, 42)?;
    collect(&mut store)?;
    aliases.check(&mut store, instance, 42, 42)?;
    drop(store);
    let (mut store, instance) = open(directory.path(), false, collector()?)?;
    check(&mut store, instance, 42, 42)
}
