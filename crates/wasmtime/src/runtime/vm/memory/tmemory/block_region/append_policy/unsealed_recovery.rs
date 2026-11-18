//! A cold no-seal selection may authenticate orphan control allocations. Keep
//! that exact negative observation through ordinary refresh, never through a
//! changed control image, policy revision, or backing/cohort. No trim authority.
use super::*;

#[derive(Clone, Debug)]
pub(super) struct UnsealedRecoveryWitness {
    backing: StorageCoordinationKey,
    scope: ControlScope,
    revision: AppendPolicyRevision,
    blocks: usize,
    bytes_len: usize,
    headers: Vec<(u32, BlockMeta, Vec<u8>, Vec<TxLogEntry>)>,
}
impl UnsealedRecoveryWitness {
    pub(super) fn capture(
        view: &BlockRegionBackendView<'_>,
        backing: &StorageCoordinationKey,
        scope: ControlScope,
        revision: AppendPolicyRevision,
    ) -> Result<Self> {
        ensure!(
            scope.region == 0 && revision.batch.is_none(),
            "no-seal witness requires its single-region genesis cohort"
        );
        ensure!(
            view.storage_incarnation()?
                == StorageIncarnation {
                    high: scope.incarnation_high,
                    low: scope.incarnation_low
                }
                && view
                    .mapped_region_source()
                    .context("no-seal witness lacks mapping")?
                    .storage_coordination_key()?
                    == *backing,
            "no-seal recovery backing or incarnation changed"
        );
        Ok(Self {
            backing: backing.clone(),
            scope,
            revision,
            blocks: view.num_blocks(),
            bytes_len: view.bytes_len(),
            headers: Self::headers(view, scope)?,
        })
    }
    fn headers(
        view: &BlockRegionBackendView<'_>,
        scope: ControlScope,
    ) -> Result<Vec<(u32, BlockMeta, Vec<u8>, Vec<TxLogEntry>)>> {
        let physical = PhysicalInventory::scan(view, 0)?;
        ensure!(physical.scope == scope, "no-seal recovery scope changed");
        let mut headers = Vec::new();
        for stream in [GC_CONTROL_STREAM, GC_CARRIER_STREAM] {
            if let Some(index) = physical.streams.get(&stream) {
                for log in &index.logs {
                    headers.push((
                        log.block,
                        view.block_meta(log.block)?,
                        view.log_block_header(log.block)?.as_bytes().to_vec(),
                        view.log_block_entries(log.block)?,
                    ));
                }
                for &(block, _) in index.object_chunks.values() {
                    headers.push((
                        block,
                        view.block_meta(block)?,
                        view.data_chunk_header(block)?.as_bytes().to_vec(),
                        Vec::new(),
                    ));
                }
            }
        }
        Ok(headers)
    }
    fn validate(
        &self,
        slot: &AppendPolicySlot,
        state: &SharedState,
        physical: &BlockRegionBackendView<'_>,
        projected: &BlockRegionBackendView<'_>,
    ) -> Result<()> {
        ensure!(
            self.backing == slot.backing
                && state.scope == Some(self.scope)
                && state.revision == self.revision
                && state.policy.is_none()
                && !state.authority_required,
            "no-seal recovery authority changed"
        );
        let current = Self::capture(physical, &self.backing, self.scope, self.revision)?;
        ensure!(
            current.blocks == self.blocks
                && current.bytes_len == self.bytes_len
                && projected.num_blocks() == self.blocks
                && projected.bytes_len() == self.bytes_len
                && current.headers == self.headers
                && Self::headers(projected, self.scope)? == self.headers,
            "no-seal recovery control image changed; restore required"
        );
        Ok(())
    }
}
impl AppendPolicySlot {
    pub(super) fn refresh_unsealed_observation(
        &self,
        physical: &BlockRegionBackendView<'_>,
        projected: &BlockRegionBackendView<'_>,
    ) -> Result<()> {
        let mut state = self.lock()?;
        // A failed comparison must revoke the old cached permission as well.
        state.unsealed_verified = false;
        if state.policy.is_none()
            && let Some(witness) = &state.unsealed_recovery
        {
            witness.validate(self, &state, physical, projected)?;
            state.unsealed_verified = true;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::persist::GcPageReader;

    #[test]
    fn direct_gc_no_seal_witness_refresh_first_write_foreign_and_corrupt_headers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("orphan");
        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 24)?;
        let block = region.alloc_log_block(GC_CARRIER_STREAM, 0)?;
        region.flush_log_block(block)?;
        region.fence()?;
        let reader = GcPageReader::from_region_view(&region.view())?;
        assert!(
            restore_control_cohort(&reader, vec![ControlRegionWriter::File(&mut region)])?
                .is_none()
        );
        region.refresh_from_image()?;
        let data = region.stream_cursor(0x4000_0007);
        let bytes = TMemory::encode_publication_data_record((6u64 << 60) | 1, 1, 6, 1, &[0; 32])?;
        let at = region.append_data_record(data, &bytes)?;
        let mut entry = TxLogEntry::new((6u64 << 60) | 1, 1, 3, at.data_block, at.data_offset);
        entry.set_data_block_generation(region.block_generation(at.data_block)?)?;
        entry.seal_crc32();
        let stream = region.stream_cursor(7);
        region.append_log_entry(stream, entry)?;
        region.flush_data_chunk(at.chunk_start_block)?;
        region.fence()?;
        region.refresh_from_image()?;
        let slot = region.raw_append_policy_slot()?;
        let witness = slot.lock()?.unsealed_recovery.clone().unwrap();
        let foreign_path = dir.path().join("foreign");
        std::fs::copy(&path, &foreign_path)?;
        let foreign = FileBackedMemoryBlockRegion::open_for_test(&foreign_path)?;
        {
            let state = slot.lock()?;
            assert!(
                witness
                    .validate(&slot, &state, &foreign.view(), &foreign.view())
                    .is_err()
            );
        }
        let mut header = region.log_block_header(block)?;
        header.block_seq = 9;
        region.write_log_block_header(block, header)?;
        let _measurement = io_measurement::begin();
        assert!(region.refresh_from_image().is_err());
        assert!(region.append_data_record(data, &bytes).is_err());
        assert_eq!(io_measurement::snapshot().write_attempted_calls, 0);
        Ok(())
    }
}
