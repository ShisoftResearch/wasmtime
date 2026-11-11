use super::*;

#[test]
fn ranged_allocator_matches_real_bulk_snapshot_and_explicit_end() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let first = runtime.acquire_log_segment()?;
    let released = runtime.acquire_log_segment()?;
    let last = runtime.acquire_log_segment()?;
    runtime.release_log_segment_reusable(released)?;
    let permit = runtime.begin_persistent_gc()?;
    let old = runtime.capture_durable_stream_allocator(&permit)?;
    let header = runtime.capture_durable_stream_allocator_header(&permit)?;
    let mut actual = Vec::new();
    let mut after = None;
    while let Some(entry) =
        runtime.capture_durable_stream_allocator_entry(&permit, &header, after)?
    {
        after = Some(entry.0.stream_id());
        actual.push(entry);
    }
    assert_eq!(actual, old.assigned);
    assert_eq!(actual, vec![(first, None), (last, None)]);
    assert_eq!(header.next_stream_id, old.next_stream_id);
    assert_eq!(header.selected_birth_floor, old.selected_birth_floor);
    assert_eq!(header.assigned_len, actual.len());
    assert!(
        runtime
            .capture_durable_stream_allocator_entry(&permit, &header, after)?
            .is_none()
    );
    Ok(())
}

#[test]
fn same_count_scope_and_lease_substitution_invalidates_before_exposure() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let lease = runtime.acquire_log_segment()?;
    let permit = runtime.begin_persistent_gc()?;
    let first = runtime.capture_durable_stream_allocator_header(&permit)?;
    let scope = ControlScope {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
    };
    // Fault injection uses the same mutation helper as real binding. The count
    // and scalar floors stay identical, so only identity freshness rejects it.
    runtime
        .lock_log_segments()?
        .set_assigned_scope(lease.stream_id(), scope);
    let scoped = runtime.capture_durable_stream_allocator_header(&permit)?;
    assert_eq!(first.assigned_len, scoped.assigned_len);
    assert_eq!(first.next_stream_id, scoped.next_stream_id);
    assert_ne!(first, scoped);
    assert!(
        runtime
            .capture_durable_stream_allocator_entry(&permit, &first, None)
            .is_err()
    );
    assert_eq!(
        runtime.capture_durable_stream_allocator_entry(&permit, &scoped, None)?,
        Some((lease, Some(scope)))
    );
    {
        let mut registry = runtime.lock_log_segments()?;
        let replacement = lease.lease_id.checked_add(1).unwrap();
        registry.invalidate_capture_observation();
        registry
            .assigned_log_segment_stream_ids
            .get_mut(&lease.stream_id())
            .unwrap()
            .lease_id = replacement;
    }
    let replaced = runtime.capture_durable_stream_allocator_header(&permit)?;
    assert_eq!(scoped.assigned_len, replaced.assigned_len);
    assert_eq!(scoped.next_stream_id, replaced.next_stream_id);
    assert_ne!(scoped, replaced);
    assert!(
        runtime
            .capture_durable_stream_allocator_entry(&permit, &scoped, None)
            .is_err()
    );
    Ok(())
}

#[test]
fn foreign_permit_release_and_failed_preflight_preserve_capture_contract() -> Result<()> {
    let runtime = TransactionRegionRuntime::default();
    let lease = runtime.acquire_log_segment()?;
    let foreign = TransactionRegionRuntime::default();
    let foreign_lease = foreign.acquire_log_segment()?;
    let permit = runtime.begin_persistent_gc()?;
    let header = runtime.capture_durable_stream_allocator_header(&permit)?;
    assert!(
        foreign
            .capture_durable_stream_allocator_header(&permit)
            .is_err()
    );
    runtime.release_log_segment_reusable(foreign_lease)?;
    assert!(
        runtime
            .restore_durable_stream_allocator(None, [u32::MAX])
            .is_err()
    );
    assert_eq!(
        header,
        runtime.capture_durable_stream_allocator_header(&permit)?
    );
    runtime.release_log_segment_reusable(lease)?;
    assert!(
        runtime
            .capture_durable_stream_allocator_entry(&permit, &header, None)
            .is_err()
    );
    Ok(())
}
