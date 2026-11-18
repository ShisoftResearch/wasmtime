//! Cold-certified immutable payloads for an admitted mutator segment.
//! Binding, allocation geometry, shape and all block proofs are checked before
//! adoption; warm projections retain request bounds and value decoding only.
use super::*;
use crate::runtime::vm::block_region::ImmutableMappedRange;

#[derive(Debug)]
pub(crate) enum DirectBorrowedRead {
    /// A validated numeric slot in the ABI the builtin returns unchanged.
    ScalarAbi(crate::runtime::transaction::object_value::ObjectValueAbi),
    Value(DirectObjectReadResult),
    ColdRequired,
}

#[derive(Debug)]
pub(crate) struct DirectBorrowedView {
    selected: DirectSelectedFacts,
    range: ImmutableMappedRange,
    array: bool,
    elements: usize,
    values_start: usize,
}

impl DirectUserRecord<'_> {
    pub(crate) fn into_borrowed_view(self) -> Result<Option<DirectBorrowedView>> {
        if self.selection.is_none()
            || self.session.collective.is_none()
            || !matches!(self.protection, RecordSourceProtection::Collective(_))
        {
            return Ok(None);
        }
        let metadata = self.version_metadata()?;
        let certificate = self.read_certificate()?;
        let CommitState::Committed(timestamp) = certificate.outcome.state() else {
            return Ok(None);
        };
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                certificate.position.ordinal().is_some() && timestamp == metadata.timestamp,
                "borrowed payload lacks committed current membership"
            );
        }
        let selection = self
            .selection
            .as_ref()
            .context("borrowed selection missing")?;
        ensure!(
            timestamp <= selection.key.snapshot,
            "borrowed payload is invisible at selected snapshot"
        );
        let ObjectRecordProjection::Payload { offset, elements } =
            project_object_record(self.header, self.array_length, ObjectRead::Payload)?
        else {
            unreachable!()
        };
        // Include immutable array length, but exclude control headers and the
        // mutable forwarding cell. The exact pin owns this native mapping even
        // when a writer grows or remaps its independent view.
        let payload_start = self
            .start
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(size_of::<TxObjectHeader>()))
            .context("borrowed payload offset overflow")?;
        let payload_end = self
            .start
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(self.header.record_len as usize))
            .context("borrowed payload end overflow")?;
        let len = payload_end
            .checked_sub(payload_start)
            .context("borrowed payload extent underflow")?;
        let values_start = offset
            .checked_sub(size_of::<TxObjectHeader>())
            .context("borrowed value prefix underflow")?;
        ensure!(
            elements
                .checked_mul(VALUE_BYTES)
                .and_then(|n| n.checked_add(values_start))
                == Some(len),
            "borrowed payload shape changes pinned extent"
        );
        let descriptor = &self.session.descriptor.0;
        if !crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            descriptor
                .runtime
                .storage_execution_owner()?
                .validate(&descriptor.key)?;
        }
        let Some(range) = descriptor.source.pin_immutable_range(payload_start, len)? else {
            return Ok(None);
        };
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            let (backing, local) = descriptor
                .source
                .storage_coordination_key_for_range(payload_start, len)?
                .context("borrowed payload source lacks authenticated range identity")?;
            ensure!(
                backing == descriptor.key
                    && local == payload_start
                    && range.backing_key() == &backing
                    && range.source_offset() == local
                    && range.len() == len,
                "borrowed payload pin changed backing or range"
            );
        }
        // A live collective User permit prevents retirement/reuse. Certify the
        // WHOLE range after pinning: the small record proof cache may evict a
        // block later without invalidating this immutable whole-range proof.
        self.validate_range(payload_start, len)?;
        let selected = self.selected_facts()?;
        Ok(Some(DirectBorrowedView {
            selected,
            range,
            array: self.array_length.is_some(),
            elements,
            values_start,
        }))
    }
}

impl DirectBorrowedView {
    pub(crate) fn key(&self) -> DirectSelectionKey {
        self.selected.key()
    }
    pub(crate) fn read_version(&self) -> u64 {
        self.key().read_version()
    }
    pub(crate) fn identity(&self) -> ObjectId {
        self.selected.identity()
    }

