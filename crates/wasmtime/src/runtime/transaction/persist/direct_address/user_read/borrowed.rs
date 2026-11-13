//! Warm projections borrow selected facts and a cold-acquired native range.
//! No session/record construction or reference-count changes occur on a hit.
use super::*;
use crate::runtime::vm::block_region::ImmutableMappedRange;

#[derive(Debug)]
pub(crate) enum DirectBorrowedRead {
    Value(DirectObjectReadResult),
    ColdRequired,
}

#[derive(Debug)]
pub(crate) struct DirectBorrowedView {
    selected: DirectSelectedFacts,
    payload_start: usize,
    range: ImmutableMappedRange,
}

impl DirectUserRecord<'_> {
    /// Cold only. Successful keyed selection is necessary, and a terminal
    /// committed decision is rechecked before issuing the payload capability.
    /// Unsupported native sources and unselected/leased records stay cold.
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
        ensure!(
            certificate.position.ordinal().is_some() && timestamp == metadata.timestamp,
            "borrowed payload lacks committed current membership"
        );
        let selected = self.selected_facts()?;
        ensure!(
            timestamp <= selected.proof.key.snapshot,
            "borrowed payload is invisible at selected snapshot"
        );
        // Application data only: exclude the native outer/object headers, all
        // auxiliary metadata and the mutable forward cell. Arrays include their
        // immutable length word following the common object header.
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
        let descriptor = &self.session.descriptor.0;
        let owner = descriptor.runtime.storage_execution_owner()?;
        owner.validate(&descriptor.key)?;
        let Some(range) = descriptor.source.pin_immutable_range(payload_start, len)? else {
            return Ok(None);
        };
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
        Ok(Some(DirectBorrowedView {
            selected,
            payload_start,
            range,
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

    pub(crate) fn read(
        &mut self,
        collective: &DirectCollectiveFacts,
        permit: &Arc<UserTransactionRegionPermit>,
        nonce: u64,
        original: PersistentDirectRef,
        key: DirectSelectionKey,
        request: ObjectRead,
    ) -> Result<DirectBorrowedRead> {
        check_borrowed_binding(&self.selected.frame.binding, collective, permit, nonce)?;
        ensure!(
            self.selected.proof.anchor == original && self.selected.proof.key == key,
            "borrowed direct selection changes original reference or read context"
        );
        if matches!(request, ObjectRead::Payload) {
            return Ok(DirectBorrowedRead::ColdRequired);
        }
        let projection = project_object_record(
            self.selected.frame.header,
            self.selected.frame.array_length,
            request,
        )?;
        let (offset, len) = match projection {
            ObjectRecordProjection::Value { offset } => (offset, VALUE_BYTES),
            ObjectRecordProjection::ArrayLen { offset, .. } => (offset, 4),
            ObjectRecordProjection::Payload { .. } => return Ok(DirectBorrowedRead::ColdRequired),
        };
        let frame = &self.selected.frame;
        let inner_end = offset
            .checked_add(len)
            .context("borrowed object range overflow")?;
        ensure!(
            inner_end <= usize::try_from(frame.header.record_len)?,
            "borrowed object range out of bounds"
        );
        let absolute = frame
            .start
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(offset))
            .context("borrowed direct range offset overflow")?;
        let end = absolute
            .checked_add(len)
            .context("borrowed direct range overflow")?;
        ensure!(
            absolute >= self.payload_start && end <= frame.end && end <= frame.chunk_tail,
            "borrowed direct range exceeds admitted allocation"
        );
        for block in absolute / BLOCK_SIZE..=(end - 1) / BLOCK_SIZE {
            if !frame.blocks.contains(&Some(u32::try_from(block)?)) {
                // A cache hit never grants authority for another block. The
                // existing cold scope alone can validate and refresh proofs.
                return Ok(DirectBorrowedRead::ColdRequired);
            }
        }
        let relative = absolute
            .checked_sub(self.payload_start)
            .context("borrowed payload range underflow")?;
        // SAFETY: the exact actual guard/source/nonce and selected context
        // were checked above and remain borrowed throughout this operation.
        // Cold construction certified committed immutable application data and
        // authenticated the pin's actual backing/range. Bounds and all touched
        // block proofs were checked before borrowing. The independent pin
        // retains its allocation across writer remaps. This decoder only
        // returns owned values; it never reenters mutation, nested resolution,
        // State or cache operations. The concrete backend calls it exactly once.
        let result = unsafe {
            self.range
                .with_range(relative, len, |bytes| match projection {
                    ObjectRecordProjection::Value { .. } => {
                        Ok(DirectObjectReadResult::Value(decode_direct_value(bytes)?))
                    }
                    ObjectRecordProjection::ArrayLen { length, .. } => {
                        let actual = u32::from_le_bytes(bytes.try_into().unwrap());
                        ensure!(
                            usize::try_from(actual)? == length,
                            "direct array length changed"
                        );
                        Ok(DirectObjectReadResult::Len(length))
                    }
                    ObjectRecordProjection::Payload { .. } => unreachable!(),
                })
        };
        // Bounds were established before the concrete range call. Count the
        // byte exposure even when decoding rejects its contents, as on the
        // existing copy-then-decode path. No bookkeeping remains in production.
        #[cfg(test)]
        {
            let counters = &frame.binding.descriptor.0.counters;
            counters.record_ranges.fetch_add(1, Ordering::Relaxed);
            counters
                .record_bytes
                .fetch_add(len as u64, Ordering::Relaxed);
        }
        let result = result?;
        #[cfg(test)]
        if matches!(projection, ObjectRecordProjection::Value { .. }) {
            frame
                .binding
                .descriptor
                .0
                .counters
                .projected_slots
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(DirectBorrowedRead::Value(result))
    }
}

const _: fn() = || {
    fn send_sync_debug<T: Send + Sync + core::fmt::Debug>() {}
    send_sync_debug::<DirectBorrowedView>();
};

#[cfg(all(test, unix))]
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

    fn scalar(value: i32) -> DirectObjectReadResult {
        DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(value)))
    }

    #[test]
    fn repeated_warm_scalar_reads_retain_no_extra_references_or_record_scopes() -> Result<()> {
        let fixture = Fixture::new(2)?;
        let (guard, collective, mut view, key) = cold_view(&fixture, 2)?;
        let references = (
            Arc::strong_count(&guard),
            Arc::strong_count(&view.selected.frame.binding),
            Arc::strong_count(&view.selected.frame.binding.descriptor.0),
            Arc::strong_count(&view.selected.frame.certificate.as_ref().unwrap().outcome),
        );
        let before = fixture.reader.counters();
        let mechanisms_before = mechanisms::snapshot();
        for _ in 0..64 {
            match view.read(
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0),
            )? {
                DirectBorrowedRead::Value(value) => assert_eq!(value, scalar(2)),
                DirectBorrowedRead::ColdRequired => panic!("proved scalar unexpectedly went cold"),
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
    fn warm_binding_checks_refuse_foreign_guard_nonce_source_and_context_before_reading()
    -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
        let other_guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let next = fixture.reader.begin_collective(&guard, 32)?.unwrap();
        let before = fixture.reader.counters();
        assert!(
            view.read(
                &collective,
                &other_guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
        assert!(
            view.read(
                &collective,
                &guard,
                32,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
        assert!(
            view.read(
                &next,
                &guard,
                32,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
        let wrong = PersistentDirectRef::new(
            fixture.words[0].file_offset() + 4,
            fixture.words[0].generation(),
        )?;
        assert!(
            view.read(
                &collective,
                &guard,
                31,
                wrong,
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
        for changed in [
            DirectSelectionKey::new(2, 1, 2, 3),
            DirectSelectionKey::new(1, 2, 2, 3),
            DirectSelectionKey::new(1, 1, 3, 3),
            DirectSelectionKey::new(1, 1, 2, 4),
        ] {
            assert!(
                view.read(
                    &collective,
                    &guard,
                    31,
                    fixture.words[0],
                    changed,
                    ObjectRead::StructField(0)
                )
                .is_err()
            );
        }
        let other = Fixture::new(1)?;
        let other_segment = other.reader.begin_collective(&other_guard, 31);
        assert!(
            other_segment.is_err(),
            "same-source runtime admission must not transfer to another source"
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
        Ok(())
    }

    #[test]
    fn missing_block_proof_is_cold_and_only_the_cold_reader_can_repair_it() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
        // This is a proof-cache eviction, not mutation of admitted bytes.
        view.selected.frame.blocks = [None; 4];
        let before = fixture.reader.counters();
        assert!(matches!(
            view.read(
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )?,
            DirectBorrowedRead::ColdRequired
        ));
        assert_eq!(fixture.reader.counters(), before);
        let scope = fixture.reader.collective_scope(&guard, &collective, 31)?;
        let record = scope.attach_selected(&view.selected, fixture.words[0], &key)?;
        assert_eq!(record.read(ObjectRead::StructField(0))?, scalar(1));
        view = record.into_borrowed_view()?.unwrap();
        drop(scope);
        assert!(matches!(
            view.read(
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )?,
            DirectBorrowedRead::Value(_)
        ));
        Ok(())
    }

    #[test]
    fn expired_guard_cannot_be_revived_by_a_pinned_mapping_or_facts() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
        let weak = Arc::downgrade(&guard);
        drop(guard);
        assert!(weak.upgrade().is_none());
        let gc = fixture.runtime.begin_persistent_gc()?;
        assert_eq!(fixture.live_leases()?, 0);
        drop(gc);
        let replacement = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        assert!(
            view.read(
                &collective,
                &replacement,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )
            .is_err()
        );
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
        let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
        let before = fixture.reader.counters();
        assert!(
            view.read(
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(1)
            )
            .is_err()
        );
        assert!(matches!(
            view.read(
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
            view.read(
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
        assert_eq!(after.record_bytes - before.record_bytes, 20);
        assert_eq!(after.projected_slots, before.projected_slots);
        Ok(())
    }

    #[test]
    fn warm_pin_survives_independent_writer_mapping_growth() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
        fixture.native()?.grow_to_blocks(96)?;
        assert!(matches!(
            view.read(
                &collective,
                &guard,
                31,
                fixture.words[0],
                key,
                ObjectRead::StructField(0)
            )?,
            DirectBorrowedRead::Value(_)
        ));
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
            let (guard, collective, mut view, key) = cold_view(&fixture, 1)?;
            let before = fixture.reader.counters();
            let mechanisms_before = mechanisms::snapshot();
            match view.read(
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
            assert_eq!(
                fixture.reader.counters().record_bytes - before.record_bytes,
                4
            );
            if elements > 0 {
                match view.read(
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
            assert!(
                view.read(
                    &collective,
                    &guard,
                    31,
                    fixture.words[0],
                    key,
                    ObjectRead::ArrayElement(elements)
                )
                .is_err()
            );
            assert_eq!(mechanisms::snapshot(), mechanisms_before);
            assert_eq!(fixture.live_leases()?, 0);
        }
        Ok(())
    }
}
