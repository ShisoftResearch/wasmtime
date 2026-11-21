//! Version two semantics: retain authenticated own-node values, normalize
//! application edges by logical identity, and cut ancestry only under the
//! selected quiescent normalization checkpoint.
use super::*;
use crate::runtime::transaction::persist::direct_move::{MOVE_CURRENT, MOVE_RETAINED_E};

#[derive(Debug)]
pub(crate) struct NormalizedGraph {
    pub(crate) records: Vec<Vec<u8>>,
    pub(crate) replacements: Vec<GcObjectRecordRef>,
    /// Physical source -> its own copy, including detached E-only versions.
    pub(crate) copies: BTreeMap<u64, u64>,
    /// Temporary application identity -> new current anchor. Never installed as
    /// a read-address directory; it lives only through the stopped root rewrite.
    pub(crate) current: BTreeMap<u64, u64>,
    pub(crate) semantic_digests: Vec<[u8; 32]>,
}

fn role_catalog(
    scope: GcCopyScope,
    bytes: u64,
    sources: &[DirectMoveGraphSource],
    roles: &[u32],
) -> Result<(BTreeMap<u64, u64>, BTreeMap<u64, u64>)> {
    ensure!(
        sources.len() == roles.len(),
        "normalization role count mismatch"
    );
    validate_scope(scope, bytes)?;
    let mut current = BTreeMap::new();
    let mut retained = BTreeMap::new();
    let mut physical = BTreeSet::new();
    let mut extents = BTreeMap::new();
    for (source, &role) in sources.iter().zip(roles) {
        ensure!(
            role != 0 && role & !(MOVE_CURRENT | MOVE_RETAINED_E) == 0,
            "invalid normalization role"
        );
        let own = validate_source(scope, bytes, source)?;
        let (raw, start, end) = source_allocation_location(scope, bytes, source)?;
        ensure!(
            physical.insert(raw),
            "normalization repeats a physical source"
        );
        insert_extent(&mut extents, start, end)?;
        if role & MOVE_CURRENT != 0 {
            ensure!(
                current.insert(own.header.object_id, raw).is_none(),
                "normalization repeats a current identity"
            );
        }
        if role & MOVE_RETAINED_E != 0 {
            ensure!(
                retained.insert(own.header.object_id, raw).is_none(),
                "normalization repeats an E identity"
            );
        }
    }
    Ok((current, retained))
}

/// Own-node fields, original stamp/key, and logical edge identities. Physical
/// child version and predecessor word are excluded: role/target
/// selection and the authorized zero predecessor are checked separately below.
pub(crate) fn normalization_digest(record: &[u8]) -> Result<[u8; 32]> {
    let frame = frame(record)?;
    let mut hash = Sha256::new();
    hash.update(b"wasmtime.direct-move.identity-normalization.v2\0");
    hash.update((frame.slots as u64).to_le_bytes());
    hash.update(&record[..frame.slots]);
    for slot in record[frame.slots..frame.end].chunks_exact(SLOT) {
        if let Some((_, id)) = edge(slot)? {
            hash.update([1]);
            hash.update(&slot[..4]);
            hash.update(id.to_le_bytes());
        } else {
            hash.update([0]);
            hash.update(slot);
        }
    }
    hash.update(frame.metadata.timestamp.to_le_bytes());
    hash.update(frame.metadata.publication.as_raw().to_le_bytes());
    Ok(hash.finalize().into())
}

/// The semantic digest a moving record carries, which recovery checks
/// against the copy at every reopen: [`normalization_digest`] where GC proofs
/// certify payloads (`GC_CERTIFIES_PAYLOAD`). Over in-place homes commits
/// after the move overwrite the copy's payload, so the carried digest covers
/// its frame only: the bytes before the value slots (outer and object
/// headers, the array header), the slot count, the stamp and the key. The
/// in-process check of the epoch (`validate_normalization`) still compares
/// the full digests: nothing commits during the epoch.
#[inline(always)]
pub(crate) fn certified_normalization_digest(record: &[u8]) -> Result<[u8; 32]> {
    if crate::runtime::transaction::components::derived::GC_CERTIFIES_PAYLOAD {
        return normalization_digest(record);
    }
    let frame = frame(record)?;
    let mut hash = Sha256::new();
    hash.update(b"wasmtime.direct-move.frame-normalization.v1\0");
    hash.update((frame.slots as u64).to_le_bytes());
    hash.update(&record[..frame.slots]);
    hash.update((((frame.end - frame.slots) / SLOT) as u64).to_le_bytes());
    hash.update(frame.metadata.timestamp.to_le_bytes());
    hash.update(frame.metadata.publication.as_raw().to_le_bytes());
    Ok(hash.finalize().into())
}