    /// Cold insertion authenticates this capability against its actual owning
    /// cache segment and complete transaction/snapshot/workspace selection.
    pub(crate) fn validate_adoption(
        &self,
        collective: &DirectCollectiveFacts,
        permit: &Arc<UserTransactionRegionPermit>,
        nonce: u64,
        original: PersistentDirectRef,
        key: DirectSelectionKey,
    ) -> Result<()> {
        check_borrowed_binding(&self.selected.frame.binding, collective, permit, nonce)?;
        ensure!(
            self.selected.proof.anchor == original && self.key() == key,
            "borrowed direct selection changes original reference or read context"
        );
        Ok(())
    }

    /// Project through a capability already adopted into a private receiver.
    ///
    /// # Safety
    /// The caller must retain the exact owning segment's actual User permit,
    /// validate live admission and the unchanged selection context, and enforce
    /// staged-value priority and read permission. Hold the decoded Result until
    /// single-version post-witness validation or canonical recertification of
    /// this exact selected version accepts it; reject/discard failed results.
    /// MVCC callers retain the fixed-snapshot and active-context requirements.
    /// Every boundary invalidates the owner before releasing its permit. No
    /// State reentry, mutation or cache insertion may span this byte callback.
    /// Cold construction certified shape and every block of this exact immutable
    /// mapping; callers cannot replace those facts or its backing allocation.
    pub(crate) unsafe fn read_admitted(&self, request: ObjectRead) -> Result<DirectBorrowedRead> {
        crate::runtime::transaction::read_cost_event!(BorrowedProjection);
        let index = match request {
            ObjectRead::Payload => return Ok(DirectBorrowedRead::ColdRequired),
            ObjectRead::ArrayLen => {
                ensure!(self.array, "object is not an array");
                return Ok(DirectBorrowedRead::Value(DirectObjectReadResult::Len(
                    self.elements,
                )));
            }
            ObjectRead::StructField(index) => {
                ensure!(!self.array, "object is not a struct");
                ensure!(index < self.elements, "out of bounds struct access");
                index
            }
            ObjectRead::ArrayElement(index) => {
                ensure!(self.array, "object is not an array");
                ensure!(index < self.elements, "out of bounds array access");
                index
            }
        };
        // Cold shape certification proves this arithmetic cannot overflow and
        // the requested slot fits. The native range also checks its bounds.
        let relative = self.values_start + index * VALUE_BYTES;
        // SAFETY: the caller supplies the documented live owning segment and
        // context. This concrete callback decodes owned values and cannot
        // reenter State, replace a receiver or leak the mapped bytes.
        let result = unsafe {
            self.range.with_range(relative, VALUE_BYTES, |bytes| {
                Ok(match decode_direct_numeric_abi(bytes)? {
                    Some(abi) => DirectBorrowedRead::ScalarAbi(abi),
                    None => DirectBorrowedRead::Value(DirectObjectReadResult::Value(
                        decode_direct_value(bytes)?,
                    )),
                })
            })
        };
        #[cfg(test)]
        {
            let counters = &self.selected.frame.binding.descriptor.0.counters;
            counters.record_ranges.fetch_add(1, Ordering::Relaxed);
            counters
                .record_bytes
                .fetch_add(VALUE_BYTES as u64, Ordering::Relaxed);
        }
        let result = result?;
        crate::runtime::transaction::read_cost_event!(EncodedBytes, VALUE_BYTES);
        #[cfg(test)]
        self.selected
            .frame
            .binding
            .descriptor
            .0
            .counters
            .projected_slots
            .fetch_add(1, Ordering::Relaxed);
        Ok(result)
    }
}

const _: fn() = || {
    fn send_sync_debug<T: Send + Sync + core::fmt::Debug>() {}
    send_sync_debug::<DirectBorrowedView>();
};

#[cfg(all(test, unix, feature = "transaction-address-offset"))]
mod tests {
    use super::super::tests::Fixture;
    use super::*;

    #[derive(Debug)]
    struct DelegatingPin {
        source: Arc<dyn MappedRegionSource>,
        foreign: Arc<dyn MappedRegionSource>,
        fault: u8,
    }

