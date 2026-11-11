//! Physical graph rewriting for stopped direct-reference relocation.
//!
//! All destinations have already been reserved. Nothing here accesses storage,
//! claims a source lease, publishes authority, or authorizes retirement. Sources
//! and optional unchanged children must remain authenticated and protected by
//! the caller through publication. `pinned_children` is metadata describing
//! those caller-held protections; the slice itself is NOT a pin.
//! The caller must enumerate all incoming parents and root slots and publish
//! their fixups together. Outgoing closure here cannot discover omitted parents,
//! undisclosed roots, or E readers, and does not grant moving admission.
//!
//! Keys are scope + physical offset/generation, never ObjectId. Multiple
//! versions (and multiple physical copies) of one identity remain distinct.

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

const OUTER: usize = size_of::<TxDataRecordHeader>();
const SLOT: usize = 20;
// Durable DataChunkHeader framing; its private Rust type is not exposed by vm.
const CHUNK_HEADER_BYTES: u64 = 28;

#[derive(Clone, Debug)]
pub(crate) struct DirectMoveGraphSource {
    pub(crate) reference: GcObjectRecordRef,
    /// Complete native record, including the outer 24-byte publication header.
    pub(crate) record: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct DirectMoveGraph {
    /// All vectors follow the input source order. No input bytes are mutated.
    pub(crate) records: Vec<Vec<u8>>,
    pub(crate) replacements: Vec<GcObjectRecordRef>,
    /// Includes identity entries for explicitly pinned, unchanged children.
    pub(crate) relocation: BTreeMap<u64, u64>,
    /// SHA-256 of unchanged headers/scalars and child identity AND version.
    pub(crate) semantic_digests: Vec<[u8; 32]>,
}

struct Frame {
    header: TxObjectHeader,
    slots: usize,
}

fn frame(record: &[u8]) -> Result<Frame> {
    ensure!(
        record.len() >= OUTER + size_of::<TxObjectHeader>(),
        "moving record is truncated"
    );
    let outer = TxDataRecordHeader::from_bytes(&record[..OUTER])?;
    ensure!(
        outer.role()? == GcDataRecordRole::TObjectPub
            && outer.payload_len as usize == record.len() - OUTER,
        "moving record outer framing mismatch"
    );
    let (domain, object) = unpack_object_granule_id(outer.logical_id)?;
    let header = TxObjectHeader::read_from_prefix(&record[OUTER..])?;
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
            record.len() - OUTER >= size_of::<TxArrayHeader>(),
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
    for slot in record[slots..].chunks_exact(SLOT) {
        edge(slot)?;
    }
    Ok(Frame { header, slots })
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

struct Catalog {
    nodes: BTreeMap<u64, GcObjectRecordRef>,
    extents: BTreeMap<u64, u64>,
}

impl Catalog {
    fn new(
        scope: GcCopyScope,
        region_bytes: u64,
        refs: impl IntoIterator<Item = GcObjectRecordRef>,
    ) -> Result<Self> {
        validate_scope(scope, region_bytes)?;
        let mut catalog = Self {
            nodes: BTreeMap::new(),
            extents: BTreeMap::new(),
        };
        for reference in refs {
            let (raw, start, end) = reference_location(scope, region_bytes, reference)?;
            ensure!(
                catalog.nodes.insert(raw, reference).is_none(),
                "duplicate moving physical key"
            );
            insert_extent(&mut catalog.extents, start, end)?;
        }
        Ok(catalog)
    }

    fn child(&self, raw: u64, cached_id: u64) -> Result<GcObjectRecordRef> {
        let child = *self
            .nodes
            .get(&raw)
            .context("moving graph has an unclosed physical child")?;
        ensure!(
            child.object == cached_id,
            "moving edge cached identity does not match physical child"
        );
        Ok(child)
    }
}

fn validate_source(
    scope: GcCopyScope,
    region_bytes: u64,
    source: &DirectMoveGraphSource,
) -> Result<Frame> {
    reference_location(scope, region_bytes, source.reference)?;
    ensure!(
        source.record.len() == source.reference.len as usize
            && crc32fast::hash(&source.record) == source.reference.checksum,
        "moving source length or full-record CRC mismatch"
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

fn sources_catalog(
    scope: GcCopyScope,
    region_bytes: u64,
    sources: &[DirectMoveGraphSource],
    pins: &[GcObjectRecordRef],
) -> Result<Catalog> {
    let catalog = Catalog::new(
        scope,
        region_bytes,
        sources
            .iter()
            .map(|source| source.reference)
            .chain(pins.iter().copied()),
    )?;
    for source in sources {
        let frame = validate_source(scope, region_bytes, source)?;
        for slot in source.record[frame.slots..].chunks_exact(SLOT) {
            if let Some((raw, id)) = edge(slot)? {
                catalog.child(raw, id)?;
            }
        }
    }
    Ok(catalog)
}

pub(crate) fn validate_current_graph(
    scope: GcCopyScope,
    region_bytes: u64,
    sources: &[DirectMoveGraphSource],
) -> Result<()> {
    validate_current_graph_with_pins(scope, region_bytes, sources, &[])
}

pub(crate) fn validate_current_graph_with_pins(
    scope: GcCopyScope,
    region_bytes: u64,
    sources: &[DirectMoveGraphSource],
    pinned_children: &[GcObjectRecordRef],
) -> Result<()> {
    sources_catalog(scope, region_bytes, sources, pinned_children)?;
    Ok(())
}

/// Nonrecursive digest: a persistent edge contributes its cached identity and
/// the EXACT physical child's identity/version from the supplied catalog. A
/// record-only digest cannot preserve version selection for equal ObjectIds.
/// Catalog metadata must already have been authenticated against current bytes.
pub(crate) fn semantic_digest(
    scope: GcCopyScope,
    region_bytes: u64,
    record: &[u8],
    children: &[GcObjectRecordRef],
) -> Result<[u8; 32]> {
    digest_with_catalog(
        record,
        &Catalog::new(scope, region_bytes, children.iter().copied())?,
    )
}

/// Digest multiple records against one immutable, batch-local child catalog.
/// Construction performs no validation: the first digest preserves the
/// one-shot catalog-before-record error order, including for empty batches.
pub(crate) struct SemanticDigestBatch<'a> {
    scope: GcCopyScope,
    region_bytes: u64,
    children: &'a [GcObjectRecordRef],
    catalog: Option<Catalog>,
}

impl<'a> SemanticDigestBatch<'a> {
    pub(crate) fn new(
        scope: GcCopyScope,
        region_bytes: u64,
        children: &'a [GcObjectRecordRef],
    ) -> Self {
        Self {
            scope,
            region_bytes,
            children,
            catalog: None,
        }
    }

    pub(crate) fn digest(&mut self, record: &[u8]) -> Result<[u8; 32]> {
        if self.catalog.is_none() {
            self.catalog = Some(Catalog::new(
                self.scope,
                self.region_bytes,
                self.children.iter().copied(),
            )?);
        }
        digest_with_catalog(record, self.catalog.as_ref().unwrap())
    }
}

fn digest_with_catalog(record: &[u8], catalog: &Catalog) -> Result<[u8; 32]> {
    let frame = frame(record)?;
    let mut digest = Sha256::new();
    digest.update(b"wasmtime.direct-move.semantic.v1\0");
    digest.update((frame.slots as u64).to_le_bytes());
    digest.update(&record[..frame.slots]);
    for (index, slot) in record[frame.slots..].chunks_exact(SLOT).enumerate() {
        digest.update((index as u64).to_le_bytes());
        if let Some((raw, id)) = edge(slot)? {
            let child = catalog.child(raw, id)?;
            digest.update([1]);
            digest.update(&slot[..4]);
            digest.update(&slot[12..20]);
            digest.update(child.object.to_le_bytes());
            digest.update(child.version.to_le_bytes());
        } else {
            digest.update([0]);
            digest.update(slot);
        }
    }
    Ok(digest.finalize().into())
}

/// Exact local byte equivalence, apart from required tag-9 pointer fixups. This
/// alone is not closure/provenance proof: validate_transformation checks the map
/// and both physical catalogs, including each child's identity AND version.
pub(crate) fn validate_record_rewrite(
    old: &[u8],
    new: &[u8],
    relocation: &BTreeMap<u64, u64>,
) -> Result<()> {
    let old_frame = frame(old)?;
    let new_frame = frame(new)?;
    ensure!(
        old.len() == new.len()
            && old_frame.slots == new_frame.slots
            && old[..old_frame.slots] == new[..new_frame.slots],
        "moving rewrite changed native headers"
    );
    for (old, new) in old[old_frame.slots..]
        .chunks_exact(SLOT)
        .zip(new[new_frame.slots..].chunks_exact(SLOT))
    {
        if let Some((raw, _)) = edge(old)? {
            let expected = *relocation
                .get(&raw)
                .context("moving rewrite lacks an exact physical mapping")?;
            ensure!(
                matches!(DirectRef::decode(expected)?, DirectRef::Persistent(_)),
                "moving map target is not persistent"
            );
            ensure!(
                old[..4] == new[..4]
                    && old[12..] == new[12..]
                    && u64::from_le_bytes(new[4..12].try_into().unwrap()) == expected,
                "moving rewrite changed cached identity or used the wrong physical target"
            );
        } else {
            ensure!(
                old == new,
                "moving rewrite changed a scalar or durable leaf"
            );
        }
    }
    Ok(())
}

/// Check an existing proof-worker transformation. New records may be in a
/// different order; mapping is by old/new physical word, never by ObjectId.
/// Digests are returned in OLD source order, matching transform_graph output.
pub(crate) fn validate_transformation(
    scope: GcCopyScope,
    region_bytes: u64,
    old: &[DirectMoveGraphSource],
    new: &[DirectMoveGraphSource],
    relocation: &BTreeMap<u64, u64>,
    pinned_children: &[GcObjectRecordRef],
) -> Result<Vec<[u8; 32]>> {
    ensure!(
        old.len() == new.len(),
        "moving transformation changed record count"
    );
    let old_catalog = sources_catalog(scope, region_bytes, old, pinned_children)?;
    let new_catalog = sources_catalog(scope, region_bytes, new, pinned_children)?;
    ensure!(
        relocation.len() == old_catalog.nodes.len(),
        "moving map is incomplete or has extra keys"
    );
    for pin in pinned_children {
        let raw = reference_location(scope, region_bytes, *pin)?.0;
        ensure!(
            relocation.get(&raw) == Some(&raw),
            "moving map changed an explicitly pinned child"
        );
    }
    // Reserved destinations must not overwrite any still-authoritative source
    // or caller-pinned child, even with a different allocation generation.
    let mut all_extents = old_catalog.extents.clone();
    let mut new_by_raw = BTreeMap::new();
    for source in new {
        let (raw, start, end) = reference_location(scope, region_bytes, source.reference)?;
        insert_extent(&mut all_extents, start, end)?;
        new_by_raw.insert(raw, source);
    }
    let mut used = BTreeSet::new();
    let mut digests = Vec::with_capacity(old.len());
    for source in old {
        let raw = reference_location(scope, region_bytes, source.reference)?.0;
        let target = *relocation.get(&raw).context("moving map omits a source")?;
        ensure!(
            used.insert(target),
            "moving map aliases distinct physical sources"
        );
        let destination = new_by_raw
            .get(&target)
            .context("moving map does not name a supplied replacement")?;
        let a = source.reference;
        let b = destination.reference;
        ensure!(
            a.object == b.object
                && a.version == b.version
                && a.layout == b.layout
                && a.len == b.len,
            "moving replacement changes identity, version, layout or size"
        );
        validate_record_rewrite(&source.record, &destination.record, relocation)?;
        let digest = digest_with_catalog(&source.record, &old_catalog)?;
        ensure!(
            digest == digest_with_catalog(&destination.record, &new_catalog)?,
            "moving semantic digest changed"
        );
        digests.push(digest);
    }
    ensure!(used.len() == new.len(), "moving replacement has no source");
    Ok(digests)
}

pub(crate) fn transform_graph(
    scope: GcCopyScope,
    region_bytes: u64,
    sources: &[DirectMoveGraphSource],
    destinations: &[DurableDataRecordPointer],
    pinned_children: &[GcObjectRecordRef],
) -> Result<DirectMoveGraph> {
    ensure!(
        sources.len() == destinations.len(),
        "moving destination count mismatch"
    );
    let catalog = sources_catalog(scope, region_bytes, sources, pinned_children)?;
    let mut relocation = BTreeMap::new();
    for pin in pinned_children {
        let raw = reference_location(scope, region_bytes, *pin)?.0;
        relocation.insert(raw, raw);
    }
    let mut extents = catalog.extents.clone();
    let mut replacements = Vec::with_capacity(sources.len());
    // Complete all destination assignments BEFORE inspecting/replacing edges.
    for (source, destination) in sources.iter().zip(destinations) {
        ensure!(
            destination.durable_region_index == scope.region,
            "moving destination belongs to a foreign region"
        );
        let (raw, start, end) = location(
            region_bytes,
            destination.chunk_start_block,
            destination.data_block,
            destination.data_offset,
            destination.data_block_generation,
            source.reference.len,
        )?;
        insert_extent(&mut extents, start, end)?;
        let old = reference_location(scope, region_bytes, source.reference)?.0;
        ensure!(
            relocation.insert(old, raw).is_none(),
            "duplicate moving source mapping"
        );
        replacements.push(GcObjectRecordRef {
            chunk: destination.chunk_start_block,
            block: destination.data_block,
            generation: destination.data_block_generation,
            offset: destination.data_offset,
            checksum: 0,
            ..source.reference
        });
    }
    let mut records = Vec::with_capacity(sources.len());
    for (source, replacement) in sources.iter().zip(&mut replacements) {
        let start = frame(&source.record)?.slots;
        let mut record = source.record.clone();
        for slot in record[start..].chunks_exact_mut(SLOT) {
            if let Some((old, _)) = edge(slot)? {
                let new = *relocation
                    .get(&old)
                    .context("moving graph is missing a physical child mapping")?;
                slot[4..12].copy_from_slice(&new.to_le_bytes());
            }
        }
        replacement.checksum = crc32fast::hash(&record);
        records.push(record);
    }
    let new = records
        .into_iter()
        .zip(&replacements)
        .map(|(record, reference)| DirectMoveGraphSource {
            reference: *reference,
            record,
        })
        .collect::<Vec<_>>();
    let semantic_digests = validate_transformation(
        scope,
        region_bytes,
        sources,
        &new,
        &relocation,
        pinned_children,
    )?;
    let records = new.into_iter().map(|source| source.record).collect();
    Ok(DirectMoveGraph {
        records,
        replacements,
        relocation,
        semantic_digests,
    })
}

#[cfg(test)]
mod tests {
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
            checksum: crc32fast::hash(&record),
        };
        DirectMoveGraphSource { reference, record }
    }

    fn sources_from(result: &DirectMoveGraph) -> Vec<DirectMoveGraphSource> {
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
        &record[frame(record).unwrap().slots..]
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
        source.reference.checksum = crc32fast::hash(&source.record);
    }

    #[test]
    fn semantic_digest_batch_matches_versions_aliases_and_pointer_like_scalars() {
        let v1 = source(1, 1, 7, 1, &[slot(OBJECT_VALUE_ABI_TAG_I64, 11, 0)], false);
        let v2 = source(2, 1, 7, 2, &[slot(OBJECT_VALUE_ABI_TAG_I64, 22, 0)], true);
        let parent = source(
            3,
            1,
            9,
            3,
            &[
                edge_slot(1, 1, 7),
                edge_slot(1, 1, 7),
                edge_slot(2, 1, 7),
                slot(OBJECT_VALUE_ABI_TAG_I64, raw(2, 1), 0),
            ],
            false,
        );
        let sources = [v1, v2, parent];
        let children = sources.iter().map(|s| s.reference).collect::<Vec<_>>();
        validate_current_graph(scope(), BYTES, &sources).unwrap();
        let mut batch = SemanticDigestBatch::new(scope(), BYTES, &children);
        for source in sources.iter().chain(sources.iter().rev()) {
            assert_eq!(
                batch.digest(&source.record).unwrap(),
                semantic_digest(scope(), BYTES, &source.record, &children).unwrap()
            );
        }
        // Changing only the physical child to another version of the SAME object
        // must change the digest, even after earlier requests populated the batch.
        let before = batch.digest(&sources[2].record).unwrap();
        let mut changed = sources[2].record.clone();
        let start = frame(&changed).unwrap().slots;
        changed[start + 4..start + 12].copy_from_slice(&raw(2, 1).to_le_bytes());
        let after = batch.digest(&changed).unwrap();
        assert_ne!(before, after);
        assert_eq!(
            after,
            semantic_digest(scope(), BYTES, &changed, &children).unwrap()
        );
    }

    #[test]
    fn semantic_digest_batch_preserves_record_corruption_errors_after_success() {
        let leaf = source(1, 1, 7, 1, &[slot(OBJECT_VALUE_ABI_TAG_I64, 11, 0)], false);
        let parent = source(2, 1, 9, 2, &[edge_slot(1, 1, 7)], false);
        let children = [leaf.reference, parent.reference];
        let mut batch = SemanticDigestBatch::new(scope(), BYTES, &children);
        assert_eq!(
            batch.digest(&parent.record).unwrap(),
            semantic_digest(scope(), BYTES, &parent.record, &children).unwrap()
        );
        let start = frame(&parent.record).unwrap().slots;
        let mut missing = parent.record.clone();
        missing[start + 4..start + 12].copy_from_slice(&raw(4, 1).to_le_bytes());
        let mut wrong_identity = parent.record.clone();
        wrong_identity[start + 12..start + 20].copy_from_slice(&100_u64.to_le_bytes());
        let mut legacy_tag = parent.record.clone();
        legacy_tag[start..start + 4].copy_from_slice(&OBJECT_VALUE_ABI_TAG_REF.to_le_bytes());
        for (record, expected) in [
            (Vec::new(), "moving record is truncated"),
            (missing, "moving graph has an unclosed physical child"),
            (
                wrong_identity,
                "moving edge cached identity does not match physical child",
            ),
            (legacy_tag, "legacy ID reference in moving record"),
        ] {
            let old = semantic_digest(scope(), BYTES, &record, &children).unwrap_err();
            let new = batch.digest(&record).unwrap_err();
            assert_eq!(format!("{old:#}"), format!("{new:#}"));
            assert!(format!("{new:#}").contains(expected));
        }
        assert_eq!(
            batch.digest(&leaf.record).unwrap(),
            semantic_digest(scope(), BYTES, &leaf.record, &children).unwrap()
        );
    }

    #[test]
    fn semantic_digest_batch_is_lazy_and_preserves_catalog_before_frame_errors() {
        let invalid_scope = GcCopyScope {
            incarnation_high: 0,
            incarnation_low: 0,
            region: 0,
        };
        let mut empty = SemanticDigestBatch::new(invalid_scope, 0, &[]);
        let requests: [&[u8]; 0] = [];
        let digests = requests
            .into_iter()
            .map(|record| empty.digest(record))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert!(digests.is_empty());
        let old = semantic_digest(invalid_scope, 0, &[], &[]).unwrap_err();
        let new = empty.digest(&[]).unwrap_err();
        assert_eq!(format!("{old:#}"), format!("{new:#}"));
        assert!(format!("{new:#}").contains("moving scope has no incarnation"));

        let scalar = source(1, 1, 7, 1, &[slot(OBJECT_VALUE_ABI_TAG_I64, 11, 0)], false);
        let mut no_children = SemanticDigestBatch::new(scope(), BYTES, &[]);
        assert_eq!(
            no_children.digest(&scalar.record).unwrap(),
            semantic_digest(scope(), BYTES, &scalar.record, &[]).unwrap()
        );
        let reference = scalar.reference;
        let mut foreign = reference;
        foreign.incarnation_high += 1;
        let mut outside = reference;
        outside.chunk = 32;
        outside.block = 32;
        let mut overlapping = reference;
        overlapping.offset += 8;
        overlapping.object += 1;
        for (scope, bytes, children, expected) in [
            (
                invalid_scope,
                BYTES,
                vec![reference],
                "moving scope has no incarnation",
            ),
            (
                scope(),
                BYTES - 1,
                vec![reference],
                "invalid moving region bounds",
            ),
            (
                scope(),
                BYTES,
                vec![foreign],
                "moving reference has foreign incarnation or region",
            ),
            (
                scope(),
                BYTES,
                vec![outside],
                "moving extent exceeds region bounds",
            ),
            (
                scope(),
                BYTES,
                vec![reference, reference],
                "duplicate moving physical key",
            ),
            (
                scope(),
                BYTES,
                vec![reference, overlapping],
                "moving physical extents overlap",
            ),
        ] {
            let mut batch = SemanticDigestBatch::new(scope, bytes, &children);
            // A malformed record must not mask the catalog's earlier failure.
            let old = semantic_digest(scope, bytes, &[], &children).unwrap_err();
            let new = batch.digest(&[]).unwrap_err();
            assert_eq!(format!("{old:#}"), format!("{new:#}"));
            assert!(format!("{new:#}").contains(expected));
            assert_eq!(
                format!("{new:#}"),
                format!("{:#}", batch.digest(&[]).unwrap_err())
            );
        }
    }

    #[test]
    fn cycles_aliases_and_pointer_like_scalars_rewrite_only_physical_words() {
        let a = source(
            1,
            1,
            10,
            3,
            &[
                edge_slot(2, 1, 20),
                edge_slot(2, 1, 20),
                slot(OBJECT_VALUE_ABI_TAG_I64, raw(2, 1), 0),
            ],
            false,
        );
        let b = source(
            2,
            1,
            20,
            4,
            &[edge_slot(1, 1, 10), edge_slot(2, 1, 20)],
            true,
        );
        let original = [a, b];
        let result =
            transform_graph(scope(), BYTES, &original, &[pointer(16), pointer(17)], &[]).unwrap();
        assert_eq!(low(&result.records[0], 0), raw(17, 1));
        assert_eq!(low(&result.records[0], 1), raw(17, 1));
        assert_eq!(low(&result.records[0], 2), raw(2, 1));
        assert_eq!(low(&result.records[1], 0), raw(16, 1));
        assert_eq!(low(&result.records[1], 1), raw(17, 1));
        for (index, old) in original.iter().enumerate() {
            let start = frame(&old.record).unwrap().slots;
            assert_eq!(old.record[..start], result.records[index][..start]);
            assert_eq!(
                result.replacements[index].checksum,
                crc32fast::hash(&result.records[index])
            );
            assert_ne!(result.replacements[index].checksum, old.reference.checksum);
            validate_record_rewrite(&old.record, &result.records[index], &result.relocation)
                .unwrap();
        }
        validate_current_graph(scope(), BYTES, &sources_from(&result)).unwrap();
    }

    #[test]
    fn distinct_versions_of_one_identity_are_never_merged_or_resolved_by_id() {
        let v1 = source(1, 1, 7, 1, &[slot(OBJECT_VALUE_ABI_TAG_I64, 11, 0)], false);
        let v2 = source(2, 1, 7, 2, &[slot(OBJECT_VALUE_ABI_TAG_I64, 22, 0)], false);
        let parent = source(3, 1, 9, 3, &[edge_slot(1, 1, 7), edge_slot(2, 1, 7)], false);
        let old = [v1, v2, parent];
        let result = transform_graph(
            scope(),
            BYTES,
            &old,
            &[pointer(16), pointer(17), pointer(18)],
            &[],
        )
        .unwrap();
        assert_eq!(result.replacements[0].object, result.replacements[1].object);
        assert_eq!(
            (
                result.replacements[0].version,
                result.replacements[1].version
            ),
            (1, 2)
        );
        assert_eq!(
            (low(&result.records[2], 0), low(&result.records[2], 1)),
            (raw(16, 1), raw(17, 1))
        );
        let old_refs = old
            .iter()
            .map(|source| source.reference)
            .collect::<Vec<_>>();
        let mut wrong = old[2].record.clone();
        let start = frame(&wrong).unwrap().slots;
        wrong[start + 4..start + 12].copy_from_slice(&raw(2, 1).to_le_bytes());
        assert_ne!(
            semantic_digest(scope(), BYTES, &old[2].record, &old_refs).unwrap(),
            semantic_digest(scope(), BYTES, &wrong, &old_refs).unwrap()
        );
        let mut reordered = sources_from(&result);
        reordered.reverse();
        assert_eq!(
            validate_transformation(scope(), BYTES, &old, &reordered, &result.relocation, &[])
                .unwrap(),
            result.semantic_digests
        );
    }

    #[test]
    fn unchanged_parent_identity_version_and_scalars_still_require_child_fixup() {
        let parent = source(
            1,
            1,
            5,
            44,
            &[edge_slot(2, 1, 6), slot(OBJECT_VALUE_ABI_TAG_I64, 77, 0)],
            false,
        );
        let child = source(2, 1, 6, 45, &[], false);
        let old = [parent, child];
        let result =
            transform_graph(scope(), BYTES, &old, &[pointer(16), pointer(17)], &[]).unwrap();
        assert_eq!(result.replacements[0].version, 44);
        assert_eq!(low(&result.records[0], 1), 77);
        assert!(
            validate_record_rewrite(&old[0].record, &old[0].record, &result.relocation).is_err()
        );
        assert_eq!(low(&result.records[0], 0), raw(17, 1));
    }

    #[test]
    fn incomplete_closure_has_no_implicit_identity_or_table_fallback() {
        let parent = source(1, 1, 5, 1, &[edge_slot(2, 1, 6)], false);
        assert!(transform_graph(scope(), BYTES, &[parent.clone()], &[pointer(16)], &[]).is_err());
        let child = source(2, 1, 6, 8, &[], false);
        let mismatched = source(1, 1, 5, 1, &[edge_slot(2, 1, 99)], false);
        assert!(
            transform_graph(
                scope(),
                BYTES,
                &[mismatched, child.clone()],
                &[pointer(16), pointer(17)],
                &[]
            )
            .is_err()
        );
        let result = transform_graph(
            scope(),
            BYTES,
            &[parent.clone()],
            &[pointer(16)],
            &[child.reference],
        )
        .unwrap();
        assert_eq!(result.relocation.get(&raw(2, 1)), Some(&raw(2, 1)));
        assert_eq!(low(&result.records[0], 0), raw(2, 1));
        assert_eq!(result.records[0], parent.record);
        assert_eq!(result.replacements[0].checksum, parent.reference.checksum);
        assert!(validate_current_graph(scope(), BYTES, &sources_from(&result)).is_err());
        validate_current_graph_with_pins(
            scope(),
            BYTES,
            &sources_from(&result),
            &[child.reference],
        )
        .unwrap();
        let mut map = result.relocation.clone();
        map.remove(&raw(2, 1));
        assert!(
            validate_transformation(
                scope(),
                BYTES,
                &[parent],
                &sources_from(&result),
                &map,
                &[child.reference]
            )
            .is_err()
        );
    }

    #[test]
    fn null_i31_and_durable_leaves_are_byte_exact_and_bridge_extern_is_rejected() {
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
        let source = source(1, 1, 1, 2, &values, true);
        let result =
            transform_graph(scope(), BYTES, &[source.clone()], &[pointer(16)], &[]).unwrap();
        assert_eq!(result.records[0], source.record);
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
            let invalid = self::source(1, 1, 1, 1, &[bad], false);
            assert!(transform_graph(scope(), BYTES, &[invalid], &[pointer(16)], &[]).is_err());
        }
    }