pub(crate) fn physical_edges(record: &[u8]) -> Result<Vec<(u64, u64)>> {
    let frame = frame(record)?;
    record[frame.slots..frame.end]
        .chunks_exact(SLOT)
        .filter_map(|slot| edge(slot).transpose())
        .collect()
}

fn target(id: u64, current: &BTreeMap<u64, u64>, retained: &BTreeMap<u64, u64>) -> Result<u64> {
    current
        .get(&id)
        .or_else(|| retained.get(&id))
        .copied()
        .context("normalization edge lacks a selected current or E target")
}

/// Cold validation of replacement topology. CURRENT anchors have unique live
/// identities. E nodes are exact selected inventory members, never inferred
/// ancestors. Every copied predecessor is detached under this checkpoint.
pub(crate) fn validate_normalized_graph(
    scope: GcCopyScope,
    bytes: u64,
    sources: &[DirectMoveGraphSource],
    roles: &[u32],
) -> Result<()> {
    let (current, retained) = role_catalog(scope, bytes, sources, roles)?;
    for (source, &role) in sources.iter().zip(roles) {
        let frame = frame(&source.record)?;
        ensure!(
            frame.metadata.predecessor == 0,
            "normalized topology has a nonzero predecessor"
        );
        for slot in source.record[frame.slots..frame.end].chunks_exact(SLOT) {
            if let Some((raw, id)) = edge(slot)? {
                ensure!(
                    raw == target(id, &current, &retained)?,
                    "normalized edge names the wrong role target"
                );
                if role & MOVE_CURRENT != 0 {
                    ensure!(
                        current.contains_key(&id),
                        "current object points to an E-only identity"
                    );
                }
                if role & MOVE_RETAINED_E != 0 {
                    ensure!(
                        retained.contains_key(&id),
                        "E edge is absent from frozen inventory"
                    );
                }
            }
        }
    }
    Ok(())
}

/// Cold validation of replacement topology over in-place homes, where commits
/// after the move overwrite the copies' payloads (`GC_CERTIFIES_PAYLOAD` is
/// false): the role catalog of [`validate_normalized_graph`] and its detached
/// predecessors, without the payload's edges, which may name objects born
/// after the move. The epoch checked those edges in process
/// (`validate_normalization`), and the carried digests cover the frames.
pub(crate) fn validate_normalized_frames(
    scope: GcCopyScope,
    bytes: u64,
    sources: &[DirectMoveGraphSource],
    roles: &[u32],
) -> Result<()> {
    role_catalog(scope, bytes, sources, roles)?;
    for source in sources {
        ensure!(
            frame(&source.record)?.metadata.predecessor == 0,
            "normalized topology has a nonzero predecessor"
        );
    }
    Ok(())
}

