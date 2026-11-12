//! Narrow, read-only observations of the owning Store's pre-GC chain storage.
use super::direct_address::{DirectRef, PersistentDirectRef};
use super::object_heap::{ObjectRecordProjection, TxObjectHeader, project_object_record};
use super::object_value::{OBJECT_VALUE_ABI_TAG_DIRECT_REF, ObjectRead, ObjectValueAbi};
use crate::Store;
use crate::prelude::*;
use crate::runtime::vm::block_region::BLOCK_SIZE;
use crate::runtime::vm::{PackedGranuleDomain, TxDataRecordHeader};
use alloc::collections::BTreeMap;
use core::mem::size_of;

/// Physical immutable record coordinates in the single admitted native region.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OffsetChainPhysicalRecordForTest {
    /// Region-local byte offset of the outer native frame.
    pub file_offset: u64,
    /// Actual allocation generation, including its direct-reference tag bits.
    pub raw_reference: u64,
}

/// One current, reachable object with canonical committed member authority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OffsetChainObjectForTest {
    /// Logical identity used for comparison, never address resolution.
    pub object_id: u64,
    /// Committed logical object version.
    pub version: u32,
    /// Actual selected immutable record location.
    pub physical: OffsetChainPhysicalRecordForTest,
    /// Canonical ordinary publication's stream and transaction.
    pub publication: (u32, u32),
    /// Exact application record bytes, excluding auxiliary metadata and cell.
    pub record_bytes: Vec<u8>,
    /// Raw reference words decoded from actual durable object slots.
    pub stored_references: Vec<u64>,
}

/// A selected ordinary persistent-root body, before any GC checkpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OffsetChainRootForTest {
    /// Packed persistent-global/table identity.
    pub logical_id: u64,
    /// Selected committed root version.
    pub version: u32,
    /// Actual selected root body location (the raw word is observational only).
    pub physical: OffsetChainPhysicalRecordForTest,
    /// Exact outer header and durable root payload bytes.
    pub record_bytes: Vec<u8>,
    /// Raw words decoded directly from durable 16-byte root slots.
    pub stored_references: Vec<u64>,
}

/// Owned before/after facts; this snapshot grants no mutation or admission rights.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OffsetForwardChainPublicationsForTest {
    /// Selected reachable object bodies, sorted by identity.
    pub objects: Vec<OffsetChainObjectForTest>,
    /// Selected ordinary root bodies, sorted by packed identity.
    pub roots: Vec<OffsetChainRootForTest>,
    /// Logical root identities from the same validated recovery observation.
    pub root_object_ids: Vec<u64>,
}