    #[test]
    fn scalar_or_cached_identity_tampering_fails_even_with_recomputed_crc() {
        let old = [
            source(
                1,
                1,
                1,
                1,
                &[edge_slot(2, 1, 2), slot(OBJECT_VALUE_ABI_TAG_I64, 7, 0)],
                false,
            ),
            source(2, 1, 2, 1, &[], false),
        ];
        let result =
            transform_graph(scope(), BYTES, &old, &[pointer(16), pointer(17)], &[]).unwrap();
        for cached in [false, true] {
            let mut new = sources_from(&result);
            let start = frame(&new[0].record).unwrap().slots;
            let at = if cached { start + 12 } else { start + SLOT + 4 };
            new[0].record[at..at + 8].copy_from_slice(&999u64.to_le_bytes());
            rechecksum(&mut new[0]);
            assert!(
                validate_transformation(scope(), BYTES, &old, &new, &result.relocation, &[])
                    .is_err()
            );
        }
    }

    #[test]
    fn wrong_version_rewrite_and_malicious_map_are_rejected() {
        let old = [
            source(1, 1, 7, 1, &[], false),
            source(2, 1, 7, 2, &[], false),
            source(3, 1, 9, 3, &[edge_slot(1, 1, 7)], false),
        ];
        let result = transform_graph(
            scope(),
            BYTES,
            &old,
            &[pointer(16), pointer(17), pointer(18)],
            &[],
        )
        .unwrap();
        let mut wrong = sources_from(&result);
        let at = frame(&wrong[2].record).unwrap().slots + 4;
        wrong[2].record[at..at + 8].copy_from_slice(&raw(17, 1).to_le_bytes());
        rechecksum(&mut wrong[2]);
        assert!(
            validate_transformation(scope(), BYTES, &old, &wrong, &result.relocation, &[]).is_err()
        );
        let mut wrong_map = result.relocation.clone();
        wrong_map.insert(raw(1, 1), raw(17, 1));
        wrong_map.insert(raw(2, 1), raw(16, 1));
        assert!(validate_transformation(scope(), BYTES, &old, &wrong, &wrong_map, &[]).is_err());
    }

