//! Reclamation after an installed complete capture. The cursor owns native
//! alias exclusion across calls; its in-memory inventory is never recovery
//! authority. Restart derives the same permissions from the selected seal.
use super::super::region_runtime::{
    PersistentGcRegionPermit, SourceKey, SourceRetirementToken, TransactionRegionRuntime,
};
use super::*;
use crate::runtime::transaction::addressing::SELECTED_IS_OFFSET;
use crate::runtime::vm::block_region::{GcBlockKind as BlockKind, ValidatedControlBundle};
use gc_control::{CapturedStreamState, ControlResume, ControlScope};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ControlRetirementExtent {
    pub(crate) key: SourceKey,
    pub(crate) kind: BlockKind,
    pub(crate) owner: u32,
}

/// Object-data chunks control retirement keeps only because a live record
/// lies in them, while they also hold other bytes (dead records, superseded
/// versions): the fragmentation a NonMoving cycle leaves.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeptMixedChunks {
    pub(crate) chunks: u64,
    /// Encoded bytes of the resident (live) records in them.
    pub(crate) live_bytes: u64,
    /// Used bytes of those chunks not held by a resident record.
    pub(crate) dead_bytes: u64,
}

#[derive(Debug)]
pub(crate) struct ControlRetirementCursor {
    kept: KeptMixedChunks,
    owner: Arc<StorageExecutionOwner>,
    preparation: PreparationExclusion,
    selected: Arc<ValidatedControlBundle>,
    candidates: Vec<ControlRetirementExtent>,
    next: usize,
    pending: Option<SourceRetirementToken>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving_completion:
        Option<crate::runtime::transaction::direct_move_install::DirectMoveCompletion>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    normalization:
        Option<crate::runtime::transaction::direct_move_install::InstalledDirectMoveTopology>,
}

impl ControlRetirementCursor {
    /// Counted only by `prepare_control_retirement_counting`; zero otherwise.
    pub(crate) fn kept_mixed_chunks(&self) -> KeptMixedChunks {
        self.kept
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn moving_completion(
        &self,
    ) -> Option<crate::runtime::transaction::direct_move_install::DirectMoveCompletion> {
        self.moving_completion
    }

    /// Keep the same native/runtime exclusion while a completed retirement
    /// hands off to an optional forget-only seal. Failure retains preparation.
    pub(crate) fn into_capture(
        &mut self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<crate::runtime::vm::block_region::CaptureBarrier<'static>> {
        ensure!(
            self.next == self.candidates.len() && self.pending.is_none(),
            "control retirement is not completely acknowledged"
        );
        self.preparation.into_capture(permit)
    }
}

#[derive(Debug, Default)]
pub(crate) struct ControlRetirementReport {
    pub(crate) work: usize,
    pub(crate) retired_bytes: u64,
    pub(crate) retired_log_blocks: Vec<u32>,
    pub(crate) retired_data_chunks: Vec<u32>,
    pub(crate) blocked: bool,
    pub(crate) done: bool,
}

fn covered_log(state: &CapturedStreamState, sequence: u32, entries: u32, eligible: bool) -> bool {
    match state {
        CapturedStreamState::Closed(cut) => {
            eligible
                && (sequence < cut.closed.sequence
                    || (sequence == cut.closed.sequence
                        && !matches!(cut.resume, ControlResume::RetainedBoundary(_))
                        && entries == cut.closed.entry))
        }
        CapturedStreamState::Abandoned(a) => {
            sequence < a.endpoint.next_log_sequence
                && a.endpoint
                    .last_log
                    .is_some_and(|p| sequence != p.sequence || entries == p.entry)
        }
        CapturedStreamState::SupersededPrefix(p) => {
            sequence < p.endpoint.next_log_sequence
                && p.endpoint
                    .last_log
                    .is_some_and(|end| sequence != end.sequence || entries == end.entry)
        }
        CapturedStreamState::GenesisRetained { .. } => false,
    }
}

/// Nonmoving retention applies to every retirement path, not just the
/// whole-dead scanner. A current ID can still be addressed through any older
/// physical member, including an aborted routing intermediate. This does not
/// authenticate its payload or turn it into an ordinary copy source.
fn chunk_has_live_direct_member(
    view: &BlockRegionBackendView<'_>,
    chunk: u32,
    live: &BTreeSet<u64>,
) -> Result<bool> {
    use crate::runtime::transaction::object_heap::TxObjectHeader;
    use crate::runtime::vm::{TxDataRecordHeader, unpack_object_granule_id};
    let header = view.data_chunk_header(chunk)?;
    let base = (chunk as usize)
        .checked_mul(view.block_size())
        .context("chain retention chunk overflow")?;
    let tail = (header.tail_block_delta as usize)
        .checked_mul(view.block_size())
        .and_then(|n| n.checked_add(header.tail_in_block as usize))
        .context("chain retention tail overflow")?;
    let mut at = core::mem::size_of_val(&header);
    ensure!(
        tail <= header.chunk_blocks as usize * view.block_size(),
        "chain retention tail exceeds chunk"
    );
    while at < tail {
        ensure!(
            at.checked_add(24).is_some_and(|end| end <= tail),
            "truncated chain retention header"
        );
        let outer = TxDataRecordHeader::from_bytes(view.read(base + at, 24)?)?;
        let mut len = 24usize
            .checked_add(outer.payload_len as usize)
            .context("chain retention frame overflow")?;
        ensure!(
            at.checked_add(len).is_some_and(|end| end <= tail),
            "chain retention frame exceeds tail"
        );
        if outer.role == 0 {
            if let Ok((_, object)) = unpack_object_granule_id(outer.logical_id) {
                if live.contains(&object) {
                    return Ok(true);
                }
                ensure!(outer.payload_len >= 32, "truncated direct retention object");
                let inner = TxObjectHeader::read_from_prefix(&view.read(base + at + 24, 32)?)?;
                len = super::gc_object_immutable_len(outer, inner)?
                    .checked_add(super::direct_chain_format::AUX_RESERVED_BYTES)
                    .context("chain retention allocation overflow")?;
                ensure!(
                    at.checked_add(len).is_some_and(|end| end <= tail),
                    "chain retention bundle exceeds tail"
                );
            }
        }
        at += len;
    }
    Ok(false)
}

impl TxDurableLog {
    /// Synchronous metadata inventory. No fixed RAM cap or heap-independent
    /// pause bound is claimed. All source bytes remain untouched here.
    pub(crate) fn prepare_control_retirement(
        &mut self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
    ) -> Result<ControlRetirementCursor> {
        self.prepare_control_retirement_counting(runtime, permit, false)
    }

