//! Scoped reuse must eliminate work without freezing mutable navigation.
use super::super::user_read::DirectUserAddressSpace;
use super::*;

#[test]
fn selection_consumes_the_already_authenticated_initial_record() -> Result<()> {
    let fixture = ChainFixture::new(1, None)?;
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    let scope = reader.scope(&user)?;
    let initial = scope.resolve(fixture.words[0])?;
    assert_eq!(reader.counters().resolved, 1);
    let selected = scope.select_version_from(initial, 1)?.unwrap();
    assert_eq!(selected.reference(), fixture.words[0]);
    assert_eq!(
        reader.counters().resolved,
        1,
        "selection resolved its input twice"
    );
    assert_eq!(
        selected.read(ObjectRead::StructField(0))?,
        DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(1)))
    );
    Ok(())
}

#[test]
fn same_permit_does_not_authorize_cross_session_record_selection() -> Result<()> {
    let fixture = ChainFixture::new(1, None)?;
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    let first = reader.scope(&user)?;
    let second = reader.scope(&user)?;
    let record = first.resolve(fixture.words[0])?;
    assert!(second.select_version_from(record, u64::MAX).is_err());
    assert_eq!(
        fixture.runtime.source_lease_usage()?.unwrap().live_leases,
        0
    );
    Ok(())
}

#[test]
fn immutable_auxiliary_is_reused_but_forward_word_is_sampled_fresh() -> Result<()> {
    let fixture = ChainFixture::new(3, None)?;
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    let admission = DirectSourceAdmission::User(&user);
    fixture.set_successor(0, fixture.words[1].as_raw(), admission)?;
    let scope = reader.scope(&user)?;
    let record = scope.resolve(fixture.words[0])?;
    assert_eq!(record.successor()?, fixture.words[1].as_raw());
    let after_first = reader.counters();
    // A legal forward-only hint update while both sources remain admitted.
    fixture.set_successor(0, fixture.words[2].as_raw(), admission)?;
    assert_eq!(record.successor()?, fixture.words[2].as_raw());
    let after_second = reader.counters();
    assert_eq!(after_second.record_ranges - after_first.record_ranges, 1);
    assert_eq!(after_second.record_bytes - after_first.record_bytes, 8);
    Ok(())
}

#[test]
fn scoped_physical_walk_retains_at_most_three_source_leases() -> Result<()> {
    let fixture = ChainFixture::new(24, Some(13))?;
    let peak = Arc::new(AtomicU64::new(0));
    let strict = DirectAddressSpace(Arc::new(AddressSpace {
        backend: fixture.space.0.backend.clone(),
        source: Arc::new(LeaseObservingSource {
            source: fixture.space.0.source.clone(),
            runtime: fixture.runtime.clone(),
            peak: peak.clone(),
        }),
        storage_key: fixture.space.0.storage_key.clone(),
        incarnation: fixture.space.0.incarnation,
        runtime: fixture.runtime.clone(),
        counters: ReadCounters::default(),
    }));
    let reader = DirectUserAddressSpace::from_strict(strict);
    let user = fixture.runtime.begin_user_transaction_region()?;
    let admission = DirectSourceAdmission::User(&user);
    // Recovery normalizes hints; restore a legal full chain to exercise every hop.
    for index in 0..fixture.words.len() - 1 {
        fixture.set_successor(index, fixture.words[index + 1].as_raw(), admission)?;
    }
    let scope = reader.scope(&user)?;
    let selected = scope
        .select_version_from(scope.resolve(fixture.words[0])?, 12)?
        .unwrap();
    assert_eq!(selected.reference(), fixture.words[11]);
    assert_eq!(reader.counters().resolved, 36); // 24 forward + 12 immutable predecessor hops.
    assert_eq!(peak.load(Ordering::Relaxed), 3);
    drop(selected);
    assert_eq!(
        fixture.runtime.source_lease_usage()?.unwrap().live_leases,
        0
    );
    Ok(())
}

#[test]
fn native_growth_keeps_admitted_prefix_reads_and_refreshes_published_geometry() -> Result<()> {
    let mut fixture = ChainFixture::new(1, None)?;
    let reader = DirectUserAddressSpace::from_strict(fixture.space.clone());
    let user = fixture.runtime.begin_user_transaction_region()?;
    let scope = reader.scope(&user)?;
    let record = scope.resolve(fixture.words[0])?;
    // Supported native growth remaps first and publishes the new header last.
    // A source adapter and old prefix proof survive; raw mapped pointers do not.
    fixture
        .region
        .bind_execution_owner(Some(fixture.runtime.storage_execution_owner()?))?;
    fixture.region.grow_to_blocks(160)?;
    assert_eq!(
        record.read(ObjectRead::StructField(0))?,
        DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(1)))
    );
    assert_eq!(
        scope.resolve(fixture.words[0])?.identity(),
        record.identity()
    );
    // This newly mapped/published block has no object allocation. Reach its
    // metadata through the old scope's refreshed geometry and reject its kind.
    let error = scope
        .reference_at_record_offset((159 * BLOCK_SIZE) as u64)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("stale direct block generation or kind"),
        "{error}"
    );
    let fresh = reader.scope(&user)?;
    assert_eq!(
        fresh.resolve(fixture.words[0])?.identity(),
        record.identity()
    );
    Ok(())
}
