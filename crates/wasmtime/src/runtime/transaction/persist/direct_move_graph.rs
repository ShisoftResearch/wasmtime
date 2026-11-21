//! Native immutable-bundle validation and geometry for quiescent moving GC.
//!
//! The caller authenticates selected current/E sources, closes application
//! admission, and protects all old aliases through the complete root rewrite.
//! Normalization preserves own-node values and logical edges, selects current
//! child targets, and detaches ancestry under the selected checkpoint authority.
//! This module neither grants copy authority nor authorizes retirement.

use super::direct_chain_format::{self, VersionMetadata};
use super::{DurableDataRecordPointer, GcCopyScope, GcObjectRecordRef};
use crate::prelude::*;
use crate::runtime::transaction::ObjectKind;
use crate::runtime::transaction::direct_address::{
    DIRECT_OBJECT_RECORD_FLAG, DirectRef, PersistentDirectRef,
};
use crate::runtime::transaction::object_heap::{
    ObjectRecordProjection, TxArrayHeader, TxObjectHeader, project_object_record,
};
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_TAG_DIRECT_REF, OBJECT_VALUE_ABI_TAG_REF, ObjectRead, ObjectValueAbi,
};
use crate::runtime::vm::block_region::{BLOCK_SIZE, GcDataRecordRole};
use crate::runtime::vm::{PackedGranuleDomain, TxDataRecordHeader, unpack_object_granule_id};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::mem::size_of;
use sha2::{Digest, Sha256};

mod normalization;
pub(crate) use normalization::{
    NormalizedGraph, certified_normalization_digest, normalization_digest, normalize_graph,
    physical_edges, validate_normalization, validate_normalized_frames, validate_normalized_graph,
};

const OUTER: usize = size_of::<TxDataRecordHeader>();
const SLOT: usize = 20;
// Durable DataChunkHeader framing; its private Rust type is not exposed by vm.
const CHUNK_HEADER_BYTES: u64 = 28;

#[derive(Clone, Debug)]
pub(crate) struct DirectMoveGraphSource {
    pub(crate) reference: GcObjectRecordRef,
    /// Immutable native bundle, including the outer header and immutable aux
    /// frame, but excluding the mutable successor cell.
    pub(crate) record: Vec<u8>,
}

struct Frame {
    header: TxObjectHeader,
    slots: usize,
    end: usize,
    metadata: VersionMetadata,
}

fn frame(record: &[u8]) -> Result<Frame> {
    ensure!(
        record.len() >= OUTER + size_of::<TxObjectHeader>(),
        "moving record is truncated"
    );
    let outer = TxDataRecordHeader::from_bytes(&record[..OUTER])?;
    ensure!(
        outer.role()? == GcDataRecordRole::TObjectPub,
        "moving record outer framing mismatch"
    );
    let (domain, object) = unpack_object_granule_id(outer.logical_id)?;
    let header = TxObjectHeader::read_from_prefix(&record[OUTER..])?;
    ensure!(
        super::gc_object_immutable_len(outer, header)? == record.len(),
        "moving immutable bundle length mismatch"
    );
    let metadata = direct_chain_format::metadata(record)?
        .context("moving native offset record lacks chain metadata")?;
    let end = OUTER
        .checked_add(outer.payload_len as usize)
        .context("moving application frame overflow")?;
    ensure!(
        outer.kind == domain as u16
            && header.object_id == object
            && header.version == outer.version
            && header.type_layout_id == outer.type_info
            && header.type_layout_id != 0
            && header.record_len == u64::from(outer.payload_len)
            && header.flags & DIRECT_OBJECT_RECORD_FLAG != 0,
        "moving record identity, version, layout, or direct format mismatch"
    );
    let array = domain == PackedGranuleDomain::TArray;
    ensure!(
        (array && header.kind == ObjectKind::Array as u16)
            || (!array
                && domain == PackedGranuleDomain::TStruct
                && header.kind == ObjectKind::Struct as u16),
        "moving record object kind mismatch"
    );
    let length = if array {
        ensure!(
            end - OUTER >= size_of::<TxArrayHeader>(),
            "moving array header is truncated"
        );
        let at = OUTER + size_of::<TxObjectHeader>();
        Some(u32::from_le_bytes(record[at..at + 4].try_into().unwrap()))
    } else {
        None
    };
    let ObjectRecordProjection::Payload { offset, .. } =
        project_object_record(header, length, ObjectRead::Payload)?
    else {
        unreachable!()
    };
    let slots = OUTER
        .checked_add(offset)
        .context("moving payload offset overflow")?;
    // Validate every slot, not just reference-bearing ones later rewritten.
    for slot in record[slots..end].chunks_exact(SLOT) {
        edge(slot)?;
    }
    Ok(Frame {
        header,
        slots,
        end,
        metadata,
    })
}

