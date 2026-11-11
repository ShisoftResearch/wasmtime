//! Real Store/Wasm publications, without fabricated LPs or admission bypasses.
//!
//! These standalone views never run another collector while they exist. A
//! native caller permitting other GC must hold an external source-retirement
//! fence: owning the mapped backing alone does not preserve physical E sources.
//! Reopen tests drop every old view and Store, retaining only encoded cut bytes,
//! numeric identities and expected committed versions. Public GC checkpoint
//! persistence is tested separately by durable_gc_integration_tests.

use super::*;
use crate::runtime::transaction::{ObjectPayload, ObjectValue};
use crate::{Config, Engine, Instance, Module, Store};

const GRAPH: &str = r#"
(module
  (rec
    (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))))
    (type $Array (tarray (mut (tref null $Node)))))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (pglobal $other (mut (tref null $Node)) (tref.null $Node))
  (pglobal $array (mut (tref null $Array)) (tref.null $Array))
  (pglobal $temporary (mut (tref null $Node)) (tref.null $Node))
  (tfunc (export "seed")
    (tglobal.set $root (tstruct.new $Node (i32.const 10) (tref.null $Node)))
    (tglobal.set $other (tstruct.new $Node (i32.const 20) (tref.null $Node)))
    (tglobal.set $array (tarray.new $Array (tglobal.get $root) (i32.const 4)))
    (tarray.set $Array (tref.cast_write (tglobal.get $array)) (i32.const 1) (tglobal.get $other)))
  (tfunc (export "mutate")
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 77))
    (tstruct.set $Node $next (tref.cast_write (tglobal.get $root)) (tglobal.get $other))
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $other)) (i32.const 88))
    (tarray.set $Array (tref.cast_write (tglobal.get $array)) (i32.const 1) (tglobal.get $root)))
  (tfunc (export "value") (result i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $root))))
  (tfunc (export "slot_value") (param i32) (result i32)
    (tstruct.get $Node $value (tref.cast_read
      (tarray.get $Array (tref.cast_read (tglobal.get $array)) (local.get 0)))))
  (tfunc (export "abort_change")
    (tglobal.set $temporary (tstruct.new $Node (i32.const 999) (tref.null $Node)))
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 999))
    (tarray.set $Array (tref.cast_write (tglobal.get $array)) (i32.const 1) (tglobal.get $temporary))
    unreachable)
  (tfunc (export "publish_extra")
    (tglobal.set $temporary (tstruct.new $Node (i32.const 123) (tglobal.get $root))))
  (tfunc (export "clear_extra") (tglobal.set $temporary (tref.null $Node))))
"#;

fn engine_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    Ok((engine, module))
}

#[derive(Clone, Copy, Debug)]
struct Ids {
    root: u64,
    other: u64,
    array: u64,
}

// Identity discovery only; the edge/value oracle is the independent Wasm
// fixture above, not a traversal of the live ObjectTable during an E read.
fn seed_ids(store: &Store<()>) -> Result<Ids> {
    let table = store.transaction_object_table();
    let (mut root, mut other, mut array) = (None, None, None);
    for id in table.persistent_object_ids()? {
        match table.payload(id)? {
            ObjectPayload::Struct(fields) => match fields.first() {
                Some(ObjectValue::I32(10)) => root = Some(id.object_index),
                Some(ObjectValue::I32(20)) => other = Some(id.object_index),
                _ => bail!("unexpected seed object"),
            },
            ObjectPayload::Array(elements) => {
                ensure!(
                    elements.len() == 4 && array.is_none(),
                    "unexpected seed array"
                );
                array = Some(id.object_index);
            }
        }
    }
    Ok(Ids {
        root: root.context("missing seed root")?,
        other: other.context("missing seed other")?,
        array: array.context("missing seed array")?,
    })
}

