//! Reserve-then-serialize graph construction, not a read-address index.
//!
//! Inputs are in-memory publication drafts: tag-5 values contain ObjectId+1,
//! and root drafts contain eight-byte ObjectId+1 words. These draft encodings
//! are NEVER accepted as the durable direct format. Output object refs are
//! tag 9 (physical raw pointer, ObjectId+1); root slots are the same two words
//! without the tag. Scalar/leaf bytes and object record sizes are unchanged.
#![allow(dead_code)]

use super::{DurableDataRecordPointer, PendingPublication};
use crate::prelude::*;
use crate::runtime::transaction::direct_address::{
    DIRECT_OBJECT_RECORD_FLAG, DirectRef, PersistentDirectRef,
};
use crate::runtime::transaction::object_heap::{
    TxArrayHeader, TxObjectHeader, project_object_record,
};
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_TAG_REF, ObjectRead, ObjectValueAbi,
};
use crate::runtime::transaction::{ObjectId, ObjectKind};
use crate::runtime::vm::block_region::BLOCK_SIZE;
use crate::runtime::vm::{PackedGranuleDomain, TxDataRecordHeader, unpack_object_granule_id};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::mem::size_of;

const DIRECT_TAG: u32 = 9;
const SLOT_BYTES: usize = 20;

pub(crate) fn is_object(publication: &PendingPublication) -> bool {
    matches!(publication.kind, kind if kind == PackedGranuleDomain::TStruct as u16
        || kind == PackedGranuleDomain::TArray as u16)
}

pub(crate) fn referenced_objects(drafts: &[PendingPublication]) -> Result<BTreeSet<ObjectId>> {
    let mut objects = BTreeSet::new();
    for draft in drafts {
        if is_object(draft) {
            let (_, start) = frame(draft)?;
            for slot in draft.payload[start..].chunks_exact(SLOT_BYTES) {
                let value = ObjectValueAbi::from_parts(
                    u32::from_le_bytes(slot[..4].try_into().unwrap()),
                    u64::from_le_bytes(slot[4..12].try_into().unwrap()),
                    u64::from_le_bytes(slot[12..20].try_into().unwrap()),
                )?
                .to_object_value()?;
                if let crate::runtime::transaction::ObjectValue::Ref(Some(object)) = value {
                    objects.insert(object);
                }
            }
        } else if draft.kind == PackedGranuleDomain::TGlobal as u16
            || draft.kind == PackedGranuleDomain::TTable as u16
        {
            ensure!(draft.payload.len() % 8 == 0, "invalid root draft size");
            for word in draft.payload.chunks_exact(8) {
                if let Some(object) = identity(u64::from_le_bytes(word.try_into().unwrap()))? {
                    objects.insert(object);
                }
            }
        }
    }
    Ok(objects)
}

fn frame(publication: &PendingPublication) -> Result<(ObjectId, usize)> {
    let (domain, object_index) = unpack_object_granule_id(publication.logical_id)?;
    let header = TxObjectHeader::read_from_prefix(&publication.payload)?;
    ensure!(
        publication.kind == domain as u16
            && header.object_id == object_index
            && header.version == publication.version
            && header.type_layout_id == publication.type_layout_id
            && header.type_layout_id != 0
            && header.record_len == publication.payload.len() as u64,
        "direct graph draft header mismatch"
    );
    let array = domain == PackedGranuleDomain::TArray;
    ensure!(
        (array && header.kind == ObjectKind::Array as u16)
            || (!array && header.kind == ObjectKind::Struct as u16),
        "direct graph draft kind mismatch"
    );
    let length = if array {
        ensure!(
            publication.payload.len() >= size_of::<TxArrayHeader>(),
            "direct graph array header is truncated"
        );
        let at = size_of::<TxObjectHeader>();
        Some(u32::from_le_bytes(
            publication.payload[at..at + 4].try_into().unwrap(),
        ))
    } else {
        None
    };
    let crate::runtime::transaction::object_heap::ObjectRecordProjection::Payload {
        offset, ..
    } = project_object_record(header, length, ObjectRead::Payload)?
    else {
        unreachable!()
    };
    Ok((ObjectId { object_index }, offset))
}