/// Returns an actual persistent edge only. Scalars and durable leaf identities
/// are validated by their own tags, never classified from pointer-like bits.
fn edge(slot: &[u8]) -> Result<Option<(u64, u64)>> {
    ensure!(slot.len() == SLOT, "invalid moving value slot size");
    let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
    let low = u64::from_le_bytes(slot[4..12].try_into().unwrap());
    let high = u64::from_le_bytes(slot[12..20].try_into().unwrap());
    ensure!(
        tag != OBJECT_VALUE_ABI_TAG_REF,
        "legacy ID reference in moving record"
    );
    if tag != OBJECT_VALUE_ABI_TAG_DIRECT_REF {
        ObjectValueAbi::from_parts(tag, low, high)?;
        return Ok(None);
    }
    match DirectRef::decode_durable(low)? {
        DirectRef::Persistent(_) => {
            let id = high
                .checked_sub(1)
                .context("moving edge is missing cached identity")?;
            ensure!(id < (1 << 60), "moving cached identity exceeds namespace");
            Ok(Some((low, id)))
        }
        DirectRef::Null | DirectRef::I31(_) => {
            ensure!(high == 0, "moving null/i31 has cached identity");
            Ok(None)
        }
        DirectRef::Volatile(_) | DirectRef::Extern(_) => unreachable!(),
    }
}

fn validate_scope(scope: GcCopyScope, region_bytes: u64) -> Result<()> {
    ensure!(
        scope.incarnation_high != 0 || scope.incarnation_low != 0,
        "moving scope has no incarnation"
    );
    ensure!(
        region_bytes != 0 && region_bytes <= (1 << 51) && region_bytes % BLOCK_SIZE as u64 == 0,
        "invalid moving region bounds"
    );
    Ok(())
}

fn location(
    region_bytes: u64,
    chunk: u32,
    block: u32,
    offset: u32,
    generation: u32,
    len: u32,
) -> Result<(u64, u64, u64)> {
    ensure!(
        chunk <= block && (offset as usize) < BLOCK_SIZE,
        "moving location is outside its chunk/block"
    );
    let start = u64::from(block)
        .checked_mul(BLOCK_SIZE as u64)
        .and_then(|n| n.checked_add(u64::from(offset)))
        .context("moving location overflow")?;
    let chunk_start = u64::from(chunk)
        .checked_mul(BLOCK_SIZE as u64)
        .and_then(|n| n.checked_add(CHUNK_HEADER_BYTES))
        .context("moving chunk header offset overflow")?;
    ensure!(
        start >= chunk_start,
        "moving location overlaps native chunk header"
    );
    let raw = PersistentDirectRef::new(start, generation)?.as_raw();
    let end = start
        .checked_add(u64::from(len))
        .context("moving extent overflow")?;
    ensure!(
        len >= (OUTER + size_of::<TxObjectHeader>()) as u32 && end <= region_bytes,
        "moving extent exceeds region bounds"
    );
    Ok((raw, start, end))
}

fn reference_location(
    scope: GcCopyScope,
    region_bytes: u64,
    reference: GcObjectRecordRef,
) -> Result<(u64, u64, u64)> {
    reference.validate()?;
    ensure!(
        GcCopyScope::of(reference) == scope,
        "moving reference has foreign incarnation or region"
    );
    location(
        region_bytes,
        reference.chunk,
        reference.block,
        reference.offset,
        reference.generation,
        reference.len,
    )
}

fn insert_extent(extents: &mut BTreeMap<u64, u64>, start: u64, end: u64) -> Result<()> {
    if let Some((_, previous_end)) = extents.range(..=start).next_back() {
        ensure!(*previous_end <= start, "moving physical extents overlap");
    }
    if let Some((next, _)) = extents.range(start..).next() {
        ensure!(end <= *next, "moving physical extents overlap");
    }
    extents.insert(start, end);
    Ok(())
}

