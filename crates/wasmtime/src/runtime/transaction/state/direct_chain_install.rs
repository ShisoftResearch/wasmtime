//! Owned preparation for native forward-cell repair. No live runtime metadata
//! changes until the separate prepared recovered-runtime installation commits.
use super::*;
use crate::runtime::transaction::direct_address::DirectRef;
use crate::runtime::transaction::direct_chain::{
    DirectChain, DirectChainMember, PreparedDirectChainState,
};
use crate::runtime::transaction::persist::direct_chain_format;
use crate::runtime::transaction::persist::direct_chain_recovery::{self, DirectChainForwardWrite};
#[cfg(all(test, unix))]
use crate::runtime::vm::block_region::StorageExecutionOwner;
use crate::runtime::vm::block_region::{
    BLOCK_SIZE, GcBlockKind, MappedRegionSource, StorageBackingPin,
};
use crate::runtime::vm::{RecoveredRegion, StorageIncarnation, TxDataRecordHeader};

#[derive(Debug)]
pub(crate) struct PreparedDirectChainInstall {
    reader: persist::GcPageReader,
    source: Arc<dyn MappedRegionSource>,
    pin: Arc<StorageBackingPin>,
    incarnation: StorageIncarnation,
    bytes_len: usize,
    writes: Vec<DirectChainForwardWrite>,
    registry: PreparedDirectChainState,
    orphan_births: u64,
}