fn current_versions(store: &Store<()>) -> Result<BTreeMap<u64, u32>> {
    let mut result = None;
    let supported = store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            ensure!(result.is_none(), "snapshot callback repeated");
            result = Some(retained::current_inventory(recovered)?.versions().clone());
            Ok(())
        })?;
    ensure!(supported, "real Store has no recovered snapshot");
    result.context("snapshot callback did not run")
}

fn capture(store: &Store<()>) -> Result<(Vec<u8>, RetainedGraphView)> {
    let log = &store.transaction_state().durable_log;
    let reader = log.gc_page_reader()?;
    let mut result = None;
    let supported = log.with_recovered_region_snapshot(&mut |recovered, _| {
        ensure!(result.is_none(), "snapshot callback repeated");
        let cut = RetainedObjectCut::capture(recovered, &reader)?;
        result = Some((
            cut.encode()?,
            RetainedGraphView::new(recovered, &cut, &reader)?,
        ));
        Ok(())
    })?;
    ensure!(supported, "real Store has no recovered snapshot");
    result.context("capture callback did not run")
}

fn restore(store: &Store<()>, encoded: &[u8]) -> Result<RetainedGraphView> {
    let cut = RetainedObjectCut::decode(encoded)?;
    let log = &store.transaction_state().durable_log;
    let reader = log.gc_page_reader()?;
    let mut result = None;
    let supported = log.with_recovered_region_snapshot(&mut |recovered, _| {
        ensure!(result.is_none(), "snapshot callback repeated");
        result = Some(RetainedGraphView::new(recovered, &cut, &reader)?);
        Ok(())
    })?;
    ensure!(supported, "reopened Store has no recovered snapshot");
    result.context("restore callback did not run")
}

fn prepare(view: &mut RetainedGraphView, object: u64) -> Result<()> {
    let budget = ReadBudget { bytes: 56, work: 1 };
    for _ in 0..10000 {
        let progress = view.prepare_object(object, budget)?;
        ensure!(
            progress.bytes <= budget.bytes && progress.work <= budget.work,
            "preparation exceeded slice"
        );
        if progress.done {
            return Ok(());
        }
        ensure!(
            progress.work > 0,
            "source preparation made no progress with the minimum budget"
        );
    }
    bail!("small fixture source preparation did not terminate")
}

fn item(view: &RetainedGraphView, object: u64, cursor: u64) -> Result<(Option<u64>, u64)> {
    match view.edge_at(object, cursor, ReadBudget { bytes: 20, work: 1 })? {
        ScanRead::Item {
            target,
            next_cursor,
            bytes,
            work,
        } => {
            ensure!(
                bytes <= 20 && work == 1 && next_cursor > cursor,
                "invalid bounded edge progress"
            );
            Ok((target, next_cursor))
        }
        other => bail!("expected prepared source item, got {other:?}"),
    }
}

fn targets(view: &mut RetainedGraphView, object: u64) -> Result<Vec<u64>> {
    prepare(view, object)?;
    let mut targets = Vec::new();
    let mut cursor = 0;
    for _ in 0..16 {
        match view.edge_at(object, cursor, ReadBudget { bytes: 20, work: 1 })? {
            ScanRead::Item {
                target,
                next_cursor,
                bytes,
                work,
            } => {
                ensure!(
                    bytes <= 20 && work == 1 && next_cursor > cursor,
                    "invalid bounded edge progress"
                );
                targets.extend(target);
                cursor = next_cursor;
            }
            ScanRead::End { bytes, work } => {
                ensure!(bytes <= 20 && work == 1, "invalid end progress");
                return Ok(targets);
            }
            ScanRead::Yield => bail!("prepared small source unexpectedly yielded"),
        }
    }
    bail!("small fixture edge stream did not terminate")
}