/// Lengths include the outer native publication header, in object-draft order.
/// Validate identity/shape before allocating any native destinations.
pub(crate) fn object_record_lengths(drafts: &[PendingPublication]) -> Result<Vec<usize>> {
    let mut lengths = Vec::new();
    let mut ids = BTreeSet::new();
    for draft in drafts.iter().filter(|draft| is_object(draft)) {
        let (id, _) = frame(draft)?;
        ensure!(ids.insert(id), "direct graph repeats an object identity");
        let length = size_of::<TxDataRecordHeader>()
            .checked_add(draft.payload.len())
            .and_then(|length| length.checked_add(super::direct_chain_format::AUX_ALLOCATION_BYTES))
            .context("direct graph record length overflow")?;
        u32::try_from(length).context("direct graph record exceeds native length limit")?;
        lengths.push(length);
    }
    Ok(lengths)
}

fn identity(encoded: u64) -> Result<Option<ObjectId>> {
    encoded
        .checked_sub(1)
        .map(|object_index| {
            ensure!(
                object_index < (1 << 60),
                "direct graph identity exceeds namespace"
            );
            Ok(ObjectId { object_index })
        })
        .transpose()
}

/// No storage mutation occurs here. All destinations must already be reserved.
/// Outside-batch edges MUST use the explicit resolver. That caller must verify
/// cached identity against the physical header and retain source protection
/// through publication; a returned pointer is not a pin or commitment proof.
/// The temporary construction maps never participate in runtime read lookup.
pub(crate) fn serialize_reserved_graph(
    drafts: &[PendingPublication],
    reserved_objects: &[DurableDataRecordPointer],
    mut resolve_existing: impl FnMut(ObjectId) -> Result<PersistentDirectRef>,
) -> Result<Vec<PendingPublication>> {
    let lengths = object_record_lengths(drafts)?;
    ensure!(
        lengths.len() == reserved_objects.len(),
        "direct graph reservation count mismatch"
    );
    let mut destinations = BTreeMap::new();
    let mut extents = BTreeMap::new();
    for ((draft, pointer), len) in drafts
        .iter()
        .filter(|draft| is_object(draft))
        .zip(reserved_objects)
        .zip(lengths)
    {
        ensure!(
            pointer.durable_region_index == 0
                && (pointer.data_offset as usize) < BLOCK_SIZE
                && pointer.chunk_start_block <= pointer.data_block,
            "direct graph reservation is not region-local"
        );
        let offset = u64::from(pointer.data_block)
            .checked_mul(BLOCK_SIZE as u64)
            .and_then(|n| n.checked_add(u64::from(pointer.data_offset)))
            .context("direct graph offset overflow")?;
        let reference = PersistentDirectRef::new(offset, pointer.data_block_generation)?;
        let end = offset
            .checked_add(len as u64)
            .context("direct graph extent overflow")?;
        ensure!(
            end <= (1 << 51),
            "direct graph extent exceeds file address space"
        );
        if let Some((_, previous_end)) = extents.range(..=offset).next_back() {
            ensure!(*previous_end <= offset, "direct graph reservations overlap");
        }
        if let Some((next, _)) = extents.range(offset..).next() {
            ensure!(end <= *next, "direct graph reservations overlap");
        }
        extents.insert(offset, end);
        destinations.insert(frame(draft)?.0, reference);
    }
    let mut address_ids = destinations
        .iter()
        .map(|(id, reference)| (reference.file_offset(), *id))
        .collect::<BTreeMap<_, _>>();
    let mut resolve = |id: ObjectId| -> Result<PersistentDirectRef> {
        if let Some(reference) = destinations.get(&id) {
            return Ok(*reference);
        }
        let reference = resolve_existing(id)?;
        if let Some(other) = address_ids.insert(reference.file_offset(), id) {
            ensure!(
                other == id,
                "direct graph physical source has conflicting identities"
            );
        }
        destinations.insert(id, reference);
        Ok(reference)
    };
    let mut output = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let mut publication = draft.clone();
        if is_object(draft) {
            let (_, start) = frame(draft)?;
            let mut header = TxObjectHeader::read_from_prefix(&publication.payload)?;
            header.flags |= DIRECT_OBJECT_RECORD_FLAG;
            publication.payload[..size_of::<TxObjectHeader>()].copy_from_slice(&header.as_bytes());
            for slot in publication.payload[start..].chunks_exact_mut(SLOT_BYTES) {
                let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
                let low = u64::from_le_bytes(slot[4..12].try_into().unwrap());
                let high = u64::from_le_bytes(slot[12..20].try_into().unwrap());
                let id = if tag == OBJECT_VALUE_ABI_TAG_REF {
                    // Explicit draft IR only, never a persisted legacy reader.
                    ensure!(high == 0, "invalid draft identity reference");
                    identity(low)?
                } else if tag == DIRECT_TAG {
                    match DirectRef::decode_durable(low)? {
                        DirectRef::Persistent(_) => Some(
                            identity(high)?.context("direct graph edge lacks cached identity")?,
                        ),
                        DirectRef::Null | DirectRef::I31(_) => {
                            ensure!(high == 0, "direct graph leaf has cached identity");
                            continue;
                        }
                        _ => unreachable!(),
                    }
                } else {
                    ObjectValueAbi::from_parts(tag, low, high)?;
                    continue;
                };
                let raw = id
                    .map(&mut resolve)
                    .transpose()?
                    .map_or(0, |reference| reference.as_raw());
                slot[..4].copy_from_slice(&DIRECT_TAG.to_le_bytes());
                slot[4..12].copy_from_slice(&raw.to_le_bytes());
                slot[12..20].copy_from_slice(&id.map_or(0, |id| id.object_index + 1).to_le_bytes());
            }
        } else if draft.kind == PackedGranuleDomain::TGlobal as u16
            || draft.kind == PackedGranuleDomain::TTable as u16
        {
            ensure!(
                (draft.logical_id >> 60) == u64::from(draft.kind) && draft.payload.len() % 8 == 0,
                "invalid direct root draft"
            );
            ensure!(
                draft.type_layout_id == 0,
                "direct root draft has an object layout"
            );
            if draft.kind == PackedGranuleDomain::TGlobal as u16 {
                ensure!(
                    draft.payload.len() == 8,
                    "direct global root draft must contain one reference"
                );
            }
            let bytes = draft
                .payload
                .len()
                .checked_mul(2)
                .context("direct root size overflow")?;
            u32::try_from(bytes).context("direct root payload exceeds native limit")?;
            let mut roots = Vec::with_capacity(bytes);
            for encoded in draft.payload.chunks_exact(8) {
                let encoded = u64::from_le_bytes(encoded.try_into().unwrap());
                let raw = identity(encoded)?
                    .map(&mut resolve)
                    .transpose()?
                    .map_or(0, |reference| reference.as_raw());
                roots.extend_from_slice(&raw.to_le_bytes());
                roots.extend_from_slice(&encoded.to_le_bytes());
            }
            publication.payload = roots;
        }
        output.push(publication);
    }
    Ok(output)
}