/// Producer comparison additionally requires the caller's authenticated source
/// set and quiescent/current/E-role proof. Routing-only bodies are not sources.
pub(crate) fn validate_normalization(
    scope: GcCopyScope,
    bytes: u64,
    old: &[DirectMoveGraphSource],
    new: &[DirectMoveGraphSource],
    roles: &[u32],
    copies: &BTreeMap<u64, u64>,
) -> Result<Vec<[u8; 32]>> {
    role_catalog(scope, bytes, old, roles)?;
    validate_normalized_graph(scope, bytes, new, roles)?;
    ensure!(
        old.len() == new.len() && copies.len() == old.len(),
        "normalization copy set changed"
    );
    let mut extents = BTreeMap::new();
    for source in old.iter().chain(new) {
        let (_, start, end) = source_allocation_location(scope, bytes, source)?;
        insert_extent(&mut extents, start, end)?;
    }
    let mut digests = Vec::new();
    for (old, new) in old.iter().zip(new) {
        let old_raw = reference_location(scope, bytes, old.reference)?.0;
        let new_raw = reference_location(scope, bytes, new.reference)?.0;
        ensure!(
            copies.get(&old_raw) == Some(&new_raw),
            "normalization copy map is not exact"
        );
        ensure!(
            (
                old.reference.object,
                old.reference.version,
                old.reference.layout,
                old.reference.len
            ) == (
                new.reference.object,
                new.reference.version,
                new.reference.layout,
                new.reference.len
            ),
            "normalization changes own identity/version/layout/length"
        );
        let digest = normalization_digest(&old.record)?;
        ensure!(
            digest == normalization_digest(&new.record)?,
            "normalization changes own scalars, edges, stamp or key"
        );
        digests.push(if crate::runtime::transaction::components::derived::GC_CERTIFIES_PAYLOAD {
            digest
        } else {
            certified_normalization_digest(&new.record)?
        });
    }
    Ok(digests)
}

pub(crate) fn normalize_graph(
    scope: GcCopyScope,
    bytes: u64,
    sources: &[DirectMoveGraphSource],
    roles: &[u32],
    destinations: &[DurableDataRecordPointer],
) -> Result<NormalizedGraph> {
    role_catalog(scope, bytes, sources, roles)?;
    ensure!(
        sources.len() == destinations.len(),
        "normalization destination count mismatch"
    );
    let mut copies = BTreeMap::new();
    let mut replacements = Vec::new();
    for (source, destination) in sources.iter().zip(destinations) {
        ensure!(
            destination.durable_region_index == scope.region,
            "foreign normalization destination"
        );
        let raw = location(
            bytes,
            destination.chunk_start_block,
            destination.data_block,
            destination.data_offset,
            destination.data_block_generation,
            source
                .reference
                .len
                .checked_add(u32::try_from(direct_chain_format::AUX_RESERVED_BYTES)?)
                .context("normalization allocation overflow")?,
        )?
        .0;
        copies.insert(reference_location(scope, bytes, source.reference)?.0, raw);
        replacements.push(GcObjectRecordRef {
            chunk: destination.chunk_start_block,
            block: destination.data_block,
            offset: destination.data_offset,
            generation: destination.data_block_generation,
            checksum: 0,
            ..source.reference
        });
    }
    let mut current = BTreeMap::new();
    let mut retained = BTreeMap::new();
    for ((replacement, &role), source) in replacements.iter().zip(roles).zip(sources) {
        let new_raw = reference_location(scope, bytes, *replacement)?.0;
        if role & MOVE_CURRENT != 0 {
            current.insert(source.reference.object, new_raw);
        }
        if role & MOVE_RETAINED_E != 0 {
            retained.insert(source.reference.object, new_raw);
        }
    }
    let mut new = Vec::new();
    for (source, replacement) in sources.iter().zip(&mut replacements) {
        let frame = frame(&source.record)?;
        let mut record = source.record.clone();
        for slot in record[frame.slots..frame.end].chunks_exact_mut(SLOT) {
            if let Some((_, id)) = edge(slot)? {
                slot[4..12].copy_from_slice(&target(id, &current, &retained)?.to_le_bytes());
            }
        }
        direct_chain_format::replace_metadata(
            &mut record,
            VersionMetadata {
                predecessor: 0,
                ..frame.metadata
            },
        )?;
        replacement.checksum = super::super::gc_record_checksum(&record);
        new.push(DirectMoveGraphSource {
            reference: *replacement,
            record,
        });
    }
    let semantic_digests = validate_normalization(scope, bytes, sources, &new, roles, &copies)?;
    Ok(NormalizedGraph {
        records: new.into_iter().map(|s| s.record).collect(),
        replacements,
        copies,
        current,
        semantic_digests,
    })
}