fn validate_source(
    scope: GcCopyScope,
    region_bytes: u64,
    source: &DirectMoveGraphSource,
) -> Result<Frame> {
    reference_location(scope, region_bytes, source.reference)?;
    ensure!(
        source.record.len() == source.reference.len as usize
            && super::gc_record_checksum(&source.record) == source.reference.checksum,
        "moving source length or certified-record CRC mismatch"
    );
    let frame = frame(&source.record)?;
    ensure!(
        frame.header.object_id == source.reference.object
            && frame.header.version == source.reference.version
            && frame.header.type_layout_id == source.reference.layout,
        "moving source reference differs from its native header"
    );
    Ok(frame)
}

fn source_allocation_location(
    scope: GcCopyScope,
    region_bytes: u64,
    source: &DirectMoveGraphSource,
) -> Result<(u64, u64, u64)> {
    let (raw, start, end) = reference_location(scope, region_bytes, source.reference)?;
    let cell = u64::try_from(
        super::direct_chain_format::AUX_ALLOCATION_BYTES
            - super::direct_chain_format::AUX_IMMUTABLE_BYTES,
    )?;
    let end = end
        .checked_add(cell)
        .context("moving allocation end overflow")?;
    ensure!(
        end <= region_bytes,
        "moving allocation exceeds region bounds"
    );
    Ok((raw, start, end))
}

#[cfg(test)]
mod tests {
    use super::super::direct_move::{MOVE_CURRENT, MOVE_RETAINED_E};
    use super::*;
    use crate::runtime::transaction::object_heap::encode_object_record;
    use crate::runtime::transaction::object_value::{
        OBJECT_VALUE_ABI_TAG_EXTERNREF, OBJECT_VALUE_ABI_TAG_FUNCREF, OBJECT_VALUE_ABI_TAG_I31,
        OBJECT_VALUE_ABI_TAG_I64,
    };
    use crate::runtime::transaction::{ObjectPayload, ObjectValue};
    use crate::runtime::vm::pack_object_granule_id;

    const BYTES: u64 = 32 * BLOCK_SIZE as u64;

    fn scope() -> GcCopyScope {
        GcCopyScope {
            incarnation_high: 11,
            incarnation_low: 22,
            region: 0,
        }
    }

    fn raw(block: u32, generation: u32) -> u64 {
        PersistentDirectRef::new(u64::from(block) * BLOCK_SIZE as u64 + 28, generation)
            .unwrap()
            .as_raw()
    }