/// In-place homes on offsets (design D1): the durable bytes a home is
/// overwritten with. `before` is the home's current object frame (durable
/// encoding), `draft` the new frame staged with references as object
/// identities (`ObjectTable::object_home_update`). The object and array
/// headers are the home's, unchanged; every reference slot becomes the
/// durable direct slot, its word from `resolve` (the target's home, or the
/// record this commit published for it). Scalar slots are unchanged.
pub(crate) fn durable_home_image(
    before: &[u8],
    draft: &[u8],
    mut resolve: impl FnMut(ObjectId) -> Result<u64>,
) -> Result<Vec<u8>> {
    let home = TxObjectHeader::read_from_prefix(before)?;
    let staged = TxObjectHeader::read_from_prefix(draft)?;
    ensure!(
        before.len() == draft.len()
            && home.object_id == staged.object_id
            && home.version == staged.version
            && home.kind == staged.kind
            && home.type_layout_id == staged.type_layout_id
            && home.record_len == staged.record_len
            && home.record_len == before.len() as u64,
        "offset home image does not match its home"
    );
    ensure!(
        home.flags & DIRECT_OBJECT_RECORD_FLAG != 0,
        "offset home is not a direct object record"
    );
    let length = if home.kind == ObjectKind::Array as u16 {
        let at = size_of::<TxObjectHeader>();
        ensure!(
            before.len() >= size_of::<TxArrayHeader>()
                && before[at..at + 4] == draft[at..at + 4],
            "offset home image changes the array length"
        );
        Some(u32::from_le_bytes(before[at..at + 4].try_into().unwrap()))
    } else {
        None
    };
    let crate::runtime::transaction::object_heap::ObjectRecordProjection::Payload {
        offset, ..
    } = project_object_record(home, length, ObjectRead::Payload)?
    else {
        unreachable!()
    };
    ensure!(
        offset <= before.len() && (before.len() - offset) % SLOT_BYTES == 0,
        "offset home slots are misaligned"
    );
    let mut image = draft.to_vec();
    image[..offset].copy_from_slice(&before[..offset]);
    for slot in image[offset..].chunks_exact_mut(SLOT_BYTES) {
        let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
        let low = u64::from_le_bytes(slot[4..12].try_into().unwrap());
        let high = u64::from_le_bytes(slot[12..20].try_into().unwrap());
        if tag != OBJECT_VALUE_ABI_TAG_REF {
            ensure!(tag != DIRECT_TAG, "offset home draft is already durable");
            ObjectValueAbi::from_parts(tag, low, high)?;
            continue;
        }
        ensure!(high == 0, "invalid draft identity reference");
        let id = identity(low)?;
        let raw = id.map(&mut resolve).transpose()?.unwrap_or(0);
        slot[..4].copy_from_slice(&DIRECT_TAG.to_le_bytes());
        slot[4..12].copy_from_slice(&raw.to_le_bytes());
        slot[12..20].copy_from_slice(&id.map_or(0, |id| id.object_index + 1).to_le_bytes());
    }
    Ok(image)
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::object_heap::encode_object_record_for_test;
    use crate::runtime::transaction::persist::direct_address::{
        DirectObjectValue, decode_direct_root_slot,
    };
    use crate::runtime::transaction::{ObjectPayload, ObjectValue};

    fn draft(id: u64, children: &[Option<u64>], array: bool) -> PendingPublication {
        let values = vec![ObjectValue::I64(22); children.len() + 1];
        let payload = if array {
            ObjectPayload::Array(values)
        } else {
            ObjectPayload::Struct(values)
        };
        let mut bytes = encode_object_record_for_test(id, 3, 101, &payload).unwrap();
        let start = if array {
            size_of::<TxArrayHeader>()
        } else {
            size_of::<TxObjectHeader>()
        };
        for (index, child) in children.iter().enumerate() {
            let slot = &mut bytes[start + index * SLOT_BYTES..start + (index + 1) * SLOT_BYTES];
            slot[..4].copy_from_slice(&OBJECT_VALUE_ABI_TAG_REF.to_le_bytes());
            slot[4..12].copy_from_slice(&child.map_or(0, |id| id + 1).to_le_bytes());
            slot[12..].fill(0);
        }
        PendingPublication::persistent_object(
            if array {
                PackedGranuleDomain::TArray
            } else {
                PackedGranuleDomain::TStruct
            },
            id,
            3,
            101,
            bytes,
        )
        .unwrap()
    }

    fn pointer(block: u32) -> DurableDataRecordPointer {
        DurableDataRecordPointer {
            chunk_start_block: block,
            data_block: block,
            data_offset: 28,
            data_block_generation: 1,
            durable_region_index: 0,
        }
    }

    fn reference(pointer: DurableDataRecordPointer) -> PersistentDirectRef {
        PersistentDirectRef::new(
            u64::from(pointer.data_block) * BLOCK_SIZE as u64 + u64::from(pointer.data_offset),
            pointer.data_block_generation,
        )
        .unwrap()
    }

    fn words(bytes: &[u8]) -> (u64, u64) {
        (
            u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
        )
    }

    #[test]
    fn graph_cycles_aliases_nulls_arrays_and_roots_use_reserved_destinations() {
        let a = draft(10, &[Some(20), Some(10), None], false);
        let b = draft(20, &[Some(10), Some(10)], true);
        let roots =
            PendingPublication::persistent_table_root(0, 1, [Some(10), None, Some(20)]).unwrap();
        let drafts = [a, roots, b];
        let reserved = [pointer(2), pointer(3)];
        let output = serialize_reserved_graph(&drafts, &reserved, |_| {
            panic!("closed graph consulted external resolver")
        })
        .unwrap();
        assert_eq!(
            object_record_lengths(&output).unwrap(),
            object_record_lengths(&drafts).unwrap()
        );
        for index in [0, 2] {
            let header = TxObjectHeader::read_from_prefix(&output[index].payload).unwrap();
            assert_ne!(header.flags & DIRECT_OBJECT_RECORD_FLAG, 0);
            let (_, start) = frame(&output[index]).unwrap();
            let last = output[index].payload.len() - SLOT_BYTES;
            assert_eq!(
                &output[index].payload[last..],
                &drafts[index].payload[last..]
            );
            for slot in output[index].payload[start..last].chunks_exact(SLOT_BYTES) {
                assert_eq!(
                    u32::from_le_bytes(slot[..4].try_into().unwrap()),
                    DIRECT_TAG
                );
                let (raw, cached) = words(&slot[4..]);
                if cached == 0 {
                    assert_eq!(raw, 0);
                } else {
                    let expected = if cached == 11 {
                        reserved[0]
                    } else {
                        reserved[1]
                    };
                    assert_eq!(raw, reference(expected).as_raw());
                }
            }
        }
        assert_eq!(output[1].payload.len(), 3 * 16);
        assert_eq!(
            words(&output[1].payload),
            (reference(reserved[0]).as_raw(), 11)
        );
        assert_eq!(words(&output[1].payload[16..]), (0, 0));
        assert_eq!(
            words(&output[1].payload[32..]),
            (reference(reserved[1]).as_raw(), 21)
        );
        assert_eq!(
            decode_direct_root_slot(&output[1].payload[..16]).unwrap(),
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(reference(reserved[0])),
                identity: Some(ObjectId { object_index: 10 })
            }
        );
        // Input remains the explicit draft IR, never mutated into a partial graph.
        assert_eq!(
            u32::from_le_bytes(
                drafts[0].payload[size_of::<TxObjectHeader>()..][..4]
                    .try_into()
                    .unwrap()
            ),
            OBJECT_VALUE_ABI_TAG_REF
        );
    }

    #[test]
    fn outside_graph_requires_explicit_resolver_and_aliases_are_consistent() {
        let drafts = [
            draft(10, &[Some(99), Some(99)], false),
            PendingPublication::persistent_global_root(0, 1, [Some(99)]).unwrap(),
        ];
        let before = drafts[0].payload.clone();
        assert!(
            serialize_reserved_graph(&drafts, &[pointer(2)], |_| bail!("missing closure")).is_err()
        );
        assert_eq!(drafts[0].payload, before);
        let mut calls = 0;
        let external = PersistentDirectRef::new(4, 8191).unwrap();
        let output = serialize_reserved_graph(&drafts, &[pointer(2)], |id| {
            assert_eq!(id.object_index, 99);
            calls += 1;
            Ok(external)
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(words(&output[1].payload), (external.as_raw(), 100));
    }

    #[test]
    fn invalid_reservations_and_draft_shapes_fail_without_resolution() {
        let a = draft(10, &[], false);
        let b = draft(20, &[], false);
        for reserved in [
            vec![],
            vec![pointer(2), pointer(2)],
            vec![
                DurableDataRecordPointer {
                    durable_region_index: 1,
                    ..pointer(2)
                },
                pointer(3),
            ],
            vec![
                DurableDataRecordPointer {
                    data_block_generation: 8192,
                    ..pointer(2)
                },
                pointer(3),
            ],
        ] {
            assert!(
                serialize_reserved_graph(&[a.clone(), b.clone()], &reserved, |_| panic!(
                    "invalid reservation consulted resolver"
                ))
                .is_err()
            );
        }
        assert!(object_record_lengths(&[a.clone(), a.clone()]).is_err());
        let mut malformed = a;
        malformed.payload.pop();
        assert!(object_record_lengths(&[malformed]).is_err());
    }

    #[test]
    fn strict_direct_roots_reject_old_words_and_noncanonical_metadata() {
        let ptr = PersistentDirectRef::new(4, 4096).unwrap();
        for (low, high) in [
            (ptr.as_raw(), 0u64),
            (0, 1),
            (1, 1),
            (ptr.as_raw(), (1 << 60) + 1),
            (DirectRef::Volatile(1).as_raw().unwrap(), 0),
        ] {
            let mut slot = low.to_le_bytes().to_vec();
            slot.extend_from_slice(&high.to_le_bytes());
            assert!(decode_direct_root_slot(&slot).is_err());
        }
        assert!(decode_direct_root_slot(&11u64.to_le_bytes()).is_err());
        assert_eq!(
            decode_direct_root_slot(&[0; 16]).unwrap(),
            DirectObjectValue::Reference {
                reference: DirectRef::Null,
                identity: None
            }
        );
    }

    #[test]
    fn native_publisher_reserves_cycles_and_writes_direct_roots_before_lp() {
        use crate::runtime::transaction::persist::direct_address::{
            DirectObjectReadResult, DirectSourceAdmission,
        };
        use crate::runtime::transaction::persist::{StreamPublisher, TxDurableLog};
        use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
        use crate::runtime::vm::block_region::BlockRegionBackendView;
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &dir.path().join("graph"),
            32,
            None,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap();
        let target = log.prepare_publication_target(&runtime).unwrap();
        let segment = runtime.acquire_log_segment().unwrap();
        let binding = target.bind(&runtime, segment, 1).unwrap().1;
        let drafts = [
            draft(10, &[Some(20)], false),
            draft(20, &[Some(10)], true),
            PendingPublication::persistent_global_root(0, 1, [Some(10)]).unwrap(),
        ];
        let markers = {
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), 1)
                .with_direct_chain(super::super::DirectPublicationPlan {
                    timestamp: 1,
                    ..Default::default()
                });
            let markers = publisher
                .publish_object_publications_before_commit_with_markers(&drafts)
                .unwrap();
            publisher
                .publish_commit_lp(*markers.last().unwrap())
                .unwrap();
            markers
        };
        let physical = |index: usize| {
            PersistentDirectRef::new(
                u64::from(markers[index].data_block) * BLOCK_SIZE as u64
                    + u64::from(markers[index].data_offset),
                markers[index].data_block_generation,
            )
            .unwrap()
        };
        let space = log.direct_address_space(runtime.clone()).unwrap();
        let user = runtime.begin_user_transaction_region().unwrap();
        for (index, id, child, request) in [
            (0, 10, 20, ObjectRead::StructField(0)),
            (1, 20, 10, ObjectRead::ArrayElement(0)),
        ] {
            let record = space
                .resolve_with_cached_identity(
                    physical(index),
                    ObjectId { object_index: id },
                    DirectSourceAdmission::User(&user),
                )
                .unwrap();
            assert_eq!(
                record.read(request).unwrap(),
                DirectObjectReadResult::Value(DirectObjectValue::Reference {
                    reference: DirectRef::Persistent(physical(1 - index)),
                    identity: Some(ObjectId {
                        object_index: child
                    })
                })
            );
        }
        let regions = log.storage.gc_reader_regions().unwrap();
        let view = BlockRegionBackendView::new(&regions[0]);
        let root_at = markers[2].data_block as usize * BLOCK_SIZE + markers[2].data_offset as usize;
        let outer = TxDataRecordHeader::from_bytes(
            &view.read(root_at, size_of::<TxDataRecordHeader>()).unwrap(),
        )
        .unwrap();
        assert_eq!(outer.payload_len, 16);
        let root = view
            .read(root_at + size_of::<TxDataRecordHeader>(), 16)
            .unwrap();
        assert_eq!(
            decode_direct_root_slot(&root).unwrap(),
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(physical(0)),
                identity: Some(ObjectId { object_index: 10 })
            }
        );
    }

    #[test]
    fn native_single_publication_rejects_an_incomplete_graph_without_an_lp() {
        use crate::runtime::transaction::persist::{StreamPublisher, TxDurableLog};
        use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
        let dir = tempfile::tempdir().unwrap();
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &dir.path().join("missing"),
            24,
            None,
            runtime.storage_execution_owner().unwrap(),
        )
        .unwrap();
        let target = log.prepare_publication_target(&runtime).unwrap();
        let segment = runtime.acquire_log_segment().unwrap();
        let binding = target.bind(&runtime, segment, 1).unwrap().1;
        {
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), 1)
                .with_direct_chain(super::super::DirectPublicationPlan {
                    timestamp: 1,
                    ..Default::default()
                });
            let error = publisher
                .publish_object_publication_before_commit(&draft(10, &[Some(99)], false))
                .unwrap_err();
            assert!(error.to_string().contains("validated existing object 99"));
        }
        assert!(log.log_entries_for_test(binding.stream_id()).is_empty());
    }
}
