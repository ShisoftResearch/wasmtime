//! Bounded receiver facts for a running Wasm mutator, never an address directory.
//! Facts cannot authorize reads after their actual segment guard has expired.
use super::*;
use crate::runtime::transaction::persist::direct_address::user_read::{
    DirectBorrowedView, DirectCollectiveFacts, DirectFrameFacts, DirectSelectedFacts,
    DirectSelectionKey, DirectUserAddressSpace,
};
use crate::runtime::transaction::region_runtime::UserTransactionRegionPermit;

const RECEIVER_CAPACITY: usize = 32;

#[derive(Debug)]
pub(crate) struct DirectMutatorState {
    enabled: bool,
    suppressed: bool,
    nonce: u64,
    workspace_revision: u64,
    cache: DirectReceiverCache,
    #[cfg(test)]
    handoffs: u64,
    #[cfg(test)]
    retained_polls: u64,
}

impl Default for DirectMutatorState {
    fn default() -> Self {
        Self {
            enabled: false,
            suppressed: false,
            nonce: 0,
            workspace_revision: 0,
            cache: DirectReceiverCache::default(),
            #[cfg(test)]
            handoffs: 0,
            #[cfg(test)]
            retained_polls: 0,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn active() -> TransactionState {
        let mut state = TransactionState::default();
        state.active = Some(TransactionId::from_raw(1));
        state.set_direct_mutator_enabled(true);
        state
    }

    struct RestoreTls(Option<TransactionId>);
    impl Drop for RestoreTls {
        fn drop(&mut self) {
            replace_current_thread_transaction(self.0);
        }
    }

    // Produce cold facts while retaining the real destination grant. No
    // payload permission, selected snapshot or borrowed view is manufactured.
    fn actual_frame_cache(
        space: &DirectUserAddressSpace,
        runtime: &crate::runtime::transaction::region_runtime::TransactionRegionRuntime,
        original: crate::runtime::transaction::direct_address::PersistentDirectRef,
        nonce: u64,
    ) -> Result<(DirectReceiverCache, DirectFrameFacts)> {
        let guard = Arc::new(runtime.begin_user_transaction_region()?);
        let collective = space
            .begin_collective(&guard, nonce)?
            .context("fixture collective unavailable")?;
        let frame = {
            let scope = space.collective_scope(&guard, &collective, nonce)?;
            let record = scope.resolve(original)?;
            record.frame_facts()?
        };
        Ok((
            DirectReceiverCache {
                segment: Some(DirectMutatorGrant {
                    space: space.clone(),
                    guard,
                    collective,
                    nonce,
                }),
                ..Default::default()
            },
            frame,
        ))
    }

    fn active_with_frame(
        space: &DirectUserAddressSpace,
        runtime: &crate::runtime::transaction::region_runtime::TransactionRegionRuntime,
        original: crate::runtime::transaction::direct_address::PersistentDirectRef,
    ) -> Result<(TransactionState, ObjectId)> {
        let mut state = active();
        state.set_shared_region_runtime(Some(runtime.clone()));
        state.set_direct_mutator_enabled(true);
        let (mut cache, frame) = actual_frame_cache(space, runtime, original, 31)?;
        let identity = frame.identity();
        cache.insert_frame(original.as_raw(), frame)?;
        let inner = state.mutator.get_mut().unwrap();
        inner.nonce = cache.segment.as_ref().unwrap().nonce;
        inner.cache = cache;
        Ok((state, identity))
    }

    fn with_certified_scalar<T>(
        malformed: bool,
        run: impl FnOnce(
            &mut TransactionState,
            &DirectUserAddressSpace,
            &crate::runtime::transaction::region_runtime::TransactionRegionRuntime,
            u64,
            GranuleId,
        ) -> Result<T>,
    ) -> Result<T> {
        let _tls = RestoreTls(replace_current_thread_transaction(None));
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        if malformed {
            // Corrupt only before any permit, selected view or read-only pin
            // exists. A successful cold extent certificate does not validate
            // each encoded value tag.
            fixture.native()?.write(
                fixture.words[0].file_offset() as usize
                    + core::mem::size_of::<crate::runtime::vm::TxDataRecordHeader>()
                    + core::mem::size_of::<crate::runtime::transaction::object_heap::TxObjectHeader>(),
                &u32::MAX.to_le_bytes(),
            )?;
        }
        let mut state = TransactionState::default();
        // The real committed fixture body has timestamp 1. Register a matching
        // MVCC snapshot through the existing recovery-floor/snapshot APIs.
        #[cfg(feature = "transaction-mvcc")]
        state.visibility.restore_timestamp_floor(1)?;
        state.set_shared_region_runtime(Some(fixture.runtime.clone()));
        state.begin()?;
        state.set_direct_mutator_enabled(true);
        let original = fixture.words[0];
        let raw = original.as_raw();
        let nonce = 31;
        let permit = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let collective = fixture.reader.begin_collective(&permit, nonce)?.unwrap();
        let scope = fixture
            .reader
            .collective_scope(&permit, &collective, nonce)?;
        let key = state.direct_selection_key(0)?;
        let record = scope
            .select_version_from_keyed(scope.resolve(original)?, &key)?
            .context("fixture body must be visible")?;
        let frame = record.frame_facts()?;
        let selected = record.selected_facts()?;
        let granule = GranuleId::Object {
            object_id: record.identity(),
        };
        let view = record
            .into_borrowed_view()?
            .context("native fixture must certify its complete immutable payload")?;
        drop(scope);
        state.acquire_granule_read(granule, key.read_version())?;
        #[cfg(not(feature = "transaction-mvcc"))]
        let witness = Some(
            fixture
                .runtime
                .capture_object_read_witness(
                    state.active_transaction_required()?,
                    granule,
                    key.read_version(),
                )?
                .context("fixture read must have a semantic witness")?,
        );
        #[cfg(feature = "transaction-mvcc")]
        let witness = None;
        {
            let inner = state.mutator.get_mut().unwrap();
            inner.nonce = nonce;
            inner.cache.segment = Some(DirectMutatorGrant {
                space: fixture.reader.clone(),
                guard: permit,
                collective,
                nonce,
            });
            inner.cache.insert_frame(raw, frame)?;
        }
        state.cache_selected(raw, key, selected);
        // Exercise production adoption, including actual guard and full State
        // context, rather than directly storing an unchecked borrowed view.
        state.cache_borrowed(raw, view, witness)?;
        run(&mut state, &fixture.reader, &fixture.runtime, raw, granule)
    }

    #[test]
    fn borrowed_context_error_clears_certified_owner_and_releases_actual_permit() -> Result<()> {
        // The managed read caches this exercises are off under in-place homes
        // (`OFFSET_CACHED_READS`).
        if !crate::runtime::transaction::components::derived::OFFSET_CACHED_READS {
            return Ok(());
        }
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        with_certified_scalar(false, |state, reader, runtime, raw, _granule| {
            let transaction = state.active.unwrap();
            let weak_permit = Arc::downgrade(
                &state
                    .mutator
                    .get_mut()
                    .unwrap()
                    .cache
                    .segment
                    .as_ref()
                    .unwrap()
                    .guard,
            );
            assert!(runtime.begin_persistent_gc().is_err());
            let mut objects = ObjectTable::default();
            let before = reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            let (value, abi) = state
                .read_direct_reference_value(&mut objects, raw, ObjectRead::StructField(0))?
                .context("adopted fixture must produce an actual warm read")?
                .into_value_and_abi()?;
            assert_eq!(value, ObjectValue::I32(1));
            // A warm numeric slot is returned in its validated builtin ABI.
            assert_eq!(abi, Some(crate::runtime::transaction::object_value::ObjectValueAbi::from_object_value(&value)?));
            let after = reader.counters();
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert_eq!(after.resolved, before.resolved);
            assert_eq!(after.record_ranges, before.record_ranges + 1);
            assert!(weak_permit.upgrade().is_some());
            assert!(
                state.mutator.get_mut().unwrap().cache.receivers[0]
                    .borrowed
                    .is_some()
            );

            replace_current_thread_transaction(Some(TransactionId::from_raw(
                transaction.as_raw() + 1,
            )));
            let error = state
                .read_direct_reference_value(&mut objects, raw, ObjectRead::StructField(0))
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("thread transaction state does not match active transaction")
            );
            assert_eq!(reader.counters(), after);
            let inner = state.mutator.get_mut().unwrap();
            assert!(inner.cache.segment.is_none());
            assert!(inner.cache.receivers.is_empty());
            assert_eq!(inner.cache.next_receiver, 0);
            assert!(weak_permit.upgrade().is_none());
            let gc = runtime.begin_persistent_gc()?;
            drop(gc);
            Ok(())
        })
    }

    #[test]
    fn root_reference_and_identity_lookups_reuse_only_live_authenticated_frames() -> Result<()> {
        use crate::runtime::transaction::direct_address::PersistentDirectRef;
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        with_certified_scalar(false, |state, reader, runtime, raw, granule| {
            let GranuleId::Object { object_id: object } = granule else {
                unreachable!()
            };
            let reference = match crate::runtime::transaction::direct_address::DirectRef::decode(raw)? {
                crate::runtime::transaction::direct_address::DirectRef::Persistent(r) => r,
                _ => unreachable!(),
            };
            let offset = reference.file_offset();
            let weak = Arc::downgrade(
                &state
                    .mutator
                    .get_mut()
                    .unwrap()
                    .cache
                    .segment
                    .as_ref()
                    .unwrap()
                    .guard,
            );
            let references = weak.strong_count();
            let before = reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            for _ in 0..8 {
                assert_eq!(state.cached_direct_reference_for_record(object, offset), Some(raw));
                assert_eq!(state.cached_direct_identity_shared(raw), Some(object));
            }
            // A hit constructs no scope, lease, resolution or Arc reference.
            assert_eq!(reader.counters(), before);
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert_eq!(weak.strong_count(), references);

            // Another object at this offset, another offset, or an unknown
            // word all fall back rather than guess.
            let other = ObjectId {
                object_index: object.object_index + 1,
            };
            assert_eq!(state.cached_direct_reference_for_record(other, offset), None);
            assert_eq!(state.cached_direct_reference_for_record(object, offset + 4), None);
            let unknown = PersistentDirectRef::new(offset + 4, reference.generation())?;
            assert_eq!(state.cached_direct_identity_shared(unknown.as_raw()), None);
            assert_eq!(state.cached_direct_identity_shared(0), None);

            // Inactive or terminal contexts take the ordinary path.
            let active = state.active.take();
            assert_eq!(state.cached_direct_reference_for_record(object, offset), None);
            assert_eq!(state.cached_direct_identity_shared(raw), None);
            state.active = active;
            state.terminal_commit_active = true;
            assert_eq!(state.cached_direct_reference_for_record(object, offset), None);
            state.terminal_commit_active = false;
            assert!(weak.upgrade().is_some());

            // Closed admission drops the segment before falling back, so no
            // fact outlives the permit that authenticated it.
            runtime.set_durable_gc_pending(true)?;
            assert_eq!(state.cached_direct_reference_for_record(object, offset), None);
            assert!(weak.upgrade().is_none());
            assert!(state.mutator.get_mut().unwrap().cache.receivers.is_empty());
            assert_eq!(state.cached_direct_identity_shared(raw), None);
            runtime.set_durable_gc_pending(false)?;
            let gc = runtime.begin_persistent_gc()?;
            drop(gc);
            Ok(())
        })
    }

    #[test]
    fn poll_retains_admitted_segment_and_hands_off_once_admission_closes() -> Result<()> {
        // The managed read caches this exercises are off under in-place homes
        // (`OFFSET_CACHED_READS`).
        if !crate::runtime::transaction::components::derived::OFFSET_CACHED_READS {
            return Ok(());
        }
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        with_certified_scalar(false, |state, reader, runtime, raw, _granule| {
            let weak = Arc::downgrade(
                &state
                    .mutator
                    .get_mut()
                    .unwrap()
                    .cache
                    .segment
                    .as_ref()
                    .unwrap()
                    .guard,
            );
            let references = weak.strong_count();
            let before = reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            assert!(state.retain_direct_mutator_segment_at_poll());
            assert_eq!(state.direct_mutator_retained_polls_for_test(), 1);
            // The same permit and receiver survive, so the next read is warm:
            // no scope, resolution, selection or pin is repeated.
            let mut objects = ObjectTable::default();
            let (value, _) = state
                .read_direct_reference_value(&mut objects, raw, ObjectRead::StructField(0))?
                .context("retained segment must still serve its warm receiver")?
                .into_value_and_abi()?;
            assert_eq!(value, ObjectValue::I32(1));
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert_eq!(reader.counters().resolved, before.resolved);
            assert_eq!(weak.strong_count(), references);
            // Retention never weakens exclusion: the live permit still blocks GC.
            assert!(runtime.begin_persistent_gc().is_err());

            // An inactive or terminal context cannot keep a segment at a poll.
            let active = state.active.take();
            assert!(!state.retain_direct_mutator_segment_at_poll());
            state.active = active;
            state.terminal_commit_active = true;
            assert!(!state.retain_direct_mutator_segment_at_poll());
            state.terminal_commit_active = false;

            // Closed admission refuses retention without clearing anything
            // itself; the caller's ordinary handoff then releases the permit
            // and its resume reports the closed admission as before.
            runtime.set_durable_gc_pending(true)?;
            assert!(!state.retain_direct_mutator_segment_at_poll());
            assert_eq!(state.direct_mutator_retained_polls_for_test(), 1);
            assert!(weak.upgrade().is_some());
            assert!(state.suspend_direct_mutator_segment()?);
            assert!(weak.upgrade().is_none());
            assert!(state.mutator.get_mut().unwrap().cache.receivers.is_empty());
            assert!(state.resume_direct_mutator_segment().is_err());
            runtime.set_durable_gc_pending(false)?;
            // Nothing is left to retain after a real handoff released it.
            assert!(!state.retain_direct_mutator_segment_at_poll());
            let gc = runtime.begin_persistent_gc()?;
            drop(gc);
            Ok(())
        })
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    #[test]
    fn borrowed_post_only_unrelated_epoch_recertifies_without_cold_scopes() -> Result<()> {
        // The managed read caches this exercises are off under in-place homes
        // (`OFFSET_CACHED_READS`).
        if !crate::runtime::transaction::components::derived::OFFSET_CACHED_READS {
            return Ok(());
        }
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        with_certified_scalar(false, |state, reader, runtime, raw, granule| {
            let old_witness = state.mutator.get_mut().unwrap().cache.receivers[0]
                .read_witness
                .unwrap();
            assert!(runtime.validate_object_read_witness(old_witness));
            // The authority is sharded (ac28da69da): an access to another
            // shard leaves the witness valid, while a read of an unrelated
            // granule in the selected object's shard invalidates the saved
            // epoch. The selected object's canonical version stays unchanged.
            let (same_shard, other_shard) =
                crate::runtime::transaction::region_runtime::TransactionRegionRuntime::object_granules_by_shard_for_test(granule);
            runtime.versioned_granule_version(other_shard)?;
            assert!(runtime.validate_object_read_witness(old_witness));
            runtime.versioned_granule_version(same_shard)?;
            assert!(!runtime.validate_object_read_witness(old_witness));
            let before = reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            let mut objects = ObjectTable::default();
            let (value, abi) = state
                .read_direct_reference_value(&mut objects, raw, ObjectRead::StructField(0))?
                .context("post-only recertification must accept the selected body")?
                .into_value_and_abi()?;
            assert_eq!(value, ObjectValue::I32(1));
            assert_eq!(abi, Some(crate::runtime::transaction::object_value::ObjectValueAbi::from_object_value(&value)?));
            let renewed = state.mutator.get_mut().unwrap().cache.receivers[0]
                .read_witness
                .context("canonical recertification must save its witness")?;
            assert_ne!(renewed, old_witness);
            assert!(runtime.validate_object_read_witness(renewed));
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            let after = reader.counters();
            assert_eq!(after.resolved, before.resolved);
            assert_eq!(after.record_ranges, before.record_ranges + 1);
            assert_eq!(after.record_bytes, before.record_bytes + 20);
            // A subsequent read validates that saved witness without another
            // authority acquisition, scope, or selected-body reconstruction.
            let (value, _) = state
                .read_direct_reference_value(&mut objects, raw, ObjectRead::StructField(0))?
                .context("renewed witness must remain usable")?
                .into_value_and_abi()?;
            assert_eq!(value, ObjectValue::I32(1));
            assert_eq!(
                state.mutator.get_mut().unwrap().cache.receivers[0].read_witness,
                Some(renewed)
            );
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert_eq!(reader.counters().record_ranges, before.record_ranges + 2);
            Ok(())
        })
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    #[test]
    fn borrowed_post_only_stale_malformed_result_falls_back_before_decoder_error() -> Result<()> {
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        with_certified_scalar(true, |state, reader, runtime, raw, granule| {
            let selected_version = state.mutator.get_mut().unwrap().cache.receivers[0]
                .borrowed
                .as_ref()
                .unwrap()
                .read_version();
            runtime.bump_versioned_granules([granule])?;
            assert_eq!(
                runtime.versioned_granule_version(granule)?,
                selected_version + 1
            );
            let before = reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            // Stop at the actual warm-path fallback signal: the fixture has no
            // canonical ObjectTable history for the subsequent strict path.
            assert!(!state.borrowed_direct_read_only_for_test(raw, ObjectRead::StructField(0))?);
            let after = reader.counters();
            assert_eq!(after.record_ranges, before.record_ranges + 1);
            assert_eq!(after.record_bytes, before.record_bytes + 20);
            assert_eq!(after.projected_slots, before.projected_slots);
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert!(
                state.mutator.get_mut().unwrap().cache.receivers[0]
                    .read_witness
                    .is_none()
            );
            Ok(())
        })
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    #[test]
    fn borrowed_post_only_recertified_decoder_error_clears_owner() -> Result<()> {
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        with_certified_scalar(true, |state, reader, runtime, raw, granule| {
            let inner = state.mutator.get_mut().unwrap();
            let weak = Arc::downgrade(&inner.cache.segment.as_ref().unwrap().guard);
            let old_witness = inner.cache.receivers[0].read_witness.unwrap();
            // An unrelated read in the selected object's authority shard
            // invalidates the witness (the authority is sharded since ac28da69da).
            let (same_shard, _) =
                crate::runtime::transaction::region_runtime::TransactionRegionRuntime::object_granules_by_shard_for_test(granule);
            runtime.versioned_granule_version(same_shard)?;
            assert!(!runtime.validate_object_read_witness(old_witness));
            let before = reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            let error = state
                .borrowed_direct_read_only_for_test(raw, ObjectRead::StructField(0))
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("unknown object value ABI tag: 4294967295")
            );
            let after = reader.counters();
            assert_eq!(after.record_ranges, before.record_ranges + 1);
            assert_eq!(after.record_bytes, before.record_bytes + 20);
            assert_eq!(after.projected_slots, before.projected_slots);
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            let inner = state.mutator.get_mut().unwrap();
            assert!(inner.cache.receivers.is_empty());
            assert!(inner.cache.segment.is_none());
            assert!(weak.upgrade().is_none());
            let gc = runtime.begin_persistent_gc()?;
            drop(gc);
            Ok(())
        })
    }

    #[test]
    fn cold_frame_insertion_rejects_foreign_guard_before_new_receiver() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (mut cache, _) = actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        let (foreign, frame) = actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        let matching = foreign.segment.as_ref().unwrap();
        frame.checked_identity(
            &matching.collective,
            &matching.guard,
            matching.nonce,
            original,
        )?;
        assert!(cache.insert_frame(original.as_raw(), frame).is_err());
        assert!(cache.receivers.is_empty());
        assert_eq!(cache.next_receiver, 0);
        assert!(cache.segment.is_some());
        assert!(fixture.runtime.begin_persistent_gc().is_err());
        Ok(())
    }

    #[test]
    fn cold_frame_insertion_requires_exact_persistent_raw_and_skips_absent_segment() -> Result<()> {
        use crate::runtime::transaction::direct_address::PersistentDirectRef;
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (mut cache, frame) =
            actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        let wrong = PersistentDirectRef::new(original.file_offset() + 4, original.generation())?;
        for raw in [wrong.as_raw(), 0] {
            assert!(cache.insert_frame(raw, frame.clone()).is_err());
            assert!(cache.receivers.is_empty());
            assert_eq!(cache.next_receiver, 0);
        }
        let mut absent = DirectReceiverCache::default();
        absent.insert_frame(0, frame)?;
        assert!(absent.receivers.is_empty());
        assert!(absent.segment.is_none());
        Ok(())
    }

    #[test]
    fn cold_frame_insertion_rejects_foreign_source_despite_matching_foreign_grant() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let other = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let (mut cache, _) =
            actual_frame_cache(&fixture.reader, &fixture.runtime, fixture.words[0], 31)?;
        let (mut foreign, frame) =
            actual_frame_cache(&other.reader, &other.runtime, other.words[0], 31)?;
        foreign.insert_frame(other.words[0].as_raw(), frame.clone())?;
        assert!(cache.insert_frame(other.words[0].as_raw(), frame).is_err());
        assert!(cache.receivers.is_empty());
        assert_eq!(cache.next_receiver, 0);
        assert!(cache.segment.is_some());
        Ok(())
    }

    #[test]
    fn cold_frame_insertion_rejects_destination_nonce_mismatch() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (mut cache, frame) =
            actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        // Isolate nonce authentication while keeping the actual source,
        // collective and guard identical. No caller-supplied grant can fix it.
        cache.segment.as_mut().unwrap().nonce = 32;
        assert!(cache.insert_frame(original.as_raw(), frame).is_err());
        assert!(cache.receivers.is_empty());
        assert_eq!(cache.next_receiver, 0);
        assert!(fixture.runtime.begin_persistent_gc().is_err());
        Ok(())
    }