    impl MappedRegionSource for DelegatingPin {
        fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
            self.source.storage_coordination_key()
        }
        fn storage_coordination_key_for_range(
            &self,
            offset: usize,
            len: usize,
        ) -> Result<Option<(StorageCoordinationKey, usize)>> {
            self.source.storage_coordination_key_for_range(offset, len)
        }
        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            callback: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.source.with_mapped_slice(offset, len, callback)
        }
        fn load_rebuildable_forward_cell(&self, offset: usize) -> Result<u64> {
            self.source.load_rebuildable_forward_cell(offset)
        }
        fn pin_immutable_range(
            &self,
            offset: usize,
            len: usize,
        ) -> Result<Option<ImmutableMappedRange>> {
            match self.fault {
                0 => Ok(None),
                1 => self.foreign.pin_immutable_range(offset, len),
                2 => self
                    .source
                    .pin_immutable_range(offset.checked_add(4).unwrap(), len),
                _ => self
                    .source
                    .pin_immutable_range(offset, len.saturating_sub(4)),
            }
        }
    }

    fn cold_view(
        fixture: &Fixture,
        snapshot: u64,
    ) -> Result<(
        Arc<UserTransactionRegionPermit>,
        DirectCollectiveFacts,
        DirectBorrowedView,
        DirectSelectionKey,
    )> {
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let collective = fixture.reader.begin_collective(&guard, 31)?.unwrap();
        let scope = fixture.reader.collective_scope(&guard, &collective, 31)?;
        let key = DirectSelectionKey::new(1, snapshot, 2, 3);
        let selected = scope
            .select_version_from_keyed(scope.resolve(fixture.words[0])?, &key)?
            .unwrap();
        let view = selected
            .into_borrowed_view()?
            .context("native immutable range unsupported")?;
        drop(scope);
        Ok((guard, collective, view, key))
    }

    /// Existing value assertions stay representation-neutral: a warm numeric
    /// slot arrives as its validated ABI and must decode to the same value.
    fn as_value(read: DirectBorrowedRead) -> Result<DirectBorrowedRead> {
        Ok(match read {
            DirectBorrowedRead::ScalarAbi(abi) => DirectBorrowedRead::Value(
                DirectObjectReadResult::Value(DirectObjectValue::Value(abi.to_object_value()?)),
            ),
            other => other,
        })
    }

    fn scalar(value: i32) -> DirectObjectReadResult {
        DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(value)))
    }

    // This direct-reader fixture has no staged writes, competing transaction,
    // mutation or State reentry. Authenticate the actual live segment before
    // entering the unsafe projection; failed adoption must never read bytes.
    fn read(
        view: &DirectBorrowedView,
        collective: &DirectCollectiveFacts,
        guard: &Arc<UserTransactionRegionPermit>,
        nonce: u64,
        original: PersistentDirectRef,
        key: DirectSelectionKey,
        request: ObjectRead,
    ) -> Result<DirectBorrowedRead> {
        view.validate_adoption(collective, guard, nonce, original, key)?;
        // SAFETY: adoption authenticated this fixture's owning segment, live
        // permit and unchanged context. The guard and collective remain live
        // for this non-reentrant read; the fixture has no staged/CC conflicts.
        as_value(unsafe { view.read_admitted(request) }?)
    }

    #[test]
    fn repeated_warm_scalar_reads_retain_no_extra_references_or_record_scopes() -> Result<()> {
        let fixture = Fixture::new(2)?;
        let (guard, collective, view, key) = cold_view(&fixture, 2)?;
        view.validate_adoption(&collective, &guard, 31, fixture.words[0], key)?;
        let references = (
            Arc::strong_count(&guard),
            Arc::strong_count(&view.selected.frame.binding),
            Arc::strong_count(&view.selected.frame.binding.descriptor.0),
            Arc::strong_count(&view.selected.frame.certificate.as_ref().unwrap().outcome),
        );
        // SAFETY: adopted above under this live guard; no mutation or reentry.
        // The numeric slot is returned in exactly the ABI a value round trip
        // would rebuild, never as a reference or i31 shortcut.
        match unsafe { view.read_admitted(ObjectRead::StructField(0)) }? {
            DirectBorrowedRead::ScalarAbi(abi) => assert_eq!(
                abi,
                crate::runtime::transaction::object_value::ObjectValueAbi::from_object_value(
                    &ObjectValue::I32(2)
                )?
            ),
            other => panic!("warm numeric slot left its ABI path: {other:?}"),
        }
        let before = fixture.reader.counters();
        let mechanisms_before = mechanisms::snapshot();
        for _ in 0..64 {
            // SAFETY: adopted once above. Hold the actual guard and owning
            // segment throughout all reads, with no mutation, context change,
            // staged writes, CC conflicts or reentry between projections.
            match as_value(unsafe { view.read_admitted(ObjectRead::StructField(0)) }?)? {
                DirectBorrowedRead::Value(value) => assert_eq!(value, scalar(2)),
                other => panic!("proved scalar left the warm value path: {other:?}"),
            }
        }
        let after = fixture.reader.counters();
        assert_eq!(
            mechanisms::snapshot(),
            mechanisms_before,
            "warm reads must not construct sessions/records, authenticate headers, export facts or call mapped-copy backends"
        );
        assert_eq!(after.resolved, before.resolved);
        assert_eq!(after.record_ranges - before.record_ranges, 64);
        assert_eq!(
            after.record_bytes - before.record_bytes,
            64 * VALUE_BYTES as u64
        );
        assert_eq!(after.projected_slots - before.projected_slots, 64);
        assert_eq!(fixture.live_leases()?, 0);
        assert_eq!(
            references,
            (
                Arc::strong_count(&guard),
                Arc::strong_count(&view.selected.frame.binding),
                Arc::strong_count(&view.selected.frame.binding.descriptor.0),
                Arc::strong_count(&view.selected.frame.certificate.as_ref().unwrap().outcome),
            )
        );
        Ok(())
    }

    #[test]
    fn cold_adoption_checks_refuse_foreign_guard_nonce_source_and_context_before_reading()
    -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, view, key) = cold_view(&fixture, 1)?;
        let other_guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let next = fixture.reader.begin_collective(&guard, 32)?.unwrap();
        let before = fixture.reader.counters();
        assert!(
            view.validate_adoption(&collective, &other_guard, 31, fixture.words[0], key)
                .is_err()
        );
        assert!(
            view.validate_adoption(&collective, &guard, 32, fixture.words[0], key)
                .is_err()
        );
        assert!(
            view.validate_adoption(&next, &guard, 32, fixture.words[0], key)
                .is_err()
        );
        let wrong = PersistentDirectRef::new(
            fixture.words[0].file_offset() + 4,
            fixture.words[0].generation(),
        )?;
        assert!(
            view.validate_adoption(&collective, &guard, 31, wrong, key)
                .is_err()
        );
        for changed in [
            DirectSelectionKey::new(2, 1, 2, 3),
            DirectSelectionKey::new(1, 2, 2, 3),
            DirectSelectionKey::new(1, 1, 3, 3),
            DirectSelectionKey::new(1, 1, 2, 4),
        ] {
            assert!(
                view.validate_adoption(&collective, &guard, 31, fixture.words[0], changed)
                    .is_err()
            );
        }
        let other = Fixture::new(1)?;
        assert!(
            other.reader.begin_collective(&other_guard, 31).is_err(),
            "same-source runtime admission must not transfer to another source"
        );
        let foreign_guard = Arc::new(other.runtime.begin_user_transaction_region()?);
        let foreign_segment = other.reader.begin_collective(&foreign_guard, 31)?.unwrap();
        assert!(
            view.validate_adoption(&foreign_segment, &foreign_guard, 31, fixture.words[0], key)
                .is_err()
        );
        assert_eq!(fixture.reader.counters(), before);
        let frame = &view.selected.frame;
        assert_eq!(
            frame.checked_identity(&collective, &guard, 31, frame.reference())?,
            view.identity()
        );
        assert!(
            frame
                .checked_identity(&collective, &guard, 31, wrong)
                .is_err()
        );
        assert!(
            frame
                .checked_identity(&collective, &other_guard, 31, frame.reference())
                .is_err()
        );
        assert!(
            matches!(read(&view, &collective, &guard, 31, fixture.words[0], key,
            ObjectRead::StructField(0))?, DirectBorrowedRead::Value(value) if value == scalar(1))
        );
        Ok(())
    }

    #[test]
    fn whole_extent_certification_survives_record_block_proof_cache_eviction() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
        // Evict record-local proofs without changing certified bytes or the
        // live segment. The cold factory already proved the entire payload.
        view.selected.frame.blocks = [None; 4];
        let before = fixture.reader.counters();
        let mechanisms_before = mechanisms::snapshot();
        assert!(
            matches!(read(&view, &collective, &guard, 31, fixture.words[0], key,
            ObjectRead::StructField(0))?, DirectBorrowedRead::Value(value) if value == scalar(1))
        );
        let after = fixture.reader.counters();
        assert_eq!(after.resolved, before.resolved);
        assert_eq!(after.record_ranges - before.record_ranges, 1);
        assert_eq!(after.record_bytes - before.record_bytes, VALUE_BYTES as u64);
        assert_eq!(after.projected_slots - before.projected_slots, 1);
        assert_eq!(view.selected.frame.blocks, [None; 4]);
        assert_eq!(mechanisms::snapshot(), mechanisms_before);
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn large_array_whole_extent_certification_keeps_every_block_warm_after_proof_eviction()
    -> Result<()> {
        let elements = 7 * BLOCK_SIZE / VALUE_BYTES + 1;
        let fixture = Fixture::array(elements)?;
        let (guard, collective, view, key) = cold_view(&fixture, 1)?;
        let values_at =
            fixture.words[0].file_offset() as usize + OUTER_BYTES + size_of::<TxArrayHeader>();
        let first_block = u32::try_from(values_at / BLOCK_SIZE)?;
        let last_block = u32::try_from((values_at + elements * VALUE_BYTES - 1) / BLOCK_SIZE)?;
        assert!(
            last_block - first_block > 4,
            "fixture must exceed the four-block proof cache"
        );
        assert!(
            !view.selected.frame.blocks.contains(&Some(first_block)),
            "whole-extent certification must have evicted the first payload block"
        );
        view.validate_adoption(&collective, &guard, 31, fixture.words[0], key)?;
        let proofs = view.selected.frame.blocks;
        let before = fixture.reader.counters();
        let mechanisms_before = mechanisms::snapshot();
        // Read every value (including values straddling blocks), then revisit
        // the evicted beginning and distant blocks without any cold repair.
        for index in (0..elements).chain([0, elements / 2, elements - 1]) {
            // SAFETY: the actual adopted guard and segment remain live for
            // this immutable fixture; no context, staged/CC state or admission
            // changes and no State reentry occurs during the loop.
            match as_value(unsafe { view.read_admitted(ObjectRead::ArrayElement(index)) }?)? {
                DirectBorrowedRead::Value(value) => assert_eq!(value, scalar(1)),
                _ => panic!("certified array element {index} unexpectedly went cold"),
            }
        }
        let reads = u64::try_from(elements)? + 3;
        let after = fixture.reader.counters();
        assert_eq!(after.resolved, before.resolved);
        assert_eq!(after.record_ranges - before.record_ranges, reads);
        assert_eq!(
            after.record_bytes - before.record_bytes,
            reads * VALUE_BYTES as u64
        );
        assert_eq!(after.projected_slots - before.projected_slots, reads);
        assert_eq!(view.selected.frame.blocks, proofs);
        assert_eq!(mechanisms::snapshot(), mechanisms_before);
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn factory_rejects_bad_distant_array_block_generation_before_payload_exposure() -> Result<()> {
        let elements = 7 * BLOCK_SIZE / VALUE_BYTES + 1;
        let fixture = Fixture::array(elements)?;
        let values_at =
            fixture.words[0].file_offset() as usize + OUTER_BYTES + size_of::<TxArrayHeader>();
        let first_block = u32::try_from(values_at / BLOCK_SIZE)?;
        let last_block = u32::try_from((values_at + elements * VALUE_BYTES - 1) / BLOCK_SIZE)?;
        let distant = first_block + 3;
        assert!(
            first_block < distant && distant < last_block,
            "bad block must be beyond framing and before the final auxiliary metadata"
        );
        // Corrupt only an interior block's generation before admission, using
        // the native metadata table as in direct_address/tests/scoped.rs.
        let mut native = fixture.native()?;
        let prefix = native.view().read(0, 48)?;
        let table = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
        let mut meta = native.view().block_meta(distant)?;
        assert_eq!(
            meta.chunk_start,
            native.view().block_meta(first_block)?.chunk_start
        );
        assert_eq!(meta.generation, fixture.words[0].generation());
        meta.generation = meta.generation.checked_add(1).unwrap();
        native.write(
            table + distant as usize * meta.as_bytes().len(),
            &meta.as_bytes(),
        )?;
        drop(native);
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let collective = fixture.reader.begin_collective(&guard, 31)?.unwrap();
        let scope = fixture.reader.collective_scope(&guard, &collective, 31)?;
        let key = DirectSelectionKey::new(1, 1, 2, 3);
        let selected = scope
            .select_version_from_keyed(scope.resolve(fixture.words[0])?, &key)?
            .unwrap();
        assert!(
            !selected.blocks.borrow().contains(&Some(distant)),
            "framing must not have checked the deliberately distant block"
        );
        let before = fixture.reader.counters();
        assert_eq!(before.projected_slots, 0);
        let error = selected.into_borrowed_view().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("direct record span generation changed"),
            "{error:#}"
        );
        assert_eq!(
            fixture.reader.counters(),
            before,
            "factory rejection must not expose payload bytes or slots"
        );
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn expired_guard_cannot_be_revived_by_a_pinned_mapping_or_facts() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, view, key) = cold_view(&fixture, 1)?;
        let weak = Arc::downgrade(&guard);
        drop(guard);
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        assert_eq!(fixture.live_leases()?, 0);
        drop(gc);
        let replacement = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let before = fixture.reader.counters();
        assert!(
            read(
                &view,
                &collective,
                &replacement,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
        assert_eq!(fixture.reader.counters(), before);
        Ok(())
    }

    #[test]
    fn warm_range_checks_and_abi_failures_preserve_exposure_counters() -> Result<()> {
        let fixture = Fixture::new(1)?;
        // Corrupt a value before any borrowing scope/pin exists. No illegal
        // concurrent rewrite of a certified immutable payload is required.
        fixture.native()?.write(
            fixture.words[0].file_offset() as usize + OUTER_BYTES + size_of::<TxObjectHeader>(),
            &u32::MAX.to_le_bytes(),
        )?;
        let (guard, collective, view, key) = cold_view(&fixture, 1)?;
        let before = fixture.reader.counters();
        for index in [1, usize::MAX] {
            assert!(
                read(
                    &view,
                    &collective,
                    &guard,
                    31,
                    fixture.words[0],
                    key,
                    ObjectRead::StructField(index)
                )
                .is_err()
            );
        }
        assert!(matches!(
            read(
                &view,
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::Payload
            )?,
            DirectBorrowedRead::ColdRequired
        ));
        assert_eq!(fixture.reader.counters(), before);
        assert!(
            read(
                &view,
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
        let after = fixture.reader.counters();
        assert_eq!(after.record_ranges - before.record_ranges, 1);
        assert_eq!(after.record_bytes - before.record_bytes, VALUE_BYTES as u64);
        assert_eq!(after.projected_slots, before.projected_slots);
        Ok(())
    }

    #[test]
    fn warm_wrong_kind_and_exhausted_indices_never_expose_payload() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, view, key) = cold_view(&fixture, 1)?;
        let before = fixture.reader.counters();
        for request in [
            ObjectRead::ArrayLen,
            ObjectRead::ArrayElement(0),
            ObjectRead::ArrayElement(usize::MAX),
            ObjectRead::StructField(1),
            ObjectRead::StructField(usize::MAX),
        ] {
            assert!(
                read(
                    &view,
                    &collective,
                    &guard,
                    31,
                    fixture.words[0],
                    key,
                    request
                )
                .is_err()
            );
        }
        assert_eq!(fixture.reader.counters(), before);
        for elements in [0, 3] {
            let fixture = Fixture::array(elements)?;
            let (guard, collective, view, key) = cold_view(&fixture, 1)?;
            let before = fixture.reader.counters();
            for request in [
                ObjectRead::StructField(0),
                ObjectRead::StructField(usize::MAX),
                ObjectRead::ArrayElement(elements),
                ObjectRead::ArrayElement(usize::MAX),
            ] {
                assert!(
                    read(
                        &view,
                        &collective,
                        &guard,
                        31,
                        fixture.words[0],
                        key,
                        request
                    )
                    .is_err()
                );
            }
            assert_eq!(fixture.reader.counters(), before);
        }
        Ok(())
    }

    #[test]
    fn warm_pin_survives_independent_writer_mapping_growth() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, view, key) = cold_view(&fixture, 1)?;
        view.validate_adoption(&collective, &guard, 31, fixture.words[0], key)?;
        fixture.native()?.grow_to_blocks(96)?;
        let before = fixture.reader.counters();
        let mechanisms_before = mechanisms::snapshot();
        // SAFETY: adoption preceded independent mapping growth. The actual
        // guard, segment and selection context are retained, with no payload
        // mutation, staged/CC conflict or State reentry; the pin owns its map.
        match as_value(unsafe { view.read_admitted(ObjectRead::StructField(0)) }?)? {
            DirectBorrowedRead::Value(value) => assert_eq!(value, scalar(1)),
            _ => panic!("adopted scalar went cold after independent mapping growth"),
        }
        let after = fixture.reader.counters();
        assert_eq!(after.resolved, before.resolved);
        assert_eq!(after.record_ranges - before.record_ranges, 1);
        assert_eq!(after.record_bytes - before.record_bytes, VALUE_BYTES as u64);
        assert_eq!(after.projected_slots - before.projected_slots, 1);
        assert_eq!(mechanisms::snapshot(), mechanisms_before);
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn factory_falls_back_for_unsupported_pins_and_rejects_delegated_foreign_ranges() -> Result<()>
    {
        let fixture = Fixture::new(1)?;
        let foreign = Fixture::new(1)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        for fault in 0..4 {
            let descriptor = &fixture.reader.0;
            let reader = DirectUserAddressSpace(Arc::new(UserDescriptor {
                source: Arc::new(DelegatingPin {
                    source: descriptor.source.clone(),
                    foreign: foreign.reader.0.source.clone(),
                    fault,
                }),
                key: descriptor.key.clone(),
                incarnation: descriptor.incarnation,
                runtime: descriptor.runtime.clone(),
                frame_memo: Default::default(),
                counters: ReadCounters::default(),
            }));
            let collective = reader
                .begin_collective(&guard, 40 + u64::from(fault))?
                .unwrap();
            let scope = reader.collective_scope(&guard, &collective, 40 + u64::from(fault))?;
            let key = DirectSelectionKey::new(1, 1, 0, 0);
            let selected = scope
                .select_version_from_keyed(scope.resolve(fixture.words[0])?, &key)?
                .unwrap();
            let result = selected.into_borrowed_view();
            if fault == 0 {
                assert!(result?.is_none());
            } else {
                assert!(result.is_err(), "delegated pin fault {fault}");
            }
            assert_eq!(
                reader.counters().projected_slots,
                0,
                "a bad pin must never expose a payload"
            );
        }
        Ok(())
    }

    #[test]
    fn unselected_frame_cannot_mint_a_borrowed_view() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let collective = fixture.reader.begin_collective(&guard, 44)?.unwrap();
        let scope = fixture.reader.collective_scope(&guard, &collective, 44)?;
        assert!(
            scope
                .resolve(fixture.words[0])?
                .into_borrowed_view()?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn warm_array_length_and_element_projection_are_scope_free_and_bounded() -> Result<()> {
        for elements in [0, 3] {
            let fixture = Fixture::array(elements)?;
            let (guard, collective, view, key) = cold_view(&fixture, 1)?;
            let before = fixture.reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            match read(
                &view,
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::ArrayLen,
            )? {
                DirectBorrowedRead::Value(DirectObjectReadResult::Len(length)) => {
                    assert_eq!(length, elements)
                }
                _ => panic!("array length unexpectedly went cold"),
            }
            // Length was certified cold; no bytes or slots are exposed warm.
            assert_eq!(fixture.reader.counters(), before);
            if elements > 0 {
                match read(
                    &view,
                    &collective,
                    &guard,
                    31,
                    fixture.words[0],
                    key,
                    ObjectRead::ArrayElement(elements - 1),
                )? {
                    DirectBorrowedRead::Value(value) => assert_eq!(value, scalar(1)),
                    _ => panic!("proved array element unexpectedly went cold"),
                }
            }
            let after_value = fixture.reader.counters();
            let values = u64::from(elements > 0);
            assert_eq!(after_value.resolved, before.resolved);
            assert_eq!(after_value.record_ranges - before.record_ranges, values);
            assert_eq!(
                after_value.record_bytes - before.record_bytes,
                values * VALUE_BYTES as u64
            );
            assert_eq!(after_value.projected_slots - before.projected_slots, values);
            for index in [elements, usize::MAX] {
                assert!(
                    read(
                        &view,
                        &collective,
                        &guard,
                        31,
                        fixture.words[0],
                        key,
                        ObjectRead::ArrayElement(index)
                    )
                    .is_err()
                );
            }
            assert_eq!(fixture.reader.counters(), after_value);
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert_eq!(fixture.live_leases()?, 0);
        }
        Ok(())
    }
}