impl TransactionState {
    /// Called inside scan recovery, using its ready native reader rather than
    /// reopening storage or using the composite application object mapping.
    pub(crate) fn prepare_recovered_direct_chain_install(
        &self,
        recovered: &RecoveredRegion,
    ) -> Result<PreparedDirectChainInstall> {
        let reader = self
            .recovery_gc_reader
            .as_ref()
            .context("direct-chain recovery requires its ready native reader")?
            .clone();
        let plan = direct_chain_recovery::plan(recovered, &reader)?;
        // Selected history may have forgotten nonobject commits. The final
        // region installer always performs the checked quiescent clock/domain
        // rebase, rather than treating this floor as a monotone clock restore.
        let mut objects = BTreeMap::new();
        for version in &plan.versions {
            ensure!(
                objects
                    .insert(
                        version.raw,
                        DirectChainMember {
                            object: ObjectId {
                                object_index: version.object
                            },
                            raw: version.raw,
                            predecessor: version.metadata.predecessor,
                            current_chain: version.current_chain,
                        }
                    )
                    .is_none(),
                "duplicate recovered direct version"
            );
        }
        let publications = plan
            .publications
            .into_iter()
            .map(|publication| {
                let members = publication
                    .members
                    .into_iter()
                    .map(|raw| {
                        let member = objects
                            .remove(&raw)
                            .context("recovered publication member lacks an object version")?;
                        Ok(member)
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((publication.key, publication.outcome, members))
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            objects.is_empty(),
            "recovered direct versions lack publication outcomes"
        );
        let registry = DirectChain::prepare_recovered_state(plan.timestamp_floor, publications)?;
        let (source, pin, bytes_len) = reader.with_region_view(0, |view| {
            ensure!(
                view.storage_incarnation()? == plan.incarnation,
                "direct-chain recovery source incarnation changed"
            );
            let source = view
                .mapped_region_source()
                .context("direct-chain recovery needs a native mapped source")?;
            let pin = source.backing_lifetime_pin()?;
            pin.validate_key()?;
            let bytes_len = view.bytes_len();
            ensure!(
                source.storage_coordination_key_for_range(0, bytes_len)?
                    == Some((pin.key().clone(), 0)),
                "direct-chain recovery source is not a complete region-local native mapping"
            );
            Ok((source, pin, bytes_len))
        })?;
        let prepared = PreparedDirectChainInstall {
            reader,
            source,
            pin,
            incarnation: plan.incarnation,
            bytes_len,
            writes: plan.forward_writes,
            registry,
            orphan_births: plan.orphan_births,
        };
        prepared.validate_source()?;
        Ok(prepared)
    }
}

impl PreparedDirectChainInstall {
    fn validate_source(&self) -> Result<()> {
        self.pin.validate_key()?;
        ensure!(
            self.reader.region_count()? == 1,
            "direct-chain recovery needs exactly one region"
        );
        self.reader.with_region_view(0, |view| {
            ensure!(
                view.storage_incarnation()? == self.incarnation
                    && view.bytes_len() == self.bytes_len,
                "direct-chain recovery source identity or extent changed"
            );
            let mapped = view
                .mapped_region_source()
                .context("native recovery mapping disappeared")?;
            let expected = Some((self.pin.key().clone(), 0));
            ensure!(
                mapped.storage_coordination_key_for_range(0, self.bytes_len)? == expected
                    && self
                        .source
                        .storage_coordination_key_for_range(0, self.bytes_len)?
                        == expected,
                "direct-chain recovery source backing changed"
            );
            let mut cells = BTreeSet::new();
            for write in &self.writes {
                let DirectRef::Persistent(raw) = DirectRef::decode_durable(write.raw)? else {
                    bail!("recovered cell owner is not a physical reference");
                };
                ensure!(
                    write.successor == 0
                        || matches!(
                            DirectRef::decode_durable(write.successor)?,
                            DirectRef::Persistent(_)
                        ),
                    "recovered successor is not a physical reference"
                );
                let at = usize::try_from(raw.file_offset())?;
                let cell = usize::try_from(write.cell_offset)?;
                ensure!(
                    cell.checked_add(8).is_some_and(|end| end <= self.bytes_len)
                        && cells.insert(cell),
                    "recovered cell is duplicate or out of bounds"
                );
                ensure!(
                    at.checked_add(56).is_some_and(|end| end <= self.bytes_len),
                    "recovered cell owner prefix is out of bounds"
                );
                let prefix = view.read(at, 56)?;
                let outer = TxDataRecordHeader::from_bytes(&prefix[..24])?;
                let inner =
                    super::super::object_heap::TxObjectHeader::read_from_prefix(&prefix[24..])?;
                ensure!(
                    outer.role == 0 && matches!(outer.kind, 6 | 7),
                    "recovered cell owner is not an object publication"
                );
                let immutable = persist::gc_object_immutable_len(outer, inner)?;
                let immutable_end = at
                    .checked_add(immutable)
                    .context("recovered immutable bundle overflow")?;
                let aux_at = immutable_end
                    .checked_sub(direct_chain_format::AUX_IMMUTABLE_BYTES)
                    .context("recovered auxiliary offset underflow")?;
                ensure!(
                    direct_chain_format::forward_cell_offset(aux_at)? == cell,
                    "recovered cell is not aligned in its auxiliary bundle"
                );
                let allocation_end = aux_at
                    .checked_add(direct_chain_format::AUX_ALLOCATION_BYTES)
                    .context("recovered auxiliary allocation overflow")?;
                ensure!(
                    allocation_end <= self.bytes_len,
                    "recovered auxiliary allocation exceeds storage"
                );
                direct_chain_format::metadata_from_aux(
                    outer,
                    &view.read(aux_at, direct_chain_format::AUX_IMMUTABLE_BYTES)?,
                )?;
                let first = u32::try_from(at / BLOCK_SIZE)?;
                let last = u32::try_from((allocation_end - 1) / BLOCK_SIZE)?;
                let meta = view.block_meta(first)?;
                ensure!(
                    meta.is_active_or_sealed()?
                        && meta.kind()? == GcBlockKind::ObjectData
                        && meta.generation == raw.generation(),
                    "recovered cell generation changed"
                );
                for block in first..=last {
                    let span = view.block_meta(block)?;
                    ensure!(
                        span.is_active_or_sealed()?
                            && span.kind()? == GcBlockKind::ObjectData
                            && span.chunk_start == meta.chunk_start
                            && span.chunk_blocks == meta.chunk_blocks
                            && span.generation == meta.generation,
                        "recovered cell allocation span changed"
                    );
                }
                let header = view.data_chunk_header(meta.chunk_start)?;
                let tail = (meta.chunk_start as usize)
                    .checked_add(header.tail_block_delta as usize)
                    .and_then(|n| n.checked_mul(BLOCK_SIZE))
                    .and_then(|n| n.checked_add(header.tail_in_block as usize))
                    .context("recovered cell durable tail overflow")?;
                ensure!(
                    allocation_end <= tail,
                    "recovered auxiliary allocation exceeds durable tail"
                );
                ensure!(
                    self.source.storage_coordination_key_for_range(cell, 8)?
                        == Some((self.pin.key().clone(), cell)),
                    "recovered cell source range changed"
                );
            }
            Ok(())
        })
    }

    /// Apply after leaving recovery callbacks and all mapped-slice borrows.
    /// A failed cache write leaves the actual runtime quarantined; reopening
    /// repeats the entire rebuild and never trusts a partially repaired cell.
    pub(crate) fn install_staging(
        self,
        runtime: &TransactionRegionRuntime,
        staged: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
    ) -> Result<()> {
        runtime.validate_capture_admission(permit)?;
        let owner = runtime.storage_execution_owner()?;
        owner.validate(self.pin.key())?;
        self.validate_source()?;
        staged.install_recovered_direct_chain_staging(self.registry)?;
        runtime.quarantine_direct_chain_recovery(permit)?;
        for write in self.writes {
            self.source.store_rebuildable_forward_cell_with_owner(
                write.cell_offset as usize,
                write.successor,
                &owner,
            )?;
        }
        let orphans = self.orphan_births;
        runtime.count_in_place(|counters| {
            counters
                .orphan_births_dropped
                .fetch_add(orphans, core::sync::atomic::Ordering::Relaxed);
        });
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::runtime::transaction::commit_record::CommitState;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;
    use crate::runtime::transaction::direct_chain::DirectPublicationKey;
    use crate::runtime::transaction::object_heap::TxObjectHeader;
    use crate::runtime::transaction::persist::direct_chain_format::VersionMetadata;
    use crate::runtime::transaction::type_layout::{PersistentTypeLayout, TypeLayoutId};
    use crate::runtime::vm::block_region::{
        FileBackedMemoryBlockRegion, StorageCoordinationKey, recover_file_backed_region_snapshot,
    };
    use crate::runtime::vm::{PackedGranuleDomain, TxLogEntry, pack_object_granule_id};
    use core::sync::atomic::{AtomicUsize, Ordering};

    fn native_fixture() -> Result<(
        tempfile::TempDir,
        RecoveredRegion,
        TransactionState,
        Vec<u64>,
    )> {
        let directory = tempfile::tempdir()?;
        let mut region = FileBackedMemoryBlockRegion::create_for_test(
            &directory.path().join("chain-install"),
            32,
        )?;
        region.append_type_layout_metadata(&PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(1).unwrap(),
            fingerprint: 1,
            body_size: 0,
            fields: Vec::new(),
        })?;
        let mut words = Vec::new();
        for transaction in 1..=3 {
            let inner = TxObjectHeader {
                record_len: 32,
                object_id: 0,
                version: transaction,
                kind: ObjectKind::Struct as u16,
                flags: 0,
                type_layout_id: 1,
            };
            let outer = TxDataRecordHeader {
                logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, 0)?,
                version: transaction,
                kind: PackedGranuleDomain::TStruct as u16,
                role: 0,
                payload_len: 32,
                type_info: 1,
            };
            let key = DirectPublicationKey {
                stream: 7,
                transaction,
            };
            let allocation = direct_chain_format::encode_version_record(
                [outer.as_bytes().as_slice(), inner.as_bytes().as_slice()].concat(),
                VersionMetadata {
                    predecessor: words.last().copied().unwrap_or(0),
                    timestamp: u64::from(transaction),
                    publication: key,
                },
            )?;
            let stream = region.stream_cursor(0x4000_0007);
            let at = region.append_data_record(stream, &allocation)?;
            region.flush_data_chunk(at.chunk_start_block)?;
            let raw = PersistentDirectRef::new(
                u64::from(at.data_block) * BLOCK_SIZE as u64 + u64::from(at.data_offset),
                region.block_generation(at.data_block)?,
            )?
            .as_raw();
            words.push(raw);
            if transaction != 2 {
                let mut entry = TxLogEntry::new(
                    outer.logical_id,
                    transaction,
                    (transaction << 1) | 1,
                    at.data_block,
                    at.data_offset,
                );
                entry.set_data_block_generation(region.block_generation(at.data_block)?)?;
                entry.seal_crc32();
                let stream = region.stream_cursor(7);
                let block = region.append_log_entry(stream, entry)?;
                region.flush_log_block(block)?;
            }
            let DirectRef::Persistent(word) = DirectRef::decode(raw)? else {
                unreachable!()
            };
            // Stale persisted cache data is never an input to the planner.
            region.write(
                direct_chain_format::forward_cell_offset(
                    word.file_offset() as usize + allocation.len()
                        - direct_chain_format::AUX_ALLOCATION_BYTES,
                )?,
                &u64::MAX.to_le_bytes(),
            )?;
        }
        region.fence()?;
        let recovered = recover_file_backed_region_snapshot(&region)?;
        let mut state = TransactionState::default();
        state.recovery_gc_reader = Some(persist::GcPageReader::from_region_view(&region.view())?);
        Ok((directory, recovered, state, words))
    }

    fn claim(
        runtime: &TransactionRegionRuntime,
        prepared: &PreparedDirectChainInstall,
    ) -> Result<()> {
        runtime
            .storage_execution_owner()?
            .claim(vec![prepared.pin.clone()])
    }

    #[test]
    fn native_recovery_repairs_all_cells_and_installs_committed_and_aborted_outcomes() -> Result<()>
    {
        let (_directory, recovered, state, words) = native_fixture()?;
        let prepared = state.prepare_recovered_direct_chain_install(&recovered)?;
        let source = prepared.source.clone();
        let writes = prepared.writes.clone();
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        claim(&runtime, &prepared)?;
        let permit = runtime.begin_storage_recovery()?;
        let staged = TransactionRegionRuntime::default();
        prepared.install_staging(&runtime, &staged, &permit)?;
        // Only the isolated registry has changed until the complete install.
        assert_eq!(
            runtime
                .direct_chain()
                .latest_object_timestamp(ObjectId { object_index: 0 })?,
            None
        );
        for write in &writes {
            source.with_mapped_slice(write.cell_offset as usize, 8, &mut |bytes| {
                assert_eq!(bytes, &write.successor.to_le_bytes());
                Ok(())
            })?;
        }
        let install = runtime.prepare_recovered_runtime_install(staged, false, false, &permit)?;
        install.commit_with_local(&permit, || ())?;
        assert_eq!(
            runtime.direct_chain().outcome(
                DirectPublicationKey {
                    stream: 7,
                    transaction: 2
                },
                words[1]
            )?,
            CommitState::Aborted
        );
        assert_eq!(
            runtime.direct_chain().outcome(
                DirectPublicationKey {
                    stream: 7,
                    transaction: 3
                },
                words[2]
            )?,
            CommitState::Committed(3)
        );
        assert_eq!(
            runtime
                .direct_chain()
                .latest_object_timestamp(ObjectId { object_index: 0 })?,
            Some(3)
        );
        assert_eq!(runtime.direct_chain().next_timestamp()?, 4);
        drop(permit);
        drop(runtime.begin_user_transaction_region()?);
        Ok(())
    }

    #[derive(Debug)]
    struct FailSecondCell {
        source: Arc<dyn MappedRegionSource>,
        calls: AtomicUsize,
    }
    impl MappedRegionSource for FailSecondCell {
        fn storage_coordination_key_for_range(
            &self,
            offset: usize,
            len: usize,
        ) -> Result<Option<(StorageCoordinationKey, usize)>> {
            self.source.storage_coordination_key_for_range(offset, len)
        }
        fn backing_lifetime_pin(&self) -> Result<Arc<StorageBackingPin>> {
            self.source.backing_lifetime_pin()
        }
        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            f: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.source.with_mapped_slice(offset, len, f)
        }
        fn store_rebuildable_forward_cell_with_owner(
            &self,
            offset: usize,
            value: u64,
            owner: &Arc<StorageExecutionOwner>,
        ) -> Result<()> {
            ensure!(
                self.calls.fetch_add(1, Ordering::Relaxed) != 1,
                "injected second cell write failure"
            );
            self.source
                .store_rebuildable_forward_cell_with_owner(offset, value, owner)
        }
    }

    #[test]
    fn partial_native_cell_repair_keeps_admission_closed_and_can_rebuild_on_retry() -> Result<()> {
        let (_directory, recovered, state, _) = native_fixture()?;
        let mut prepared = state.prepare_recovered_direct_chain_install(&recovered)?;
        prepared.source = Arc::new(FailSecondCell {
            source: prepared.source.clone(),
            calls: AtomicUsize::new(0),
        });
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        claim(&runtime, &prepared)?;
        let permit = runtime.begin_storage_recovery()?;
        assert!(
            prepared
                .install_staging(&runtime, &TransactionRegionRuntime::default(), &permit)
                .is_err()
        );
        assert_eq!(
            runtime
                .direct_chain()
                .latest_object_timestamp(ObjectId { object_index: 0 })?,
            None
        );
        drop(permit);
        assert!(runtime.begin_user_transaction_region().is_err());
        let retry = state.prepare_recovered_direct_chain_install(&recovered)?;
        let permit = runtime.begin_storage_recovery()?;
        let staged = TransactionRegionRuntime::default();
        retry.install_staging(&runtime, &staged, &permit)?;
        runtime
            .prepare_recovered_runtime_install(staged, false, false, &permit)?
            .commit_with_local(&permit, || ())?;
        drop(permit);
        drop(runtime.begin_user_transaction_region()?);
        assert_eq!(
            runtime
                .direct_chain()
                .latest_object_timestamp(ObjectId { object_index: 0 })?,
            Some(3)
        );
        Ok(())
    }
}