    fn slot(tag: u32, low: u64, high: u64) -> [u8; SLOT] {
        let mut bytes = [0; SLOT];
        bytes[..4].copy_from_slice(&tag.to_le_bytes());
        bytes[4..12].copy_from_slice(&low.to_le_bytes());
        bytes[12..].copy_from_slice(&high.to_le_bytes());
        bytes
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

    fn source(
        block: u32,
        generation: u32,
        id: u64,
        version: u32,
        values: &[[u8; SLOT]],
        array: bool,
    ) -> DirectMoveGraphSource {
        let kind = if array {
            ObjectKind::Array
        } else {
            ObjectKind::Struct
        };
        let payload = if array {
            ObjectPayload::Array(vec![ObjectValue::I64(0); values.len()])
        } else {
            ObjectPayload::Struct(vec![ObjectValue::I64(0); values.len()])
        };
        let mut inner = encode_object_record(id, version, kind as u16, 101, &payload).unwrap();
        inner[22..24].copy_from_slice(&DIRECT_OBJECT_RECORD_FLAG.to_le_bytes());
        let start = if array {
            size_of::<TxArrayHeader>()
        } else {
            size_of::<TxObjectHeader>()
        };
        for (destination, value) in inner[start..].chunks_exact_mut(SLOT).zip(values) {
            destination.copy_from_slice(value);
        }
        let domain = if array {
            PackedGranuleDomain::TArray
        } else {
            PackedGranuleDomain::TStruct
        };
        let outer = TxDataRecordHeader {
            logical_id: pack_object_granule_id(domain, id).unwrap(),
            version,
            kind: domain as u16,
            role: 0,
            payload_len: inner.len() as u32,
            type_info: 101,
        };
        let mut record = outer.as_bytes().to_vec();
        record.extend_from_slice(&inner);
        let mut record = direct_chain_format::encode_version_record(
            record,
            VersionMetadata {
                predecessor: 0,
                timestamp: u64::from(version) + 100,
                publication: crate::runtime::transaction::direct_chain::DirectPublicationKey {
                    stream: 7,
                    transaction: version,
                },
            },
        )
        .unwrap();
        record.truncate(record.len() - direct_chain_format::AUX_RESERVED_BYTES);
        let reference = GcObjectRecordRef {
            incarnation_high: scope().incarnation_high,
            incarnation_low: scope().incarnation_low,
            region: scope().region,
            chunk: block,
            block,
            generation,
            offset: 28,
            len: record.len() as u32,
            object: id,
            version,
            layout: 101,
            checksum: super::super::gc_record_checksum(&record),
        };
        DirectMoveGraphSource { reference, record }
    }

    fn sources_from(result: &NormalizedGraph) -> Vec<DirectMoveGraphSource> {
        result
            .records
            .iter()
            .zip(&result.replacements)
            .map(|(record, reference)| DirectMoveGraphSource {
                reference: *reference,
                record: record.clone(),
            })
            .collect()
    }

    fn slots(record: &[u8]) -> &[u8] {
        let frame = frame(record).unwrap();
        &record[frame.slots..frame.end]
    }

    fn low(record: &[u8], index: usize) -> u64 {
        u64::from_le_bytes(
            slots(record)[index * SLOT + 4..index * SLOT + 12]
                .try_into()
                .unwrap(),
        )
    }

    fn edge_slot(block: u32, generation: u32, id: u64) -> [u8; SLOT] {
        slot(
            OBJECT_VALUE_ABI_TAG_DIRECT_REF,
            raw(block, generation),
            id + 1,
        )
    }

    fn rechecksum(source: &mut DirectMoveGraphSource) {
        source.reference.checksum = super::super::gc_record_checksum(&source.record);
    }

    fn metadata(source: &mut DirectMoveGraphSource, change: impl FnOnce(&mut VersionMetadata)) {
        let mut value = frame(&source.record).unwrap().metadata;
        change(&mut value);
        direct_chain_format::replace_metadata(&mut source.record, value).unwrap();
        rechecksum(source);
    }

    #[test]
    fn selected_current_and_e_versions_preserve_values_and_normalize_old_aliases() {
        let e = source(1, 1, 7, 1, &[slot(OBJECT_VALUE_ABI_TAG_I64, 10, 0)], false);
        let mut current = source(3, 1, 7, 3, &[slot(OBJECT_VALUE_ABI_TAG_I64, 30, 0)], false);
        // V2 is routing ancestry with no copy authority; it is not an input.
        metadata(&mut current, |m| m.predecessor = raw(2, 1));
        let parent = source(4, 1, 9, 1, &[edge_slot(1, 1, 7)], false);
        let old = [e, current, parent];
        let roles = [
            MOVE_RETAINED_E,
            MOVE_CURRENT,
            MOVE_CURRENT | MOVE_RETAINED_E,
        ];
        let graph = normalize_graph(
            scope(),
            BYTES,
            &old,
            &roles,
            &[pointer(16), pointer(17), pointer(18)],
        )
        .unwrap();
        assert_eq!(graph.current.get(&7), Some(&raw(17, 1)));
        assert!(!graph.copies.contains_key(&raw(2, 1)));
        assert_eq!(low(&graph.records[2], 0), raw(17, 1));
        assert_eq!(low(&graph.records[0], 0), 10);
        assert_eq!(low(&graph.records[1], 0), 30);
        assert_eq!(graph.replacements[0].version, 1);
        assert_eq!(graph.replacements[1].version, 3);
        for (index, original) in old.iter().enumerate() {
            let before = frame(&original.record).unwrap();
            let after = frame(&graph.records[index]).unwrap();
            assert_eq!(
                after.metadata,
                VersionMetadata {
                    predecessor: 0,
                    ..before.metadata
                }
            );
            assert_eq!(before.end, after.end);
            assert_eq!(before.header.record_len, after.header.record_len);
            assert_eq!(
                after.end + direct_chain_format::AUX_IMMUTABLE_BYTES,
                graph.records[index].len()
            );
            assert_eq!(
                normalization_digest(&original.record).unwrap(),
                normalization_digest(&graph.records[index]).unwrap()
            );
            assert_eq!(
                certified_normalization_digest(&graph.records[index]).unwrap(),
                graph.semantic_digests[index]
            );
            let mut allocation =
                direct_chain_format::allocation_from_immutable(&graph.records[index]).unwrap();
            let len = graph.records[index].len();
            assert_eq!(
                &allocation[len..],
                &[0; direct_chain_format::AUX_RESERVED_BYTES]
            );
            let replacement = graph.replacements[index];
            let start = replacement.block as usize * BLOCK_SIZE + replacement.offset as usize;
            let aux_base = start + len - direct_chain_format::AUX_IMMUTABLE_BYTES;
            let cell = direct_chain_format::forward_cell_offset(aux_base).unwrap() - start;
            allocation[cell..cell + size_of::<u64>()].copy_from_slice(&raw(20, 1).to_le_bytes());
            assert_eq!(
                super::super::gc_record_checksum(&allocation[..len]),
                graph.replacements[index].checksum
            );
        }
        validate_normalized_graph(scope(), BYTES, &sources_from(&graph), &roles).unwrap();
    }

    #[test]
    fn e_only_edges_use_retained_targets_but_current_edges_require_current_authority() {
        let old = [
            source(1, 1, 7, 1, &[], false),
            source(2, 1, 9, 2, &[edge_slot(1, 1, 7)], false),
        ];
        let graph = normalize_graph(
            scope(),
            BYTES,
            &old,
            &[MOVE_RETAINED_E; 2],
            &[pointer(16), pointer(17)],
        )
        .unwrap();
        assert!(graph.current.is_empty());
        assert_eq!(low(&graph.records[1], 0), raw(16, 1));
        assert!(
            normalize_graph(
                scope(),
                BYTES,
                &old,
                &[MOVE_RETAINED_E, MOVE_CURRENT],
                &[pointer(16), pointer(17)]
            )
            .is_err()
        );
        assert!(
            normalize_graph(
                scope(),
                BYTES,
                &old,
                &[MOVE_CURRENT, MOVE_RETAINED_E],
                &[pointer(16), pointer(17)]
            )
            .is_err()
        );
        let parent = source(2, 1, 9, 2, &[edge_slot(3, 1, 99)], false);
        assert!(
            normalize_graph(
                scope(),
                BYTES,
                &[old[0].clone(), parent],
                &[MOVE_CURRENT; 2],
                &[pointer(16), pointer(17)]
            )
            .is_err()
        );
    }

    #[test]
    fn cycles_self_edges_aliases_and_pointer_like_scalars_survive_normalization() {
        let old = [
            source(
                1,
                1,
                1,
                1,
                &[
                    edge_slot(1, 1, 1),
                    edge_slot(2, 1, 2),
                    edge_slot(2, 1, 2),
                    slot(OBJECT_VALUE_ABI_TAG_I64, raw(2, 1), 0),
                ],
                false,
            ),
            source(2, 1, 2, 2, &[edge_slot(1, 1, 1)], true),
        ];
        let graph = normalize_graph(
            scope(),
            BYTES,
            &old,
            &[MOVE_CURRENT; 2],
            &[pointer(16), pointer(17)],
        )
        .unwrap();
        assert_eq!(low(&graph.records[0], 0), raw(16, 1));
        assert_eq!(low(&graph.records[0], 1), raw(17, 1));
        assert_eq!(low(&graph.records[0], 2), raw(17, 1));
        assert_eq!(low(&graph.records[0], 3), raw(2, 1));
        assert_eq!(low(&graph.records[1], 0), raw(16, 1));
    }

    #[test]
    fn mutations_fail_even_with_fresh_bundle_crc() {
        let old = [
            source(
                1,
                1,
                1,
                1,
                &[edge_slot(2, 1, 2), slot(OBJECT_VALUE_ABI_TAG_I64, 77, 0)],
                false,
            ),
            source(2, 1, 2, 2, &[], false),
        ];
        let roles = [MOVE_CURRENT; 2];
        let graph =
            normalize_graph(scope(), BYTES, &old, &roles, &[pointer(16), pointer(17)]).unwrap();
        for fault in 0..7 {
            let mut new = sources_from(&graph);
            let at = frame(&new[0].record).unwrap().slots;
            match fault {
                0 => new[0].record[at + SLOT + 4] ^= 1,
                1 => new[0].record[at + 12..at + 20].copy_from_slice(&100u64.to_le_bytes()),
                2 => new[0].record[at + 4..at + 12].copy_from_slice(&raw(16, 1).to_le_bytes()),
                3 => metadata(&mut new[0], |m| m.predecessor = raw(17, 1)),
                4 => metadata(&mut new[0], |m| m.timestamp += 1),
                5 => metadata(&mut new[0], |m| m.publication.transaction += 1),
                _ => new[0].record[OUTER + 24] ^= 1,
            }
            rechecksum(&mut new[0]);
            assert!(
                validate_normalization(scope(), BYTES, &old, &new, &roles, &graph.copies).is_err()
            );
        }
        let mut wrong_map = graph.copies.clone();
        wrong_map.insert(raw(1, 1), raw(17, 1));
        assert!(
            validate_normalization(
                scope(),
                BYTES,
                &old,
                &sources_from(&graph),
                &roles,
                &wrong_map
            )
            .is_err()
        );
    }

    #[test]
    fn source_scope_metadata_and_duplicate_roles_are_rejected() {
        let original = source(1, 1, 5, 3, &[], false);
        for fault in 0..7 {
            let mut source = original.clone();
            match fault {
                0 => source.reference.incarnation_low ^= 1,
                1 => source.reference.region += 1,
                2 => source.reference.object += 1,
                3 => source.reference.version += 1,
                4 => source.reference.layout += 1,
                5 => source.reference.checksum ^= 1,
                _ => source.reference.len += 4,
            }
            assert!(
                normalize_graph(scope(), BYTES, &[source], &[MOVE_CURRENT], &[pointer(16)])
                    .is_err()
            );
        }
        let other = source(2, 1, 5, 1, &[], false);
        for role in [MOVE_CURRENT, MOVE_RETAINED_E] {
            assert!(
                normalize_graph(
                    scope(),
                    BYTES,
                    &[original.clone(), other.clone()],
                    &[role; 2],
                    &[pointer(16), pointer(17)]
                )
                .is_err()
            );
        }
        assert!(
            normalize_graph(
                scope(),
                BYTES,
                &[original.clone(), original.clone()],
                &[MOVE_CURRENT, MOVE_RETAINED_E],
                &[pointer(16), pointer(17)]
            )
            .is_err()
        );
        for role in [0, 4] {
            assert!(
                normalize_graph(scope(), BYTES, &[original.clone()], &[role], &[pointer(16)])
                    .is_err()
            );
        }
    }

    #[test]
    fn generation_bounds_and_allocation_overlap_include_mutable_cells() {
        let old = [
            source(1, 4096, 1, 1, &[edge_slot(2, 8191, 2)], false),
            source(2, 8191, 2, 2, &[], false),
        ];
        let destinations = [
            DurableDataRecordPointer {
                data_block_generation: 4096,
                ..pointer(16)
            },
            DurableDataRecordPointer {
                data_block_generation: 8191,
                ..pointer(17)
            },
        ];
        let graph =
            normalize_graph(scope(), BYTES, &old, &[MOVE_CURRENT; 2], &destinations).unwrap();
        assert_eq!(low(&graph.records[0], 0), raw(17, 8191));
        let bad = [
            DurableDataRecordPointer {
                durable_region_index: 1,
                ..pointer(16)
            },
            DurableDataRecordPointer {
                data_block_generation: 8192,
                ..pointer(16)
            },
            DurableDataRecordPointer {
                data_offset: 30,
                ..pointer(16)
            },
            DurableDataRecordPointer {
                data_offset: BLOCK_SIZE as u32,
                ..pointer(16)
            },
            DurableDataRecordPointer {
                data_offset: 0,
                ..pointer(16)
            },
            DurableDataRecordPointer {
                chunk_start_block: 17,
                ..pointer(16)
            },
            pointer(32),
            DurableDataRecordPointer {
                data_offset: BLOCK_SIZE as u32 - 4,
                ..pointer(31)
            },
            pointer(1),
            DurableDataRecordPointer {
                data_offset: 28 + old[0].reference.len,
                ..pointer(1)
            },
        ];
        for destination in bad {
            assert!(
                normalize_graph(scope(), BYTES, &old[..1], &[MOVE_CURRENT], &[destination])
                    .is_err()
            );
        }
        for offset in [28, 32, 28 + old[0].reference.len] {
            assert!(
                normalize_graph(
                    scope(),
                    BYTES,
                    &old,
                    &[MOVE_CURRENT; 2],
                    &[
                        pointer(16),
                        DurableDataRecordPointer {
                            data_offset: offset,
                            ..pointer(16)
                        }
                    ]
                )
                .is_err()
            );
        }
        let adjacent = DurableDataRecordPointer {
            data_offset: 28
                + old[0].reference.len
                + (super::super::direct_chain_format::AUX_ALLOCATION_BYTES
                    - super::super::direct_chain_format::AUX_IMMUTABLE_BYTES)
                    as u32,
            ..pointer(16)
        };
        normalize_graph(
            scope(),
            BYTES,
            &old,
            &[MOVE_CURRENT; 2],
            &[pointer(16), adjacent],
        )
        .unwrap();
    }

    #[test]
    fn durable_leaves_are_exact_and_invalid_tags_array_shapes_and_no_chain_fail() {
        let values = [
            slot(OBJECT_VALUE_ABI_TAG_DIRECT_REF, 0, 0),
            slot(
                OBJECT_VALUE_ABI_TAG_DIRECT_REF,
                DirectRef::I31(-1).as_raw().unwrap(),
                0,
            ),
            slot(OBJECT_VALUE_ABI_TAG_I31, 0x7fff_ffff, 0),
            slot(OBJECT_VALUE_ABI_TAG_FUNCREF, 0, 101u64 << 32),
            slot(OBJECT_VALUE_ABI_TAG_EXTERNREF, 0, 101u64 << 32),
        ];
        let original = source(1, 1, 1, 1, &values, true);
        let graph = normalize_graph(
            scope(),
            BYTES,
            &[original.clone()],
            &[MOVE_CURRENT],
            &[pointer(16)],
        )
        .unwrap();
        assert_eq!(graph.records[0], original.record);
        for bad in [
            slot(OBJECT_VALUE_ABI_TAG_DIRECT_REF, 0, 1),
            slot(OBJECT_VALUE_ABI_TAG_DIRECT_REF, 1, 1),
            slot(
                OBJECT_VALUE_ABI_TAG_DIRECT_REF,
                DirectRef::Extern(2).as_raw().unwrap(),
                0,
            ),
            slot(
                OBJECT_VALUE_ABI_TAG_DIRECT_REF,
                DirectRef::Volatile(2).as_raw().unwrap(),
                0,
            ),
            slot(OBJECT_VALUE_ABI_TAG_EXTERNREF, 0, 0),
            slot(OBJECT_VALUE_ABI_TAG_REF, 0, 0),
        ] {
            assert!(
                normalize_graph(
                    scope(),
                    BYTES,
                    &[source(1, 1, 1, 1, &[bad], false)],
                    &[MOVE_CURRENT],
                    &[pointer(16)]
                )
                .is_err()
            );
        }
        let mut invalid = original.clone();
        invalid.record
            [OUTER + size_of::<TxObjectHeader>()..OUTER + size_of::<TxObjectHeader>() + 4]
            .copy_from_slice(&99u32.to_le_bytes());
        rechecksum(&mut invalid);
        assert!(
            normalize_graph(scope(), BYTES, &[invalid], &[MOVE_CURRENT], &[pointer(16)]).is_err()
        );
        let mut invalid = original;
        let end = frame(&invalid.record).unwrap().end;
        invalid.record.truncate(end);
        invalid.record[OUTER + 22..OUTER + 24]
            .copy_from_slice(&DIRECT_OBJECT_RECORD_FLAG.to_le_bytes());
        invalid.reference.len = invalid.record.len() as u32;
        rechecksum(&mut invalid);
        assert!(
            normalize_graph(scope(), BYTES, &[invalid], &[MOVE_CURRENT], &[pointer(16)]).is_err()
        );
    }
}
