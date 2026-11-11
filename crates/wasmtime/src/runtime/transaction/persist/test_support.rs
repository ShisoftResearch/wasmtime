//! Explicit test image construction and real publisher admission. None of these
//! helpers changes the production unbound sink or accepts persisted legacy bytes.
use super::*;
use crate::runtime::transaction::{ObjectId, TransactionRegionRuntime};

#[cfg(feature = "transaction-address-offset")]
fn direct(
    pointer: DurableDataRecordPointer,
) -> Result<crate::runtime::transaction::direct_address::PersistentDirectRef> {
    ensure!(
        pointer.durable_region_index == 0
            && (pointer.data_offset as usize) < crate::runtime::vm::block_region::BLOCK_SIZE
            && pointer.chunk_start_block <= pointer.data_block,
        "direct test record requires region-local outer record coordinates"
    );
    let offset = u64::from(pointer.data_block)
        .checked_mul(crate::runtime::vm::block_region::BLOCK_SIZE as u64)
        .and_then(|at| at.checked_add(u64::from(pointer.data_offset)))
        .context("test direct offset overflow")?;
    crate::runtime::transaction::direct_address::PersistentDirectRef::new(
        offset,
        pointer.data_block_generation,
    )
}

pub(crate) fn encode_persisted_publications_for_test(
    drafts: &[PendingPublication],
    assigned: &[DurableDataRecordPointer],
    mut resolve_existing: impl FnMut(ObjectId) -> Result<DurableDataRecordPointer>,
) -> Result<Vec<PendingPublication>> {
    #[cfg(feature = "transaction-address-offset")]
    {
        direct_graph::serialize_reserved_graph(drafts, assigned, |id| direct(resolve_existing(id)?))
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        let _ = (assigned, &mut resolve_existing);
        Ok(drafts.to_vec())
    }
}

pub(crate) fn encode_root_slots_for_test(
    slots: &[Option<(ObjectId, DurableDataRecordPointer)>],
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for slot in slots {
        ensure!(
            slot.is_none_or(|(id, _)| id.object_index < (1 << 60)),
            "test root identity exceeds namespace"
        );
        let identity = slot
            .map(|(id, _)| {
                id.object_index
                    .checked_add(1)
                    .context("test root identity overflow")
            })
            .transpose()?
            .unwrap_or(0);
        #[cfg(feature = "transaction-address-offset")]
        {
            let raw = slot
                .map(|(_, pointer)| direct(pointer))
                .transpose()?
                .map_or(0, |reference| reference.as_raw());
            bytes.extend_from_slice(&raw.to_le_bytes());
            bytes.extend_from_slice(&identity.to_le_bytes());
        }
        #[cfg(not(feature = "transaction-address-offset"))]
        bytes.extend_from_slice(&identity.to_le_bytes());
    }
    Ok(bytes)
}

/// Own the actual runtime and issued segment for the lifetime of a fixture.
/// Rebinding uses the real backend prepare/admission/allocator path each time.
#[derive(Default)]
pub(crate) struct PublicationFixture {
    runtime: TransactionRegionRuntime,
    segments: BTreeMap<u32, crate::runtime::transaction::region_runtime::DurableLogSegment>,
}
impl PublicationFixture {
    pub(crate) fn with_runtime(runtime: TransactionRegionRuntime) -> Self {
        Self {
            runtime,
            segments: BTreeMap::new(),
        }
    }
    pub(crate) fn bind(&mut self, log: &TxDurableLog, txid: u32) -> Result<Arc<BoundPublication>> {
        self.bind_stream(log, 0, txid)
    }
    /// Labels are local fixture names, never caller-minted durable stream IDs.
    /// Return/use the real issued stream from the binding for every native LP.
    pub(crate) fn bind_stream(
        &mut self,
        log: &TxDurableLog,
        label: u32,
        txid: u32,
    ) -> Result<Arc<BoundPublication>> {
        let target = log.prepare_publication_target(&self.runtime)?;
        let segment = match self.segments.get(&label) {
            Some(segment) => *segment,
            None => self.runtime.acquire_log_segment()?,
        };
        let (segment, binding) = target.bind(&self.runtime, segment, txid)?;
        self.segments.insert(label, segment);
        Ok(binding)
    }
    pub(crate) fn stream_id(&self, label: u32) -> u32 {
        self.segments
            .get(&label)
            .expect("fixture stream was not admitted")
            .stream_id()
    }
    pub(crate) fn runtime(&self) -> &TransactionRegionRuntime {
        &self.runtime
    }
}

/// Real bound frontdoor, intended for self-contained graph batches. Roots that
/// refer outside the batch must use a runtime workspace or raw fixture helper.
pub(crate) fn publish_bound_publications_for_test(
    log: &mut TxDurableLog,
    fixture: &mut PublicationFixture,
    txid: u32,
    drafts: &[PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>> {
    let binding = fixture.bind(log, txid)?;
    let mut sink = log.bound_stream_sink(&binding)?;
    let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), txid);
    let markers = publisher.publish_object_publications_before_commit_with_markers(drafts)?;
    if let Some(marker) = markers.last() {
        publisher.publish_commit_lp(*marker)?;
    }
    Ok(markers)
}

