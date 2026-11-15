//! private retained transports for same-process pending reconciliation.
//! Reconstructing these backends performs only RAM allocation and reads. Their
//! native exclusion still rejects every ordinary mutation; this is NOT an open,
//! repair, execution-adoption or quarantine-release capability.
use super::*;

#[derive(Debug)]
pub(in super::super) enum PendingNativeTransport {
    File(FileBackedMapping),
    Dax {
        mapping: FileBackedMapping,
        persist: PersistEngine,
        require_fsdax: bool,
    },
}
pub(crate) enum PendingNativeRegion {
    File(FileBackedMemoryBlockRegion),
    Dax(DaxPmemBlockRegion),
}
impl PendingNativeTransport {
    pub(in super::super) fn capture_file(native: &FileBackedMemoryBlockRegion) -> Self {
        Self::File(native.mapping.clone()) // Clone strips preparation grant.
    }
    pub(in super::super) fn capture_dax(native: &DaxPmemBlockRegion) -> Self {
        Self::Dax {
            mapping: native.mapping.mapping.clone(),
            persist: native.mapping.persist,
            require_fsdax: native.mapping.require_fsdax,
        }
    }
    fn mapping(&self) -> &FileBackedMapping {
        match self {
            Self::File(mapping) | Self::Dax { mapping, .. } => mapping,
        }
    }
    pub(in super::super) fn backing(&self) -> Result<StorageCoordinationKey> {
        self.mapping().storage_coordination_key()
    }
    pub(in super::super) fn reconstruct_read_only(
        &self,
        backing: &StorageCoordinationKey,
        scope: ControlScope,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<PendingNativeRegion> {
        ensure!(
            self.backing()? == *backing,
            "pending retained transport backing changed"
        );
        let mapping = self.mapping().with_execution_owner(Some(owner))?;
        ensure!(
            mapping.len() > 0 && mapping.len() % BLOCK_SIZE == 0,
            "pending native transport geometry changed"
        );
        let blocks = mapping.len() / BLOCK_SIZE;
        let native = match self {
            Self::File(_) => {
                let mut native = FileBackedMemoryBlockRegion::with_mapping(mapping, blocks)?;
                let header = native.region_header()?;
                native.validate_region_header(header)?;
                native.load_block_meta_table(header)?;
                PendingNativeRegion::File(native)
            }
            Self::Dax {
                persist,
                require_fsdax,
                ..
            } => {
                let mut native = DaxPmemBlockRegion::with_mapping(
                    DaxPmemMapping {
                        mapping,
                        persist: *persist,
                        require_fsdax: *require_fsdax,
                    },
                    blocks,
                )?;
                let header = native.region_header()?;
                native.validate_region_header(header)?;
                native.load_block_meta_table(header)?;
                PendingNativeRegion::Dax(native)
            }
        };
        let incarnation = native.view().storage_incarnation()?;
        ensure!(
            incarnation.high == scope.incarnation_high && incarnation.low == scope.incarnation_low,
            "pending retained transport incarnation changed"
        );
        Ok(native)
    }
}
impl PendingNativeRegion {
    pub(in super::super) fn view(&self) -> BlockRegionBackendView<'_> {
        match self {
            Self::File(native) => native.view(),
            Self::Dax(native) => native.view(),
        }
    }
    pub(in super::super) fn writer(&mut self) -> ControlRegionWriter<'_> {
        match self {
            Self::File(native) => ControlRegionWriter::File(native),
            Self::Dax(native) => ControlRegionWriter::Dax(native),
        }
    }
}

impl PendingNativeRegion {
    pub(in super::super) fn restore_allocator_snapshot(
        &mut self,
        plan: &ControlRegionPlan,
        completed: &[usize],
        revision: AppendPolicyRevision,
    ) -> Result<()> {
        let view = self.view();
        for &index in completed {
            let claim = plan.claims[index];
            let expected = BlockMeta::active(
                claim.kind,
                claim.generation,
                claim.stream,
                claim.start,
                claim.blocks,
            );
            for block in claim.start
                ..claim
                    .start
                    .checked_add(claim.blocks)
                    .context("pending completed extent overflow")?
            {
                ensure!(
                    view.block_meta(block)? == expected,
                    "acknowledged pending extent changed"
                );
            }
        }
        let mut streams = plan.original_streams.clone();
        for &index in completed {
            let claim = plan.claims[index];
            let state = streams.entry(claim.stream).or_default();
            if claim.kind == BlockKind::Log {
                state.next_log_block_seq = claim
                    .sequence
                    .checked_add(1)
                    .context("pending sequence overflow")?;
                state.current_log_block_start = Some(claim.start);
            } else {
                state.next_data_chunk_seq = claim
                    .sequence
                    .checked_add(1)
                    .context("pending sequence overflow")?;
                state.current_data_chunk_start = Some(claim.start);
            }
        }
        macro_rules! restore {
            ($native:expr) => {{
                let native = $native;
                let reserved = reserved_metadata_blocks(native.block_metas.len())?;
                for (block, (entry, meta)) in native
                    .block_entries
                    .iter_mut()
                    .zip(&native.block_metas)
                    .enumerate()
                {
                    let active = meta.is_active_or_sealed()?;
                    entry.used = u8::from(active);
                    entry.list_num = if block < reserved {
                        ListKind::Metadata
                    } else if active {
                        ListKind::Used
                    } else {
                        ListKind::LargeFree
                    } as i16;
                }
                native.streams = streams;
                native.append_policy_revision = revision;
                native.alloc_hint = 0;
                native.freed_below_hint.clear();
            }};
        }
        match self {
            Self::File(native) => restore!(native),
            Self::Dax(native) => restore!(native),
        }
        Ok(())
    }
}