    #[test]
    fn foreign_scope_duplicate_keys_and_source_metadata_mismatch_are_rejected() {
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
            assert!(transform_graph(scope(), BYTES, &[source], &[pointer(16)], &[]).is_err());
        }
        assert!(
            transform_graph(
                scope(),
                BYTES,
                &[original.clone(), original.clone()],
                &[pointer(16), pointer(17)],
                &[]
            )
            .is_err()
        );
        let mut different_generation = original.clone();
        different_generation.reference.generation += 1;
        assert!(
            transform_graph(
                scope(),
                BYTES,
                &[original, different_generation],
                &[pointer(16), pointer(17)],
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn destination_bounds_generation_and_all_overlap_classes_are_rejected() {
        let old = [
            source(1, 1, 1, 1, &[], false),
            source(2, 1, 2, 2, &[], false),
        ];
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
        ];
        for destination in bad {
            assert!(transform_graph(scope(), BYTES, &old[..1], &[destination], &[]).is_err());
        }
        assert!(transform_graph(scope(), BYTES, &old, &[pointer(16), pointer(16)], &[]).is_err());
        assert!(
            transform_graph(
                scope(),
                BYTES,
                &old,
                &[
                    pointer(16),
                    DurableDataRecordPointer {
                        data_offset: 32,
                        ..pointer(16)
                    }
                ],
                &[]
            )
            .is_err()
        );
        let adjacent = DurableDataRecordPointer {
            data_offset: 28 + old[0].reference.len,
            ..pointer(16)
        };
        transform_graph(scope(), BYTES, &old, &[pointer(16), adjacent], &[]).unwrap();
    }

    #[test]
    fn high_generation_words_still_classify_as_persistent() {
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
        let result = transform_graph(scope(), BYTES, &old, &destinations, &[]).unwrap();
        assert_eq!(low(&result.records[0], 0), raw(17, 8191));
        assert_eq!(result.relocation.get(&raw(1, 4096)), Some(&raw(16, 4096)));
    }

    #[test]
    fn header_crc_and_array_shape_tampering_are_not_semantic_moves() {
        let old = [source(
            1,
            1,
            1,
            1,
            &[slot(OBJECT_VALUE_ABI_TAG_I64, 22, 0)],
            true,
        )];
        let result = transform_graph(scope(), BYTES, &old, &[pointer(16)], &[]).unwrap();
        let mut new = sources_from(&result);
        new[0].record[OUTER + 24] ^= 1; // inner layout; keep CRC fresh to exercise framing
        rechecksum(&mut new[0]);
        assert!(
            validate_transformation(scope(), BYTES, &old, &new, &result.relocation, &[]).is_err()
        );
        let mut invalid = old[0].clone();
        invalid.record
            [OUTER + size_of::<TxObjectHeader>()..OUTER + size_of::<TxObjectHeader>() + 4]
            .copy_from_slice(&2u32.to_le_bytes());
        rechecksum(&mut invalid);
        assert!(transform_graph(scope(), BYTES, &[invalid], &[pointer(16)], &[]).is_err());
        let mut invalid = old[0].clone();
        invalid.record[OUTER + 22..OUTER + 24].fill(0);
        rechecksum(&mut invalid);
        assert!(transform_graph(scope(), BYTES, &[invalid], &[pointer(16)], &[]).is_err());
    }
}