/// Resolve a genuine selected physical source; this is fixture construction,
/// not a production read-address index or a bypass around graph closure.
/// It selects the CURRENT committed target at the helper call's stable cut;
/// historical graph/version/fault fixtures must instead pass their exact map
/// to encode_persisted_publications_for_test and write those chosen records.
#[cfg(feature = "transaction-address-offset")]
fn selected_pointer(
    backend: &dyn TxDurableLogBackend,
    id: ObjectId,
) -> Result<DurableDataRecordPointer> {
    let snapshot = backend
        .recover_region_snapshot()?
        .context("test graph has no recovered source")?;
    let records = snapshot.materialize_selected_object_records(&[id.object_index])?;
    let record = records
        .first()
        .context("test graph target has no selected committed record")?;
    GcPageReader::from_mapped_regions(backend.gc_reader_regions()?)?.with_region_view(0, |view| {
        let meta = view.block_meta(record.data_block)?;
        Ok(DurableDataRecordPointer {
            chunk_start_block: meta.chunk_start,
            data_block: record.data_block,
            data_offset: record.data_offset,
            data_block_generation: meta.generation,
            durable_region_index: 0,
        })
    })
}

/// Construct parser/cleaner source bytes through real native reservations and
/// real log receipts, deliberately separate from application binding tests.
/// The caller must not use this helper to claim frontdoor admission coverage.
pub(crate) fn stage_raw_publications_for_test(
    log: &mut TxDurableLog,
    stream: u32,
    txid: u32,
    drafts: &[PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>> {
    stage_raw_backend_publications_for_test(log.storage.as_mut(), stream, txid, drafts)
}

/// A region-local raw source image, with actual native reservation coordinates.
/// It deliberately does not imply that multi-region direct frontdoor is supported.
pub(crate) fn publish_raw_region_publications_for_test<R: DurableRegionStorage>(
    region: &mut DurableRegionLog<R>,
    stream: u32,
    txid: u32,
    drafts: &[PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>> {
    let markers = stage_raw_backend_publications_for_test(region, stream, txid, drafts)?;
    if let Some(marker) = markers.last() {
        region.mark_last_log_entry_committed(stream, *marker)?;
        region.flush_log_for(marker.receipt)?;
        region.fence_for(marker.receipt)?;
    }
    Ok(markers)
}

fn stage_raw_backend_publications_for_test(
    backend: &mut dyn TxDurableLogBackend,
    stream: u32,
    txid: u32,
    drafts: &[PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>> {
    #[cfg(feature = "transaction-address-offset")]
    let (serialized, objects) = {
        let lengths = direct_graph::object_record_lengths(drafts)?;
        let batch = if lengths.is_empty() {
            None
        } else {
            Some(backend.prepare_direct_records(stream, &lengths)?)
        };
        let assigned = batch.as_ref().map_or(&[][..], |batch| batch.pointers());
        let serialized = encode_persisted_publications_for_test(drafts, assigned, |id| {
            selected_pointer(backend, id)
        })?;
        let records = serialized
            .iter()
            .filter(|draft| direct_graph::is_object(draft))
            .map(encode_data_record)
            .collect::<Result<Vec<_>>>()?;
        let pointers = if let Some(batch) = batch {
            backend.write_direct_records(batch, &records)?
        } else {
            Vec::new()
        };
        (serialized, pointers)
    };
    #[cfg(not(feature = "transaction-address-offset"))]
    let serialized = drafts.to_vec();
    #[cfg(feature = "transaction-address-offset")]
    let mut objects = objects.into_iter();
    let mut locations = Vec::new();
    for draft in &serialized {
        #[cfg(feature = "transaction-address-offset")]
        let at = if direct_graph::is_object(draft) {
            objects
                .next()
                .context("test native object reservation missing")?
        } else {
            backend.append_data_record(
                stream,
                DurableDataStream::ObjectPublication,
                &encode_data_record(draft)?,
            )?
        };
        #[cfg(not(feature = "transaction-address-offset"))]
        let at = backend.append_data_record(
            stream,
            DurableDataStream::ObjectPublication,
            &encode_data_record(draft)?,
        )?;
        locations.push(at);
    }
    backend.flush_data()?;
    backend.fence()?;
    let mut markers = Vec::new();
    for (draft, at) in drafts.iter().zip(locations) {
        let mut entry = TxLogEntry::new(
            draft.logical_id,
            draft.version,
            txid << 1,
            at.data_block,
            at.data_offset,
        );
        entry.set_role(TxLogEntryRole::TObjectPub);
        entry.set_data_block_generation(at.data_block_generation)?;
        entry.seal_crc32();
        let receipt = backend.append_log_entry(stream, entry)?;
        markers.push(PendingCommitLogEntry {
            receipt,
            logical_id: draft.logical_id,
            version: draft.version,
            chunk_start_block: at.chunk_start_block,
            data_block: at.data_block,
            data_offset: at.data_offset,
            data_block_generation: at.data_block_generation,
            durable_region_index: at.durable_region_index,
            role: TxLogEntryRole::TObjectPub,
        });
    }
    backend.flush_log()?;
    Ok(markers)
}
pub(crate) fn commit_raw_publications_for_test(
    log: &mut TxDurableLog,
    stream: u32,
    markers: &[PendingCommitLogEntry],
) -> Result<()> {
    if let Some(marker) = markers.last() {
        log.storage.mark_last_log_entry_committed(stream, *marker)?;
        log.storage.flush_log_for(marker.receipt)?;
        log.storage.fence_for(marker.receipt)?;
    }
    Ok(())
}
pub(crate) fn publish_raw_publications_for_test(
    log: &mut TxDurableLog,
    stream: u32,
    txid: u32,
    drafts: &[PendingPublication],
) -> Result<Vec<PendingCommitLogEntry>> {
    let markers = stage_raw_publications_for_test(log, stream, txid, drafts)?;
    commit_raw_publications_for_test(log, stream, &markers)?;
    Ok(markers)
}

#[cfg(test)]
mod tests;