    #[test]
    fn failed_frame_replacement_does_not_install_foreign_facts() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let raw = original.as_raw();
        let (mut cache, frame) =
            actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        let expected = frame.identity();
        cache.insert_frame(raw, frame)?;
        let (_foreign, bad) = actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        assert!(cache.insert_frame(raw, bad).is_err());
        assert_eq!(cache.receivers.len(), 1);
        assert_eq!(cache.receivers[0].raw, raw);
        assert_eq!(cache.next_receiver, 0);
        let grant = cache.segment.as_ref().unwrap();
        assert_eq!(
            cache.receivers[0].frame.checked_identity(
                &grant.collective,
                &grant.guard,
                grant.nonce,
                original
            )?,
            expected
        );
        assert!(cache.receivers[0].selected.is_none());
        assert!(cache.receivers[0].borrowed.is_none());
        Ok(())
    }

    #[test]
    fn cache_frame_error_clears_dependents_and_releases_destination_permit() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (state, _) = active_with_frame(&fixture.reader, &fixture.runtime, original)?;
        let weak = Arc::downgrade(
            &state
                .direct_mutator_cache()
                .cache
                .segment
                .as_ref()
                .unwrap()
                .guard,
        );
        let (foreign, bad) = actual_frame_cache(&fixture.reader, &fixture.runtime, original, 31)?;
        assert!(state.cache_frame(original.as_raw(), bad).is_err());
        let inner = state.direct_mutator_cache();
        assert!(inner.cache.receivers.is_empty());
        assert!(inner.cache.segment.is_none());
        assert_eq!(inner.cache.next_receiver, 0);
        drop(inner);
        assert!(weak.upgrade().is_none());
        // A different live grant remains valid; error cleanup must drop only
        // the actual destination permit, never swap in the foreign one.
        assert!(fixture.runtime.begin_persistent_gc().is_err());
        drop(foreign);
        let gc = fixture.runtime.begin_persistent_gc()?;
        drop(gc);
        Ok(())
    }

    #[test]
    fn warm_cached_identity_needs_no_payload_permission_or_selected_snapshot() -> Result<()> {
        use crate::runtime::transaction::persist::direct_address::user_read::mechanisms;
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (mut state, identity) = active_with_frame(&fixture.reader, &fixture.runtime, original)?;
        let _tls = RestoreTls(replace_current_thread_transaction(state.active));
        let granule = GranuleId::Object {
            object_id: identity,
        };
        assert!(!state.owns_granule_read(granule));
        #[cfg(feature = "transaction-mvcc")]
        assert!(state.visibility_snapshot.is_none());
        let weak = Arc::downgrade(
            &state
                .mutator
                .get_mut()
                .unwrap()
                .cache
                .segment
                .as_ref()
                .unwrap()
                .guard,
        );
        let references = weak.strong_count();
        let before = fixture.reader.counters();
        let mechanisms_before = mechanisms::snapshot();
        for _ in 0..64 {
            assert_eq!(
                state.cached_direct_identity(original.as_raw())?,
                Some(identity)
            );
        }
        assert_eq!(state.cached_direct_identity(0)?, None);
        assert_eq!(fixture.reader.counters(), before);
        assert_eq!(mechanisms::snapshot(), mechanisms_before);
        assert!(!state.owns_granule_read(granule));
        let inner = state.mutator.get_mut().unwrap();
        assert_eq!(inner.cache.receivers.len(), 1);
        assert!(inner.cache.receivers[0].selected.is_none());
        assert!(inner.cache.receivers[0].borrowed.is_none());
        assert!(inner.cache.receivers[0].read_witness.is_none());
        assert_eq!(weak.strong_count(), references);
        assert!(fixture.runtime.begin_persistent_gc().is_err());
        state.invalidate_direct_mutator();
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        drop(gc);
        Ok(())
    }

    #[test]
    fn cached_identity_missing_or_foreign_runtime_error_clears_actual_owner() -> Result<()> {
        for foreign in [false, true] {
            let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
            let original = fixture.words[0];
            let (mut state, _) = active_with_frame(&fixture.reader, &fixture.runtime, original)?;
            let _tls = RestoreTls(replace_current_thread_transaction(state.active));
            let weak = Arc::downgrade(
                &state
                    .mutator
                    .get_mut()
                    .unwrap()
                    .cache
                    .segment
                    .as_ref()
                    .unwrap()
                    .guard,
            );
            let before = fixture.reader.counters();
            // Inject a failed preflight without the normal runtime setter's
            // invalidation, so the in-place error owner itself is exercised.
            state.shared_region_runtime = if foreign {
                Some(
                    crate::runtime::transaction::region_runtime::TransactionRegionRuntime::default(
                    ),
                )
            } else {
                None
            };
            assert!(state.cached_direct_identity(original.as_raw()).is_err());
            assert_eq!(fixture.reader.counters(), before);
            let inner = state.mutator.get_mut().unwrap();
            assert!(inner.cache.segment.is_none());
            assert!(inner.cache.receivers.is_empty());
            assert_eq!(inner.cache.next_receiver, 0);
            assert!(weak.upgrade().is_none());
            let gc = fixture.runtime.begin_persistent_gc()?;
            drop(gc);
        }
        Ok(())
    }

    #[test]
    fn cached_identity_needs_no_active_payload_context_and_cannot_grant_payload_access()
    -> Result<()> {
        // The managed read caches this exercises are off under in-place homes
        // (`OFFSET_CACHED_READS`).
        if !crate::runtime::transaction::components::derived::OFFSET_CACHED_READS {
            return Ok(());
        }
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (mut state, _) = active_with_frame(&fixture.reader, &fixture.runtime, original)?;
        let _tls = RestoreTls(replace_current_thread_transaction(Some(
            TransactionId::from_raw(999),
        )));
        let weak = Arc::downgrade(
            &state
                .mutator
                .get_mut()
                .unwrap()
                .cache
                .segment
                .as_ref()
                .unwrap()
                .guard,
        );
        let before = fixture.reader.counters();
        state.active = None;
        let identity = state.mutator.get_mut().unwrap().cache.receivers[0]
            .frame
            .identity();
        assert_eq!(
            state.cached_direct_identity(original.as_raw())?,
            Some(identity)
        );
        assert!(weak.upgrade().is_some());
        // Metadata identity supplies no payload permission or active context.
        let error = state
            .read_direct_reference_value(
                &mut ObjectTable::default(),
                original.as_raw(),
                ObjectRead::StructField(0),
            )
            .unwrap_err();
        assert!(error.to_string().contains("requires an active transaction"));
        assert_eq!(fixture.reader.counters(), before);
        let inner = state.mutator.get_mut().unwrap();
        assert!(inner.cache.segment.is_none());
        assert!(inner.cache.receivers.is_empty());
        assert_eq!(inner.cache.next_receiver, 0);
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        drop(gc);
        Ok(())
    }

    #[test]
    fn cached_identity_closed_admission_clears_actual_owner() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let original = fixture.words[0];
        let (mut state, _) = active_with_frame(&fixture.reader, &fixture.runtime, original)?;
        let _tls = RestoreTls(replace_current_thread_transaction(state.active));
        let weak = Arc::downgrade(
            &state
                .mutator
                .get_mut()
                .unwrap()
                .cache
                .segment
                .as_ref()
                .unwrap()
                .guard,
        );
        let before = fixture.reader.counters();
        fixture.runtime.set_durable_gc_pending(true)?;
        // Null and cache misses expose no physical facts and must retain their
        // ordinary fallback without an unnecessary source-admission failure.
        assert_eq!(state.cached_direct_identity(0)?, None);
        let uncached = crate::runtime::transaction::direct_address::PersistentDirectRef::new(
            original.file_offset() + 4,
            original.generation(),
        )?;
        assert_eq!(state.cached_direct_identity(uncached.as_raw())?, None);
        assert!(weak.upgrade().is_some());
        assert_eq!(fixture.reader.counters(), before);
        assert!(state.cached_direct_identity(original.as_raw()).is_err());
        fixture.runtime.set_durable_gc_pending(false)?;
        assert_eq!(fixture.reader.counters(), before);
        let inner = state.mutator.get_mut().unwrap();
        assert!(inner.cache.segment.is_none());
        assert!(inner.cache.receivers.is_empty());
        assert_eq!(inner.cache.next_receiver, 0);
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        drop(gc);
        Ok(())
    }

    #[test]
    fn in_place_mutator_unwind_clears_frames_before_releasing_actual_permit() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let (mut state, _) =
            active_with_frame(&fixture.reader, &fixture.runtime, fixture.words[0])?;
        let weak = Arc::downgrade(
            &state
                .mutator
                .get_mut()
                .unwrap()
                .cache
                .segment
                .as_ref()
                .unwrap()
                .guard,
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut owner = state
                .mutator
                .get_mut()
                .unwrap()
                .borrow_read_cache()
                .unwrap();
            assert_eq!(owner.cache().receivers.len(), 1);
            owner.cache().next_receiver = 7;
            panic!("identity projection unwind");
        }));
        assert!(result.is_err());
        let inner = state.mutator.get_mut().unwrap();
        assert!(inner.enabled);
        assert!(!inner.suppressed);
        assert!(inner.cache.receivers.is_empty());
        assert!(inner.cache.segment.is_none());
        assert_eq!(inner.cache.next_receiver, 0);
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        drop(gc);
        Ok(())
    }

    #[test]
    fn workspace_wrap_discards_actual_frames_and_admission_first() -> Result<()> {
        let fixture = DirectUserAddressSpace::collective_fixture_for_test(1)?;
        let (mut state, _) =
            active_with_frame(&fixture.reader, &fixture.runtime, fixture.words[0])?;
        let weak = Arc::downgrade(
            &state
                .mutator
                .get_mut()
                .unwrap()
                .cache
                .segment
                .as_ref()
                .unwrap()
                .guard,
        );
        state.mutator.get_mut().unwrap().workspace_revision = u64::MAX;
        state.bump_direct_mutator_workspace();
        let inner = state.mutator.get_mut().unwrap();
        assert_eq!(inner.workspace_revision, 0);
        assert!(inner.cache.receivers.is_empty());
        assert!(inner.cache.segment.is_none());
        assert_eq!(inner.cache.next_receiver, 0);
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        drop(gc);
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Receiver {
    pub(super) raw: u64,
    pub(super) frame: DirectFrameFacts,
    pub(super) selected: Option<DirectSelectedFacts>,
    pub(super) borrowed: Option<DirectBorrowedView>,
    pub(super) read_witness: Option<u64>,
}

#[derive(Debug, Default)]
pub(super) struct DirectReceiverCache {
    pub(super) segment: Option<DirectMutatorGrant>,
    pub(super) receivers: Vec<Receiver>,
    pub(super) next_receiver: usize,
}

impl DirectReceiverCache {
    /// Cold-adopt framing into this destination's actual owning segment.
    /// Finish mapped callbacks before any insertion or receiver replacement.
    pub(super) fn insert_frame(&mut self, raw: u64, frame: DirectFrameFacts) -> Result<()> {
        let Some(grant) = &self.segment else {
            return Ok(());
        };
        let super::super::direct_address::DirectRef::Persistent(reference) =
            super::super::direct_address::DirectRef::decode(raw)?
        else {
            bail!("direct frame cache requires a persistent receiver");
        };
        // A caller's matching frame/grant pair is insufficient: authenticate
        // against the destination cache before touching an existing receiver.
        frame.checked_identity(&grant.collective, &grant.guard, grant.nonce, reference)?;
        if let Some(receiver) = self.receivers.iter_mut().find(|r| r.raw == raw) {
            receiver.frame = frame;
            return Ok(());
        }
        let receiver = Receiver {
            raw,
            frame,
            selected: None,
            borrowed: None,
            read_witness: None,
        };
        crate::runtime::transaction::read_cost_event!(ReceiverInsert);
        if self.receivers.len() < RECEIVER_CAPACITY {
            self.receivers.push(receiver);
        } else {
            crate::runtime::transaction::read_cost_event!(ReceiverEviction);
            self.receivers[self.next_receiver] = receiver;
            self.next_receiver = (self.next_receiver + 1) % RECEIVER_CAPACITY;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(super) struct DirectMutatorGrant {
    pub(super) space: DirectUserAddressSpace,
    pub(super) guard: Arc<UserTransactionRegionPermit>,
    pub(super) collective: DirectCollectiveFacts,
    pub(super) nonce: u64,
}

impl DirectMutatorState {
    fn clear(&mut self) {
        crate::runtime::transaction::read_cost_event!(CacheClear);
        crate::runtime::transaction::read_cost_event!(
            CacheClearWithOwner,
            u64::from(self.cache.segment.is_some())
        );
        // Discard every dependent capability before dropping admission.
        self.cache.receivers.clear();
        self.cache.next_receiver = 0;
        self.cache.segment = None;
    }
}

/// A split borrow keeps the owner in place. Error/unwind clears it; successful
/// reads need no detached-cache restoration or revalidation of mutable State.
pub(super) struct DirectReadCacheGuard<'a> {
    state: &'a mut DirectMutatorState,
    complete: bool,
}

impl DirectReadCacheGuard<'_> {
    pub(super) fn workspace(&self) -> u64 {
        self.state.workspace_revision
    }
    pub(super) fn cache(&mut self) -> &mut DirectReceiverCache {
        &mut self.state.cache
    }
    pub(super) fn complete(mut self) {
        self.complete = true;
    }
}

impl Drop for DirectReadCacheGuard<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.state.clear();
        }
    }
}