/// Observe a single quiescent Store through its existing execution runtime.
///
/// This never opens a path, acquires another owner, installs recovered state,
/// repairs cells, or authorizes mutation. It deliberately rejects selected GC
/// control: carried root facts do not expose ordinary publication coordinates.
pub fn offset_forward_chain_publications_for_test<T>(
    store: &mut Store<T>,
) -> Result<OffsetForwardChainPublicationsForTest> {
    let state = store.transaction_state();
    ensure!(
        state.active_transaction().is_none(),
        "chain observation requires a host boundary"
    );
    let runtime = state
        .shared_region_runtime_for_publication()
        .context("chain observation requires native shared storage")?
        .clone();
    runtime.with_gc_observation(|| {
        let reader = state.durable_log.gc_page_reader()?;
        ensure!(reader.region_count()? == 1, "chain observation requires one native region");
        let mut result = None;
        ensure!(state.durable_log.with_recovered_region_snapshot(&mut |recovered, source| {
            ensure!(recovered.selected_control().is_none(), "chain publication observation is limited to pre-GC ordinary sources");
            let source = source.context("chain observation requires mapped storage")?;
            let authority: BTreeMap<_, _> = recovered.object_metadata.direct_chain_sources()?
                .into_iter().map(|s| ((s.object, s.version), s)).collect();
            let mut objects = Vec::new();
            for object in recovered.materialize_reachable_objects()? {
                let member = authority.get(&(object.object_id, object.version))
                    .context("observed object lacks canonical committed member authority")?;
                let DirectRef::Persistent(reference) = DirectRef::decode(member.raw)? else { unreachable!() };
                ensure!(reference.file_offset() == object.data_record_offset as u64,
                    "observed object differs from selected member coordinates");
                let mut bytes = Vec::new();
                object.with_source_record_bytes(source.as_ref(), &mut |payload| { bytes.extend_from_slice(payload); Ok(()) })?;
                let header = TxObjectHeader::read_from_prefix(&bytes)?;
                let array_length = if object.kind == super::ObjectKind::Array as u16 {
                    let start = size_of::<TxObjectHeader>();
                    Some(u32::from_le_bytes(bytes.get(start..start + 4).context("observed array prefix is truncated")?.try_into().unwrap()))
                } else { None };
                let ObjectRecordProjection::Payload { offset, .. } = project_object_record(header, array_length, ObjectRead::Payload)? else { unreachable!() };
                let mut references = Vec::new();
                for slot in bytes[offset..].chunks_exact(super::PERSISTENT_OBJECT_ABI_SLOT_SIZE as usize) {
                    let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
                    let low = u64::from_le_bytes(slot[4..12].try_into().unwrap());
                    let high = u64::from_le_bytes(slot[12..20].try_into().unwrap());
                    ObjectValueAbi::from_parts(tag, low, high)?;
                    if tag == OBJECT_VALUE_ABI_TAG_DIRECT_REF { references.push(low); }
                }
                objects.push(OffsetChainObjectForTest {
                    object_id: object.object_id, version: object.version,
                    physical: OffsetChainPhysicalRecordForTest { file_offset: reference.file_offset(), raw_reference: member.raw },
                    publication: (member.publication.stream, member.publication.transaction),
                    record_bytes: bytes, stored_references: references,
                });
            }
            let mut roots = Vec::new();
            for root in &recovered.root_winners {
                let mut candidates = recovered.winners.iter().filter(|w| w.logical_id == root.logical_id && w.version == root.version);
                let selected = candidates.next().context("observed root has no ordinary physical winner")?;
                ensure!(candidates.next().is_none(), "ambiguous observed root physical winner");
                roots.push(reader.with_region_view(0, |view| {
                    let at = (selected.data_block as usize).checked_mul(BLOCK_SIZE)
                        .and_then(|n| n.checked_add(selected.data_offset as usize)).context("observed root offset overflow")?;
                    let header = TxDataRecordHeader::from_bytes(view.read(at, size_of::<TxDataRecordHeader>())?)?;
                    ensure!(header.logical_id == root.logical_id && header.version == root.version && header.role == 0
                        && matches!(header.kind, k if k == PackedGranuleDomain::TGlobal as u16 || k == PackedGranuleDomain::TTable as u16),
                        "observed root header differs from recovered authority");
                    let bytes = view.read(at, size_of::<TxDataRecordHeader>() + header.payload_len as usize)?;
                    let payload = &bytes[size_of::<TxDataRecordHeader>()..];
                    ensure!(payload.len() % 16 == 0, "observed root has invalid direct slot framing");
                    let mut references = Vec::new();
                    for slot in payload.chunks_exact(16) {
                        let raw = u64::from_le_bytes(slot[..8].try_into().unwrap());
                        let identity = u64::from_le_bytes(slot[8..].try_into().unwrap());
                        ObjectValueAbi::from_parts(OBJECT_VALUE_ABI_TAG_DIRECT_REF, raw, identity)?;
                        references.push(raw);
                    }
                    let generation = view.block_generation(selected.data_block)?;
                    Ok(OffsetChainRootForTest {
                        logical_id: root.logical_id, version: root.version,
                        physical: OffsetChainPhysicalRecordForTest { file_offset: at as u64, raw_reference: PersistentDirectRef::new(at as u64, generation)?.as_raw() },
                        record_bytes: bytes, stored_references: references,
                    })
                })?);
            }
            objects.sort_by_key(|o| o.object_id);
            roots.sort_by_key(|r| r.logical_id);
            result = Some(OffsetForwardChainPublicationsForTest { objects, roots, root_object_ids: recovered.root_object_ids.clone() });
            Ok(())
        })?, "chain observation has no native recovery snapshot");
        result.context("chain observation did not produce a snapshot")
    })
}