#[test]
fn retained_store_commit_and_reopen_resume_old_array_version() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_module()?;
    let (encoded, ids, e_versions, resume_cursor);
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 96)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        ids = seed_ids(&store)?;
        e_versions = current_versions(&store)?;
        let (cut, mut e) = capture(&store)?;
        encoded = cut;
        assert_eq!(
            e.edge_at(ids.array, 0, ReadBudget { bytes: 20, work: 1 })?,
            ScanRead::Yield
        );
        prepare(&mut e, ids.array)?;
        let (first, cursor) = item(&e, ids.array, 0)?;
        assert_eq!(first, Some(ids.root));
        resume_cursor = cursor;

        instance
            .get_typed_func::<(), ()>(&mut store, "mutate")?
            .call(&mut store, ())?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            77
        );
        assert_eq!(
            instance
                .get_typed_func::<i32, i32>(&mut store, "slot_value")?
                .call(&mut store, 1)?,
            77
        );
        let current = current_versions(&store)?;
        assert!(current[&ids.array] > e_versions[&ids.array]);
        assert_eq!(
            e.changed_versions(&current)?,
            BTreeSet::from([ids.root, ids.other, ids.array])
        );
        assert_eq!(item(&e, ids.array, resume_cursor)?.0, Some(ids.other));
        assert!(targets(&mut e, ids.root)?.is_empty());
        let (_, mut latest) = capture(&store)?;
        assert_eq!(targets(&mut latest, ids.root)?, vec![ids.other]);
        prepare(&mut latest, ids.array)?;
        assert_eq!(item(&latest, ids.array, resume_cursor)?.0, Some(ids.root));
        // Both views and every mapped source owner drop before native reopen.
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<i32, i32>(&mut store, "slot_value")?
            .call(&mut store, 1)?,
        77
    );
    let mut e = restore(&store, &encoded)?;
    assert_eq!(e.inventory.versions(), &e_versions);
    prepare(&mut e, ids.array)?;
    assert_eq!(item(&e, ids.array, resume_cursor)?.0, Some(ids.other));
    assert!(targets(&mut e, ids.root)?.is_empty());
    assert_eq!(
        e.changed_versions(&current_versions(&store)?)?,
        BTreeSet::from([ids.root, ids.other, ids.array])
    );
    Ok(())
}

#[test]
fn retained_store_trap_aborts_private_allocation_and_committed_version_changes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        &directory.path().join("memory"),
        &directory.path().join("log"),
        96,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    let ids = seed_ids(&store)?;
    let before = current_versions(&store)?;
    let (_, mut e) = capture(&store)?;
    assert!(
        instance
            .get_typed_func::<(), ()>(&mut store, "abort_change")?
            .call(&mut store, ())
            .is_err()
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        10
    );
    assert_eq!(
        instance
            .get_typed_func::<i32, i32>(&mut store, "slot_value")?
            .call(&mut store, 1)?,
        20
    );
    let after = current_versions(&store)?;
    assert_eq!(
        after, before,
        "abort/private allocations must not enter committed inventory or record versions"
    );
    assert!(e.changed_versions(&after)?.is_empty());
    prepare(&mut e, ids.array)?;
    assert_eq!(item(&e, ids.array, 1)?.0, Some(ids.other));
    instance
        .get_typed_func::<(), ()>(&mut store, "mutate")?
        .call(&mut store, ())?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        77
    );
    assert_eq!(item(&e, ids.array, 1)?.0, Some(ids.other));
    assert_eq!(
        e.changed_versions(&current_versions(&store)?)?,
        BTreeSet::from([ids.root, ids.other, ids.array])
    );
    Ok(())
}