    /// As `prepare_control_retirement`; with `count_kept` it also counts the
    /// chunks it keeps only for a live record (`KeptMixedChunks`): one map
    /// insert per resident source, which the protection walk visits anyway,
    /// and one chunk-header read per kept chunk.
    pub(crate) fn prepare_control_retirement_counting(
        &mut self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        count_kept: bool,
    ) -> Result<ControlRetirementCursor> {
        self.prepare_control_retirement_inner(
            runtime,
            permit,
            count_kept,
            #[cfg(feature = "transaction-gc-offset-moving")]
            None,
        )
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn prepare_direct_moving_retirement(
        &mut self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        topology: crate::runtime::transaction::direct_move_install::InstalledDirectMoveTopology,
        completion: crate::runtime::transaction::direct_move_install::DirectMoveCompletion,
    ) -> Result<ControlRetirementCursor> {
        let mut cursor =
            self.prepare_control_retirement_inner(runtime, permit, false, Some(topology))?;
        cursor.moving_completion = Some(completion);
        Ok(cursor)
    }

    fn prepare_control_retirement_inner(
        &mut self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        count_kept: bool,
        #[cfg(feature = "transaction-gc-offset-moving")] normalization: Option<
            crate::runtime::transaction::direct_move_install::InstalledDirectMoveTopology,
        >,
    ) -> Result<ControlRetirementCursor> {
        #[cfg(feature = "transaction-gc-offset-moving")]
        let session = if normalization.is_some() {
            runtime.begin_direct_normalization_capture(permit)?
        } else {
            runtime.begin_capture_session(permit)?
        };
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        let session = runtime.begin_capture_session(permit)?;
        let preparation = self.begin_control_preparation(permit, session)?;
        let reader = self.gc_page_reader()?;
        let selected = Arc::new(
            ValidatedControlBundle::read_selected(&reader, 0)?
                .context("history retirement requires selected complete capture")?,
        );
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(topology) = &normalization {
            topology.validate_selected(&selected)?;
        }
        let uncovered =
            crate::runtime::vm::block_region::ProtectedUncoveredLps::read(&reader, &selected)?;
        ensure!(
            uncovered.selected_id() == selected.id(),
            "retirement dependency authority mismatch"
        );
        let mut protected = BTreeSet::new();
        let mut live_ids = BTreeSet::new();
        let mut live_bytes = BTreeMap::<(u32, u32, u32), u64>::new();
        #[cfg(feature = "transaction-gc-offset-moving")]
        let mut normalized_current = selected
            .moves()
            .filter(|w| w.record().roles & super::direct_move::MOVE_CURRENT != 0)
            .map(|w| (w.record().replacement.object, w.record().replacement))
            .collect::<BTreeMap<_, _>>();
        #[cfg(feature = "transaction-gc-offset-moving")]
        let mut normalized_topology = selected.moving_epoch().is_some_and(|e| e.normalized)
            && selected.copies().next().is_none();
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        let normalized_topology = false;
        for member in selected.chain_members() {
            let r = member.reference;
            protected.insert((r.region, r.chunk, r.generation));
        }
        for witness in selected.copies() {
            let copy = witness.certificate().replacement;
            protected.insert((copy.region, copy.chunk, copy.generation));
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        for witness in selected.moves() {
            let r = witness.record().replacement;
            protected.insert((r.region, r.chunk, r.generation));
        }
        // Protect the entire current online directory, including host-only
        // survivors. A durable root walk alone is insufficient for this phase.
        let mut after = None;
        while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
            let entry = entry.context("resident retirement metadata disappeared")?;
            if SELECTED_IS_OFFSET {
                live_ids.insert(id.object_index);
            }
            if let Some(source) = &entry.record_source {
                let extent = self.describe_gc_resident_object_extent(&entry)?.address();
                #[cfg(feature = "transaction-gc-offset-moving")]
                {
                    normalized_topology &= normalized_current
                        .remove(&id.object_index)
                        .is_some_and(|r| GcObjectRecordRef { checksum: 0, ..r } == extent);
                }
                ensure!(
                    extent.object == id.object_index && extent.version == entry.record_version,
                    "resident retirement source identity mismatch"
                );
                reader.with_region_view(extent.region, |view| {
                    let mapped = view
                        .mapped_region_source()
                        .context("resident retirement source is unmapped")?;
                    let len = usize::try_from(extent.len)?;
                    let physical = (extent.block as usize)
                        .checked_mul(view.block_size())
                        .and_then(|n| n.checked_add(extent.offset as usize))
                        .context("resident retirement source offset overflow")?;
                    ensure!(
                        mapped
                            .storage_coordination_key_for_range(physical, len)?
                            .context("retirement backend lacks physical range identity")?
                            == source
                                .mapped_source
                                .storage_coordination_key_for_range(
                                    usize::try_from(source.location.data_record_offset)?,
                                    len
                                )?
                                .context(
                                    "retirement resident source lacks physical range identity"
                                )?,
                        "resident retirement source backing or offset mismatch"
                    );
                    Ok(())
                })?;
                protected.insert((extent.region, extent.chunk, extent.generation));
                if count_kept {
                    *live_bytes
                        .entry((extent.region, extent.chunk, extent.generation))
                        .or_default() += u64::from(extent.len);
                }
            }
            after = Some(id);
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            normalized_topology &= normalized_current.is_empty();
        }
        let mut logs = Vec::new();
        let mut data = Vec::new();
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                let incarnation = view.storage_incarnation()?;
                let scope = ControlScope {
                    incarnation_high: incarnation.high,
                    incarnation_low: incarnation.low,
                    region,
                };
                // Selection and these probes share one write-free preparation
                // call. Retain fresh log checks without rebuilding its index.
                let inventory = selected.inventory(scope)?;
                selected.validate_inventory(view, inventory)?;
                for (&stream, physical) in &inventory.streams {
                    let contract = selected
                        .streams()
                        .find(|s| s.scope == scope && s.stream == stream);
                    let eligible =
                        crate::runtime::vm::block_region::is_prefix_eligible_stream(stream)?;
                    for block in &physical.logs {
                        let header = view.log_block_header(block.block)?;
                        let meta = view.block_meta(block.block)?;
                        let removable = contract.is_some_and(|s| {
                            covered_log(&s.state, block.sequence, header.entry_count, eligible)
                        });
                        if removable
                            && !uncovered.protects_extent(
                                scope,
                                block.block,
                                meta.chunk_blocks,
                                meta.generation,
                                true,
                            )?
                        {
                            #[cfg(test)]
                            protection_measurement::record(
                                "control",
                                "proven_obsolete_extent",
                                SourceKey {
                                    incarnation_high: incarnation.high,
                                    incarnation_low: incarnation.low,
                                    region,
                                    chunk: block.block,
                                    span_blocks: meta.chunk_blocks,
                                    generation: meta.generation,
                                },
                                None,
                                0,
                            );
                            logs.push(ControlRetirementExtent {
                                key: SourceKey {
                                    incarnation_high: incarnation.high,
                                    incarnation_low: incarnation.low,
                                    region,
                                    chunk: block.block,
                                    span_blocks: meta.chunk_blocks,
                                    generation: meta.generation,
                                },
                                kind: BlockKind::Log,
                                owner: meta.owner_thread,
                            });
                        }
                    }
                    let (object_floor, undo_floor) =
                        contract.map(|c| c.state.data_floors()).unwrap_or((0, 0));
                    for (chunks, floor, kind) in [
                        (&physical.object_chunks, object_floor, BlockKind::ObjectData),
                        (
                            &physical.undo_chunks,
                            undo_floor,
                            crate::runtime::transaction::logging::IMAGE_LOG_BLOCK_KIND,
                        ),
                    ] {
                        for (&sequence, &(block, generation)) in chunks {
                            // Raw copies have no LP; all current replacements and
                            // directory sources were independently protected above.
                            let raw_copy =
                                stream == GC_COPY_STREAM && kind == BlockKind::ObjectData;
                            let permission = contract.is_some_and(|c| match c.state {
                                CapturedStreamState::Closed(_) => eligible,
                                CapturedStreamState::Abandoned(_)
                                | CapturedStreamState::SupersededPrefix(_) => true,
                                CapturedStreamState::GenesisRetained { .. } => false,
                            });
                            if (sequence < floor && permission) || raw_copy {
                                let meta = view.block_meta(block)?;
                                if uncovered.protects_extent(
                                    scope,
                                    block,
                                    meta.chunk_blocks,
                                    generation,
                                    false,
                                )? {
                                    #[cfg(test)]
                                    protection_measurement::record(
                                        "control",
                                        "blocked_uncovered_dependency",
                                        SourceKey {
                                            incarnation_high: incarnation.high,
                                            incarnation_low: incarnation.low,
                                            region,
                                            chunk: block,
                                            span_blocks: meta.chunk_blocks,
                                            generation,
                                        },
                                        None,
                                        0,
                                    );
                                    continue;
                                }
                                if SELECTED_IS_OFFSET
                                    && !normalized_topology
                                    && kind == BlockKind::ObjectData
                                    && chunk_has_live_direct_member(view, block, &live_ids)?
                                {
                                    protected.insert((scope.region, block, generation));
                                }
                                data.push(ControlRetirementExtent {
                                    key: SourceKey {
                                        incarnation_high: incarnation.high,
                                        incarnation_low: incarnation.low,
                                        region,
                                        chunk: block,
                                        span_blocks: meta.chunk_blocks,
                                        generation,
                                    },
                                    kind,
                                    owner: meta.owner_thread,
                                });
                            }
                        }
                    }
                }
                Ok(())
            })?;
        }
        let mut kept = KeptMixedChunks::default();
        if count_kept {
            for candidate in &data {
                let key = (
                    candidate.key.region,
                    candidate.key.chunk,
                    candidate.key.generation,
                );
                let Some(&live) = live_bytes.get(&key) else {
                    continue;
                };
                if candidate.kind != BlockKind::ObjectData || !protected.contains(&key) {
                    continue;
                }
                let used = reader.with_region_view(candidate.key.region, |view| {
                    let header = view.data_chunk_header(candidate.key.chunk)?;
                    let tail = u64::from(header.tail_block_delta)
                        .checked_mul(view.block_size() as u64)
                        .and_then(|n| n.checked_add(u64::from(header.tail_in_block)))
                        .context("kept chunk tail overflow")?;
                    Ok(tail.saturating_sub(core::mem::size_of_val(&header) as u64))
                })?;
                let dead = used.saturating_sub(live);
                if dead > 0 {
                    kept.chunks += 1;
                    kept.live_bytes += live;
                    kept.dead_bytes += dead;
                }
            }
        }
        // Retire all obsolete LP metadata before any body it previously named.
        logs.extend(data.into_iter().filter(|candidate| {
            let retained = protected.contains(&(
                candidate.key.region,
                candidate.key.chunk,
                candidate.key.generation,
            ));
            #[cfg(test)]
            protection_measurement::record(
                "control",
                if retained {
                    "blocked_selected_or_resident_source"
                } else {
                    "proven_obsolete_extent"
                },
                candidate.key,
                None,
                0,
            );
            !retained
        }));
        preparation.validate()?;
        Ok(ControlRetirementCursor {
            kept,
            owner: runtime.storage_execution_owner()?,
            preparation,
            selected,
            candidates: logs,
            next: 0,
            pending: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving_completion: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            normalization,
        })
    }

    pub(crate) fn retire_control_history_step(
        &mut self,
        cursor: &mut ControlRetirementCursor,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        work: usize,
    ) -> Result<ControlRetirementReport> {
        ensure!(
            Arc::ptr_eq(&cursor.owner, &runtime.storage_execution_owner()?),
            "control retirement belongs to another runtime"
        );
        cursor.preparation.validate()?;
        if cursor.pending.is_none() {
            let reader = self.gc_page_reader()?;
            let selected = ValidatedControlBundle::read_selected(&reader, 0)?
                .context("installed control disappeared during retirement")?;
            ensure!(
                selected.envelope() == cursor.selected.envelope(),
                "selected retirement authority changed"
            );
        }
        // An interrupted retirement can leave a matching mixed Active/Retired
        // extent which a general storage scan must reject. First finish ONLY
        // that exact already-authorized attempt under its retained token and
        // uninterrupted preparation exclusion; never infer a new candidate
        // from a torn inventory.
        let mut report = ControlRetirementReport::default();
        while report.work < work && cursor.next < cursor.candidates.len() {
            let candidate = cursor.candidates[cursor.next];
            let report_block = self
                .storage
                .gc_global_block(candidate.key.region, candidate.key.chunk)?;
            if cursor.pending.is_none() {
                #[cfg(feature = "transaction-gc-offset-moving")]
                let token = if let Some(topology) = &cursor.normalization {
                    runtime.try_begin_normalized_source_retirement(
                        permit,
                        topology,
                        candidate.key,
                    )?
                } else {
                    runtime
                        .source_retirement_authority(permit)?
                        .try_begin(candidate.key)?
                };
                #[cfg(not(feature = "transaction-gc-offset-moving"))]
                let token = runtime
                    .source_retirement_authority(permit)?
                    .try_begin(candidate.key)?;
                cursor.pending = token;
                if cursor.pending.is_none() {
                    #[cfg(test)]
                    protection_measurement::record(
                        "control",
                        "blocked_source_or_transition_guard",
                        candidate.key,
                        None,
                        0,
                    );
                    report.blocked = true;
                    break;
                }
            }
            // Keep the exact token on every I/O error. A retry must stabilize
            // this same extent before the exclusion can ever be released.
            let outcome = self.storage.retire_control_extent(candidate);
            #[cfg(test)]
            protection_measurement::record(
                "control",
                match &outcome {
                    Ok(true) => "backend_retired",
                    Ok(false) => "backend_refused",
                    Err(_) => "backend_error_uncertain",
                },
                candidate.key,
                None,
                0,
            );
            let retired = outcome?;
            let token = cursor.pending.take().unwrap();
            if retired {
                token.finish_committed()?;
                #[cfg(test)]
                protection_measurement::record("control", "retired", candidate.key, None, 0);
                report.retired_bytes = report
                    .retired_bytes
                    .checked_add(
                        u64::from(candidate.key.span_blocks)
                            .checked_mul(crate::runtime::vm::block_region::BLOCK_SIZE as u64)
                            .context("retirement byte count overflow")?,
                    )
                    .context("retirement byte total overflow")?;
                if candidate.kind == BlockKind::Log {
                    report.retired_log_blocks.push(report_block);
                } else {
                    report.retired_data_chunks.push(report_block);
                }
            } else {
                token.finish_rejected()?;
                report.blocked = true;
                break;
            }
            report.work += 1;
            cursor.next += 1;
        }
        report.done = cursor.next == cursor.candidates.len();
        if report.done {
            // The seal this cursor retires under was installed by this
            // runtime: it discharges every leftover reopen found.
            runtime.reopen_leftovers_discharged();
        }
        Ok(report)
    }
}
