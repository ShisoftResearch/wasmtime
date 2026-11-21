use super::*;

#[test]
fn direct_extern_history_pins_bridge_until_mvcc_snapshot_finishes() -> Result<()> {
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility();
    let mut store = crate::Store::<()>::default();
    store.set_transaction_region_runtime_for_test(runtime);
    let raw = {
        let mut scope = crate::RootScope::new(&mut store);
        let reference = crate::ExternRef::new(&mut scope, 197u32)?;
        let _durable =
            crate::TransactionExternRef::new_durable(&mut scope, reference, 0x4558, 197)?;
        let opaque = scope.as_context_mut().0;
        let _bridge_scope = opaque.transaction_enter_extern_scope();
        opaque.transaction_extern_handle(reference)?
    };
    let granule = GranuleId::TTable {
        instance: Some(0),
        table_index: 0,
        granule_index: 0,
    };
    assert!(matches!(
        direct_address::DirectRef::decode(raw)?,
        direct_address::DirectRef::Extern(_)
    ));
    // Shared history names the registered identity. The Store-local bridge is
    // retained conservatively while an older snapshot is registered.
    let before = TableGranuleSnapshot::new(vec![TableElementSnapshot::SelectedExternRef(
        DurableExternIdentity {
            namespace: 0x4558,
            handle: 197,
            type_layout_id: type_layout::TypeLayoutId::BUILTIN_EXTERN,
        },
    )])?;
    let after = TableGranuleSnapshot::new(vec![TableElementSnapshot::TxnRef(0)])?;
    let (commit, mut pending) = visibility.runtime().begin_pending_commit()?;
    let mut prepare = visibility.runtime().begin_prepare(commit)?;
    prepare.prepare_table(granule, || Ok(before.clone()), before.clone())?;
    drop(prepare);
    pending.publish()?;
    let snapshot = visibility.begin_snapshot()?;
    let (commit, mut pending) = visibility.runtime().begin_pending_commit()?;
    let mut prepare = visibility.runtime().begin_prepare(commit)?;
    prepare.prepare_table(granule, || panic!("table baseline already exists"), after)?;
    drop(prepare);
    pending.publish()?;

    // No physical Store slot or transaction root cell owns this bridge now;
    // only the registered snapshot can still read its historical table value.
    store.as_context_mut().0.prune_direct_extern_roots()?;
    assert_eq!(
        store
            .as_context_mut()
            .0
            .transaction_extern_root_count_for_test(),
        1
    );
    assert_eq!(
        visibility.runtime().read_table(
            SelectedVisibility::snapshot_timestamp(&snapshot),
            granule,
            || panic!("table history already exists"),
        )?,
        before
    );
    visibility.finish_snapshot(snapshot)?;
    store.as_context_mut().0.prune_direct_extern_roots()?;
    assert_eq!(
        store
            .as_context_mut()
            .0
            .transaction_extern_root_count_for_test(),
        0
    );
    Ok(())
}