#[test]
fn retained_store_reopen_inventory_includes_unrooted_post_e_publication() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_module()?;
    let (encoded, ids, e_versions, extra);
    {
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 96)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        ids = seed_ids(&store)?;
        e_versions = current_versions(&store)?;
        let (cut, e) = capture(&store)?;
        encoded = cut;
        instance
            .get_typed_func::<(), ()>(&mut store, "publish_extra")?
            .call(&mut store, ())?;
        let published = current_versions(&store)?;
        let added = e.changed_versions(&published)?;
        // These are physical record versions. The direct policy republishes
        // the closed graph even when an object's semantic contents are equal.
        #[cfg(not(feature = "transaction-address-offset"))]
        assert_eq!(added.len(), 1);
        #[cfg(feature = "transaction-address-offset")]
        assert_eq!(added, published.keys().copied().collect());
        let fresh = added
            .iter()
            .copied()
            .filter(|id| !e.contains(*id))
            .collect::<BTreeSet<_>>();
        assert_eq!(fresh.len(), 1);
        extra = *fresh
            .first()
            .context("new publication missing from inventory")?;
        assert!(!e.contains(extra));
        assert!(e.validate_root(extra).is_err());
        instance
            .get_typed_func::<(), ()>(&mut store, "clear_extra")?
            .call(&mut store, ())?;
        assert!(
            !store
                .transaction_state()
                .persistent_root_ids()?
                .iter()
                .any(|id| id.object_index == extra)
        );
        let after_clear = current_versions(&store)?;
        assert_eq!(
            after_clear.keys().collect::<Vec<_>>(),
            published.keys().collect::<Vec<_>>(),
            "root removal does not remove committed object inventory"
        );
        #[cfg(not(feature = "transaction-address-offset"))]
        assert_eq!(after_clear, published);
        #[cfg(feature = "transaction-address-offset")]
        assert!(
            after_clear
                .iter()
                .all(|(id, version)| *version > published[id])
        );
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        10
    );
    let current = current_versions(&store)?;
    assert!(
        current.contains_key(&extra),
        "unrooted post-E publication was lost from recovery inventory"
    );
    assert!(
        !store
            .transaction_object_table()
            .persistent_object_ids()?
            .iter()
            .any(|id| id.object_index == extra),
        "fixture must exercise a source absent from the recovered resident table"
    );
    let mut e = restore(&store, &encoded)?;
    assert_eq!(e.inventory.versions(), &e_versions);
    #[cfg(not(feature = "transaction-address-offset"))]
    assert_eq!(e.changed_versions(&current)?, BTreeSet::from([extra]));
    #[cfg(feature = "transaction-address-offset")]
    assert_eq!(
        e.changed_versions(&current)?,
        current.keys().copied().collect()
    );
    assert!(!e.contains(extra));
    assert_eq!(
        targets(&mut e, ids.array)?,
        vec![ids.root, ids.other, ids.root, ids.root]
    );
    // The new source can be prepared from the unfiltered current scan even
    // though no current persistent root admits it into the live ObjectTable.
    let (_, mut latest) = capture(&store)?;
    assert_eq!(targets(&mut latest, extra)?, vec![ids.root]);
    Ok(())
}

#[test]
fn retained_fresh_factory_matches_replayed_current_sources() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        &directory.path().join("memory"),
        &directory.path().join("log"),
        96,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    for action in ["seed", "mutate", "abort_change", "publish_extra"] {
        let result = instance
            .get_typed_func::<(), ()>(&mut store, action)?
            .call(&mut store, ());
        if action == "abort_change" {
            assert!(result.is_err());
        } else {
            result?;
        }
        let log = &store.transaction_state().durable_log;
        let reader = log.gc_page_reader()?;
        assert!(log.with_recovered_region_snapshot(&mut |recovered, _| {
            let (fresh_cut, fresh) = RetainedGraphView::capture_current(recovered, &reader)?;
            let replayed_cut = RetainedObjectCut::capture(recovered, &reader)?;
            assert_eq!(fresh_cut, replayed_cut);
            let replayed = RetainedGraphView::new(recovered, &replayed_cut, &reader)?;
            assert_eq!(fresh.inventory.versions(), replayed.inventory.versions());
            for &object in fresh.inventory.versions().keys() {
                assert_eq!(
                    fresh.inventory.materialize(object)?,
                    replayed.inventory.materialize(object)?
                );
            }
            Ok(())
        })?);
    }
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "value")?
            .call(&mut store, ())?,
        77
    );
    Ok(())
}