impl DirectMutatorState {
    pub(super) fn borrow_read_cache(&mut self) -> Option<DirectReadCacheGuard<'_>> {
        if !self.enabled || self.suppressed || self.cache.segment.is_none() {
            return None;
        }
        Some(DirectReadCacheGuard {
            state: self,
            complete: false,
        })
    }
}

impl TransactionState {
    fn direct_mutator_cache(&self) -> std::sync::MutexGuard<'_, DirectMutatorState> {
        self.mutator
            .lock()
            .expect("direct mutator cache poisoned")
    }

    #[cfg(test)]
    pub(crate) fn direct_mutator_handoffs_for_test(&self) -> u64 {
        self.mutator.lock().unwrap().handoffs
    }

    #[cfg(test)]
    pub(crate) fn direct_mutator_retained_polls_for_test(&self) -> u64 {
        self.mutator.lock().unwrap().retained_polls
    }

    #[cfg(test)]
    pub(crate) fn direct_mutator_segment_active_for_test(&self) -> bool {
        self.mutator.lock().unwrap().cache.segment.is_some()
    }

    pub(crate) fn set_direct_mutator_enabled(&self, enabled: bool) -> bool {
        let mut state = self.direct_mutator_cache();
        let had_segment = state.cache.segment.is_some();
        state.clear();
        state.enabled = enabled;
        had_segment
    }

    pub(crate) fn suppress_direct_mutator(&self) {
        let mut state = self.direct_mutator_cache();
        state.clear();
        state.suppressed = true;
    }

    pub(crate) fn suspend_direct_mutator_segment(&self) -> Result<bool> {
        crate::runtime::transaction::read_cost_event!(SegmentSuspend);
        let mut state = self.direct_mutator_cache();
        let had_segment = state.cache.segment.is_some();
        #[cfg(test)]
        if had_segment {
            state.handoffs += 1;
        }
        state.clear();
        Ok(had_segment)
    }

    /// Poll boundary that keeps the admitted segment and its receiver facts.
    ///
    /// Admission is revalidated in place while the actual permit stays held,
    /// so no derived fact ever outlives it. User admission is never waited on
    /// (GC entry fails rather than queues), so this equals an empty handoff
    /// that nothing interleaved. Any closed, poisoned or contended admission,
    /// retirement intent, owner change or context change returns false and the
    /// caller performs the ordinary suspend/resume, including its errors.
    pub(crate) fn retain_direct_mutator_segment_at_poll(&self) -> bool {
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut state = self.direct_mutator_cache();
        if !state.enabled
            || state.suppressed
            || self.active.is_none()
            || self.terminal_commit_active
        {
            return false;
        }
        let Some(grant) = &state.cache.segment else {
            return false;
        };
        let retained = matches!(
            grant
                .space
                .revalidate_collective(&grant.guard, &grant.collective, grant.nonce),
            Ok(true)
        );
        #[cfg(test)]
        if retained {
            state.handoffs += 1;
            state.retained_polls += 1;
        }
        retained
    }

    pub(crate) fn resume_direct_mutator_segment(&self) -> Result<()> {
        crate::runtime::transaction::read_cost_event!(SegmentResume);
        // Called only at the independent no-argument poll, before Wasm resumes.
        let _ = self.direct_mutator_grant()?;
        Ok(())
    }

    pub(crate) fn invalidate_direct_mutator(&self) {
        self.direct_mutator_cache().clear();
    }

    pub(crate) fn reset_direct_mutator_workspace(&self) {
        self.bump_direct_mutator_workspace();
        self.direct_mutator_cache().suppressed = false;
    }

    pub(crate) fn bump_direct_mutator_workspace(&self) {
        crate::runtime::transaction::read_cost_event!(WorkspaceInvalidate);
        let mut state = self.direct_mutator_cache();
        state.clear();
        // No capabilities survive this change, so wrap cannot create reuse.
        state.workspace_revision = state.workspace_revision.wrapping_add(1);
    }

    pub(super) fn direct_mutator_grant(&self) -> Result<Option<DirectMutatorGrant>> {
        let mut state = self.direct_mutator_cache();
        if !state.enabled
            || state.suppressed
            || self.active.is_none()
            || self.terminal_commit_active
        {
            return Ok(None);
        }
        if let Some(segment) = &state.cache.segment {
            crate::runtime::transaction::read_cost_event!(SegmentReuse);
            return Ok(Some(segment.clone()));
        }
        let Some(runtime) = self.shared_region_runtime.as_ref() else {
            return Ok(None);
        };
        let guard = Arc::new(runtime.begin_user_transaction_region()?);
        let space = self
            .durable_log
            .direct_user_address_space(runtime.clone())?;
        state.nonce = state
            .nonce
            .checked_add(1)
            .context("direct mutator segment exhausted")?;
        let Some(collective) = space.begin_collective(&guard, state.nonce)? else {
            return Ok(None);
        };
        let grant = DirectMutatorGrant {
            space,
            guard,
            collective,
            nonce: state.nonce,
        };
        crate::runtime::transaction::read_cost_event!(SegmentCreate);
        state.cache.segment = Some(grant.clone());
        Ok(Some(grant))
    }

    pub(super) fn cached_frame(&self, raw: u64) -> Option<DirectFrameFacts> {
        self.direct_mutator_cache()
            .cache
            .receivers
            .iter()
            .find(|r| r.raw == raw)
            .map(|r| r.frame.clone())
    }

    pub(super) fn cache_frame(&self, raw: u64, frame: DirectFrameFacts) -> Result<()> {
        let mut state = self.direct_mutator_cache();
        let result = state.cache.insert_frame(raw, frame);
        if result.is_err() {
            // Clear dependents before releasing this destination's permit.
            state.clear();
        }
        result
    }

    pub(super) fn cached_selected(
        &self,
        raw: u64,
        key: DirectSelectionKey,
    ) -> Option<DirectSelectedFacts> {
        self.direct_mutator_cache()
            .cache
            .receivers
            .iter()
            .find(|r| r.raw == raw)
            .and_then(|r| r.selected.as_ref())
            .filter(|s| s.key() == key)
            .cloned()
    }

    pub(super) fn cache_selected(
        &self,
        raw: u64,
        key: DirectSelectionKey,
        facts: DirectSelectedFacts,
    ) {
        debug_assert_eq!(facts.key(), key);
        if let Some(receiver) = self
            .direct_mutator_cache()
            .cache
            .receivers
            .iter_mut()
            .find(|r| r.raw == raw)
        {
            receiver.selected = Some(facts);
            receiver.borrowed = None;
            receiver.read_witness = None;
        }
    }

    pub(super) fn direct_selection_key(&self, version: u64) -> Result<DirectSelectionKey> {
        let transaction = self.active_transaction_required()?;
        let snapshot = self.direct_read_snapshot()?;
        Ok(DirectSelectionKey::new(
            transaction.0,
            snapshot,
            self.direct_mutator_cache().workspace_revision,
            version,
        ))
    }

    pub(super) fn direct_read_snapshot(&self) -> Result<u64> {
        self.ensure_active()?;
        #[cfg(feature = "transaction-mvcc")]
        {
            let snapshot = self
                .visibility_snapshot
                .as_ref()
                .context("active transaction is missing a visibility snapshot")?;
            Ok(SelectedVisibility::snapshot_timestamp(snapshot))
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        {
            Ok(u64::MAX)
        }
    }

    pub(super) fn cache_borrowed(
        &mut self,
        raw: u64,
        view: DirectBorrowedView,
        witness: Option<u64>,
    ) -> Result<()> {
        crate::runtime::transaction::read_cost_event!(BorrowedAdoption);
        let super::super::direct_address::DirectRef::Persistent(original) =
            super::super::direct_address::DirectRef::decode(raw)?
        else {
            bail!("borrowed cache requires a persistent receiver");
        };
        let key = self.direct_selection_key(view.read_version())?;
        let cache = &mut self
            .mutator
            .get_mut()
            .expect("direct mutator cache poisoned")
            .cache;
        let Some(grant) = &cache.segment else {
            return Ok(());
        };
        view.validate_adoption(&grant.collective, &grant.guard, grant.nonce, original, key)?;
        if let Some(receiver) = cache.receivers.iter_mut().find(|r| r.raw == raw) {
            receiver.borrowed = Some(view);
            receiver.read_witness = witness;
        }
        Ok(())
    }

    /// Lookup shared by the two root/reference conversions below. A receiver
    /// is used only while the segment that authenticated it is live and its
    /// admission still validates; any other state returns `None` (after
    /// dropping a segment whose admission no longer holds) so the caller takes
    /// its ordinary resolving path, including that path's errors.
    fn with_live_receiver<T>(
        &self,
        find: impl Fn(&Receiver) -> bool,
        project: impl FnOnce(&Receiver, &DirectMutatorGrant) -> Option<T>,
    ) -> Option<T> {
        let mut state = self.direct_mutator_cache();
        if !state.enabled
            || state.suppressed
            || self.active.is_none()
            || self.terminal_commit_active
        {
            return None;
        }
        let grant = state.cache.segment.as_ref()?;
        let receiver = state.cache.receivers.iter().find(|r| find(r))?;
        let admitted = match self.shared_region_runtime.as_ref() {
            Some(runtime) => runtime.validate_user_admission_fast(&grant.guard).is_ok(),
            None => false,
        };
        if !admitted {
            state.clear();
            return None;
        }
        project(receiver, grant)
    }

    /// Physical word for the current record at `record_offset`, if this live
    /// segment already authenticated a frame there. This is the word the
    /// leased path would rebuild: the frame was resolved at exactly this
    /// offset and block generation under this segment's permit, and that
    /// permit excludes the retirement or reuse that could change either.
    /// A frame naming another object is ignored, never returned.
    pub(crate) fn cached_direct_reference_for_record(
        &self,
        object: ObjectId,
        record_offset: u64,
    ) -> Option<u64> {
        self.with_live_receiver(
            |receiver| receiver.frame.reference().file_offset() == record_offset,
            |receiver, grant| {
                let reference = receiver.frame.reference();
                let identity = receiver
                    .frame
                    .checked_identity(&grant.collective, &grant.guard, grant.nonce, reference)
                    .ok()?;
                (identity == object).then(|| {
                    crate::runtime::transaction::read_cost_event!(RootReferenceCacheHit);
                    reference.as_raw()
                })
            },
        )
    }

    /// Shared-borrow identity for a raw persistent word whose frame this live
    /// segment already authenticated; the same facts a cast already trusts.
    pub(crate) fn cached_direct_identity_shared(&self, raw: u64) -> Option<ObjectId> {
        self.with_live_receiver(
            |receiver| receiver.raw == raw,
            |receiver, _| Some(receiver.frame.identity()),
        )
    }

    /// Identity alone needs neither a selected snapshot nor payload permission.
    /// Cold insertion already authenticated the immutable frame to this owner.
    pub(crate) fn cached_direct_identity(&mut self, raw: u64) -> Result<Option<ObjectId>> {
        let Ok(super::super::direct_address::DirectRef::Persistent(_)) =
            super::super::direct_address::DirectRef::decode(raw)
        else {
            return Ok(None);
        };
        // Consume fallible preflight only once the in-place cleanup owner holds
        // the actual cache; errors must not leave its permit/capabilities live.
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct identity requires shared runtime");
        let Some(mut owner) = self
            .mutator
            .get_mut()
            .expect("direct mutator cache poisoned")
            .borrow_read_cache()
        else {
            return Ok(None);
        };
        let result = (|| {
            let cache = owner.cache();
            let Some(receiver) = cache.receivers.iter().find(|receiver| receiver.raw == raw) else {
                crate::runtime::transaction::read_cost_event!(IdentityCacheMiss);
                return Ok(None);
            };
            let runtime = runtime?;
            let grant = cache
                .segment
                .as_ref()
                .expect("borrowed cache retains its guard");
            runtime.validate_user_admission_fast(&grant.guard)?;
            crate::runtime::transaction::read_cost_event!(IdentityCacheHit);
            Ok(Some(receiver.frame.identity()))
        })();
        if result.is_ok() {
            owner.complete();
        }
        result
    }
}
