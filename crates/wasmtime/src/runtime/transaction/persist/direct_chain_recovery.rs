//! Read-only physical inventory and forwarding-cache rebuild preparation.
//!
//! The caller holds exclusive recovery admission and stable mapped sources.
//! No saved forward cell is loaded. Only canonical committed-member evidence
//! can produce a committed outcome; complete unsealed application bodies remain
//! aborted traversal members. This module neither mutates storage nor admits
//! execution. Apply the complete owned plan after leaving recovery callbacks.
#![allow(dead_code)]

use super::direct_chain_format::{self, VersionMetadata};
use super::{GcObjectRecordRef, GcObjectValidation, GcPageReader, MAX_GC_COPY_INCREMENT};
use crate::prelude::*;
use crate::runtime::transaction::commit_record::CommitRecord;
use crate::runtime::transaction::direct_address::{
    DIRECT_OBJECT_RECORD_FLAG, DirectRef, PersistentDirectRef,
};
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::object_heap::TxObjectHeader;
use crate::runtime::vm::block_region::{
    BLOCK_SIZE, BlockRegionBackendView, GcBlockKind, StreamReplayKind, is_application_log_stream,
};
use crate::runtime::vm::{
    RecoveredRegion, StorageIncarnation, TxDataRecordHeader, unpack_object_granule_id,
};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use core::mem::{size_of, size_of_val};

const OUTER: usize = size_of::<TxDataRecordHeader>();

/// Produced only by the canonical ObjectCandidate join, never by a body scan.
#[derive(Debug)]
pub(crate) struct CommittedDirectChainSource {
    pub(crate) incarnation: StorageIncarnation,
    pub(crate) raw: u64,
    pub(crate) object: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) publication: DirectPublicationKey,
    pub(crate) validation: Option<GcObjectRecordRef>,
    pub(crate) superseded: Vec<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct RecoveredDirectChainVersion {
    pub(crate) raw: u64,
    pub(crate) object: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) layout: u32,
    pub(crate) metadata: VersionMetadata,
    /// Detached E sources are authenticated history, not application anchors.
    pub(crate) current_chain: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct DirectChainForwardWrite {
    pub(crate) raw: u64,
    pub(crate) cell_offset: u64,
    /// Zero clears a terminal (or unselected) cache cell.
    pub(crate) successor: u64,
}

#[derive(Debug)]
pub(crate) struct RecoveredDirectChainPublication {
    pub(crate) key: DirectPublicationKey,
    pub(crate) outcome: Arc<CommitRecord>,
    pub(crate) members: Vec<u64>,
}

#[derive(Debug)]
pub(crate) struct PreparedDirectChainRecovery {
    pub(crate) incarnation: StorageIncarnation,
    pub(crate) versions: Vec<RecoveredDirectChainVersion>,
    pub(crate) forward_writes: Vec<DirectChainForwardWrite>,
    pub(crate) publications: Vec<RecoveredDirectChainPublication>,
    /// Observed retained-body floor for the parent's recovery clock policy.
    /// This does not select between restoring a certified retired-history floor
    /// and an independently approved quiescent floor rebase.
    pub(crate) timestamp_floor: u64,
    /// Orphan births rule B dropped from the topology (a report counter).
    pub(crate) orphan_births: u64,
}

struct Scanned {
    version: RecoveredDirectChainVersion,
    cell_offset: u64,
    stream: u32,
}

/// Prepare all effects atomically in RAM; error returns no applicable plan.
pub(crate) fn plan(
    recovered: &RecoveredRegion,
    reader: &GcPageReader,
) -> Result<PreparedDirectChainRecovery> {
    ensure!(
        reader.region_count()? == 1,
        "chain recovery requires exactly one native region"
    );
    let authority = recovered.object_metadata.direct_chain_sources()?;
    reader.with_region_view(0, |view| prepare(recovered, view, authority))
}

fn prepare(
    recovered: &RecoveredRegion,
    view: &BlockRegionBackendView<'_>,
    authority: Vec<CommittedDirectChainSource>,
) -> Result<PreparedDirectChainRecovery> {
    // Bind even an empty committed inventory to the actual recovered backing.
    // Equal object words, generations, and copied incarnation headers in a
    // different file do not authorize pairing that file with this snapshot.
    let recovered_source = recovered
        .mapped_region_source()
        .context("chain recovery snapshot has no mapped source")?;
    let reader_source = view
        .mapped_region_source()
        .context("chain recovery reader has no mapped source")?;
    let expected = recovered_source
        .storage_coordination_key_for_range(0, view.bytes_len())?
        .context("chain recovery snapshot lacks a native region-local backing")?;
    let actual = reader_source
        .storage_coordination_key_for_range(0, view.bytes_len())?
        .context("chain recovery reader lacks a native region-local backing")?;
    ensure!(
        expected == actual && actual.1 == 0,
        "chain recovery snapshot/reader backing mismatch"
    );
    let incarnation = view.storage_incarnation()?;
    let scanned = inventory(view)?;
    finish(recovered, view, incarnation, scanned, authority)
}

fn inventory(view: &BlockRegionBackendView<'_>) -> Result<BTreeMap<u64, Scanned>> {
    ensure!(
        view.block_size() == BLOCK_SIZE,
        "unsupported chain recovery block size"
    );
    let mut result = BTreeMap::new();
    let mut block = 0usize;
    while block < view.num_blocks() {
        let meta = view.block_meta(u32::try_from(block)?)?;
        if !meta.is_active_or_sealed()? || meta.kind()? != GcBlockKind::ObjectData {
            block += 1;
            continue;
        }
        ensure!(
            meta.chunk_start as usize == block && meta.chunk_blocks > 0,
            "chain scan encountered an invalid object extent head"
        );
        let end_block = block
            .checked_add(meta.chunk_blocks as usize)
            .context("chain extent overflow")?;
        ensure!(
            end_block <= view.num_blocks(),
            "chain extent exceeds mapped region"
        );
        for span in block..end_block {
            let observed = view.block_meta(u32::try_from(span)?)?;
            ensure!(
                observed.is_active_or_sealed()?
                    && observed.kind()? == GcBlockKind::ObjectData
                    && observed.chunk_start == meta.chunk_start
                    && observed.chunk_blocks == meta.chunk_blocks
                    && observed.generation == meta.generation,
                "chain extent has inconsistent generation or allocation"
            );
        }
        let header = view
            .valid_data_chunk_header(meta.chunk_start)?
            .context("chain object extent has no valid data header")?;
        let header_len = size_of_val(&header);
        ensure!(
            header.chunk_blocks == meta.chunk_blocks
                && (header.tail_in_block as usize) < BLOCK_SIZE,
            "chain chunk header geometry mismatch"
        );
        let base = block
            .checked_mul(BLOCK_SIZE)
            .context("chain chunk base overflow")?;
        let tail = (header.tail_block_delta as usize)
            .checked_mul(BLOCK_SIZE)
            .and_then(|n| n.checked_add(header.tail_in_block as usize))
            .context("chain chunk tail overflow")?;
        let capacity = (meta.chunk_blocks as usize)
            .checked_mul(BLOCK_SIZE)
            .context("chain capacity overflow")?;
        ensure!(
            tail >= header_len && tail <= capacity,
            "chain chunk durable tail outside extent"
        );
        let end = base
            .checked_add(tail)
            .context("chain durable end overflow")?;
        let mut at = base
            .checked_add(header_len)
            .context("chain frame start overflow")?;
        while at < end {
            // Only complete frames inside the durable append tail participate.
            // No search/resynchronization into an incomplete payload is allowed.
            if end - at < OUTER {
                break;
            }
            let outer = TxDataRecordHeader::from_bytes(view.read(at, OUTER)?)?;
            let object_len = OUTER
                .checked_add(outer.payload_len as usize)
                .context("chain frame length overflow")?;
            if object_len > end - at {
                break;
            }
            let mut allocation_len = object_len;
            if outer.role == 0 && matches!(outer.kind, 6 | 7) {
                ensure!(
                    outer.payload_len as usize >= size_of::<TxObjectHeader>(),
                    "chain object prefix truncated"
                );
                let inner = TxObjectHeader::read_from_prefix(
                    &view.read(at + OUTER, size_of::<TxObjectHeader>())?,
                )?;
                let (domain, object) = unpack_object_granule_id(outer.logical_id)?;
                let expected_kind = if outer.kind == 6 {
                    crate::runtime::transaction::ObjectKind::Struct
                } else {
                    crate::runtime::transaction::ObjectKind::Array
                };
                ensure!(
                    domain as u16 == outer.kind
                        && inner.kind == expected_kind as u16
                        && inner.object_id == object
                        && inner.version == outer.version
                        && inner.record_len == u64::from(outer.payload_len)
                        && inner.type_layout_id == outer.type_info
                        && inner.type_layout_id != 0
                        && inner.flags & DIRECT_OBJECT_RECORD_FLAG != 0
                        && inner.flags & direct_chain_format::CHAIN_RECORD_FLAG != 0,
                    "chain object identity, layout, or format mismatch"
                );
                let immutable_len = direct_chain_format::immutable_record_len(outer, inner)?;
                allocation_len = immutable_len
                    .checked_add(
                        direct_chain_format::AUX_ALLOCATION_BYTES
                            - direct_chain_format::AUX_IMMUTABLE_BYTES,
                    )
                    .context("chain allocation length overflow")?;
                ensure!(allocation_len % 4 == 0, "unaligned chain object allocation");
                if allocation_len > end - at {
                    break;
                }
                // Read only immutable bytes. In particular, never decode or
                // sample the persisted eight-byte forward cache value.
                let aux_at = at
                    .checked_add(object_len)
                    .context("chain auxiliary offset overflow")?;
                let aux = view.read(aux_at, direct_chain_format::AUX_IMMUTABLE_BYTES)?;
                let metadata = direct_chain_format::metadata_from_aux(outer, &aux)?;
                ensure!(metadata.timestamp > 0, "zero chain version timestamp");
                ensure!(
                    header.stream_id >> 30 == 1,
                    "chain record is not in an object publication stream"
                );
                let stream = header.stream_id & 0x3fff_ffff;
                if is_application_log_stream(stream) {
                    ensure!(
                        metadata.publication.stream == stream,
                        "chain metadata differs from physical application owner"
                    );
                }
                let raw = PersistentDirectRef::new(u64::try_from(at)?, meta.generation)?.as_raw();
                let cell_offset = direct_chain_format::forward_cell_offset(aux_at)?;
                let scanned = Scanned {
                    version: RecoveredDirectChainVersion {
                        raw,
                        object,
                        version: inner.version,
                        kind: outer.kind,
                        layout: inner.type_layout_id,
                        metadata,
                        current_chain: true,
                    },
                    cell_offset: u64::try_from(cell_offset)?,
                    stream,
                };
                ensure!(
                    result.insert(raw, scanned).is_none(),
                    "duplicate physical chain frame"
                );
            } else {
                // An auxiliary frame is valid only adjacent to its owning
                // object; the object branch consumes the entire allocation.
                ensure!(
                    outer.role != direct_chain_format::AUX_ROLE,
                    "orphan chain auxiliary frame in durable append tail"
                );
                outer.role()?;
            }
            // Maintenance record payloads are byte-framed and need not have
            // direct-reference alignment. Only actual chain objects require
            // aligned physical words; their branch validates that above.
            at = at
                .checked_add(allocation_len)
                .context("chain scan cursor overflow")?;
        }
        block = end_block;
    }
    Ok(result)
}

fn finish(
    recovered: &RecoveredRegion,
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    scanned: BTreeMap<u64, Scanned>,
    authority: Vec<CommittedDirectChainSource>,
) -> Result<PreparedDirectChainRecovery> {
    let mut committed = BTreeMap::new();
    let mut superseded = BTreeSet::new();
    let mut selected_members = BTreeMap::new();
    if let Some(selected) = recovered.selected_control() {
        for member in selected.chain_members() {
            let r = member.reference;
            ensure!(
                r.incarnation_high == incarnation.high
                    && r.incarnation_low == incarnation.low
                    && r.region == 0,
                "selected chain member has another storage scope"
            );
            let at = u64::from(r.block)
                .checked_mul(BLOCK_SIZE as u64)
                .and_then(|n| n.checked_add(u64::from(r.offset)))
                .context("selected chain member address overflow")?;
            let raw = PersistentDirectRef::new(at, r.generation)?.as_raw();
            let body = &scanned
                .get(&raw)
                .context("selected chain member body is missing or reused")?
                .version;
            ensure!(
                body.object == r.object
                    && body.version == r.version
                    && body.layout == r.layout
                    && body.metadata.publication == member.publication
                    && body.metadata.timestamp == member.timestamp
                    && body.metadata.predecessor == member.predecessor,
                "selected chain member differs from immutable body metadata"
            );
            let mut validation = GcObjectValidation::from_reference(r, false)?;
            while !validation.step(view, MAX_GC_COPY_INCREMENT, 1)?.done {}
            ensure!(
                validation.finish()?.reference() == r,
                "selected chain member body validation mismatch"
            );
            ensure!(
                selected_members.insert(raw, member).is_none(),
                "duplicate selected physical chain member"
            );
            if member.committed {
                committed.insert(raw, member.publication);
            }
        }
    }
    for source in authority {
        ensure!(
            source.incarnation == incarnation,
            "chain recovery source incarnation mismatch"
        );
        let body = &scanned
            .get(&source.raw)
            .context("committed chain member is missing, reused, or beyond the durable tail")?
            .version;
        ensure!(
            body.object == source.object
                && body.version == source.version
                && body.kind == source.kind
                && body.metadata.publication == source.publication,
            "chain body differs from canonical committed member authority"
        );
        if let Some(reference) = source.validation {
            let mut validation = GcObjectValidation::from_reference(reference, false)?;
            while !validation.step(view, MAX_GC_COPY_INCREMENT, 1)?.done {}
            let proof = validation.finish()?;
            ensure!(
                proof.reference() == reference && proof.kind() == u32::from(body.kind),
                "selected GC chain member body validation mismatch"
            );
        }
        if let Some(member) = selected_members.get(&source.raw) {
            ensure!(
                member.committed && member.publication == source.publication,
                "canonical committed evidence conflicts with selected member outcome"
            );
        }
        ensure!(
            committed
                .insert(source.raw, source.publication)
                .is_none_or(|previous| previous == source.publication),
            "conflicting canonical committed chain address"
        );
        superseded.extend(source.superseded);
    }
    ensure!(
        committed
            .keys()
            .all(|raw| !superseded.contains(raw) || selected_members.contains_key(raw)),
        "selected chain member is also a superseded source"
    );

    let mut versions = BTreeMap::new();
    let mut cells = BTreeMap::new();
    // Group exact physical members first. One key may not mix authenticated
    // committed members with unauthenticated siblings, even at equal stamps.
    let mut publications = BTreeMap::<DirectPublicationKey, (u64, bool, Vec<u64>)>::new();
    let mut timestamp_floor = 0;
    for (raw, mut scanned) in scanned {
        timestamp_floor = timestamp_floor.max(scanned.version.metadata.timestamp);
        cells.insert(
            raw,
            DirectChainForwardWrite {
                raw,
                cell_offset: scanned.cell_offset,
                successor: 0,
            },
        );
        if superseded.contains(&raw) && !selected_members.contains_key(&raw) {
            continue;
        }
        let is_committed = committed.contains_key(&raw);
        if !is_committed
            && !selected_members.contains_key(&raw)
            && !is_application_log_stream(scanned.stream)
        {
            // Unselected GC bodies are neither new application attempts nor
            // authority for a fork of the selected replacement topology.
            continue;
        }
        if let Some(member) = selected_members.get(&raw) {
            scanned.version.current_chain = member.current_chain;
        } else if !is_committed {
            match uncovered_application_body(recovered, incarnation, &scanned)? {
                Some(true) => {} // Complete suffix anti-join: unsealed, not committed.
                Some(false) => {
                    // The selected complete topology replaces this captured
                    // prefix. Omitted bodies supply neither routing nor outcome
                    // evidence. Live predecessor and root/edge closure below
                    // must succeed without them; never guess them Aborted.
                    continue;
                }
                _ => bail!(
                    "chain recovery blocked: unmatched application body under selected control lacks aborted/retired member authority"
                ),
            }
        }
        let version = scanned.version;
        let key = version.metadata.publication;
        let stamp = version.metadata.timestamp;
        if let Some((previous_stamp, previous_committed, members)) = publications.get_mut(&key) {
            ensure!(
                *previous_stamp == stamp,
                "inconsistent timestamp for chain transaction"
            );
            ensure!(
                *previous_committed == is_committed,
                "chain publication mixes certified committed and unsealed physical members"
            );
            members.push(raw);
        } else {
            publications.insert(key, (stamp, is_committed, vec![raw]));
        }
        versions.insert(raw, version);
    }

    // Rule B (design 2026-11-20, Phase 3c notes; model
    // `tests/transaction_gc_tla/aborted_births`): an orphan birth, i.e. a
    // current member that is not committed, names no predecessor and is no
    // member's predecessor, is garbage, not history. It is the body of a
    // promotion that never reached its commit point (aborted in-process, or
    // cut by a crash); no committed record or root names it, and a later
    // promotion of the same object (in-process, or after a reopen, when the
    // object's id is allocated again) is a root of its own. Drop it from the
    // topology, whether or not its object has another root; its cell stays
    // null and its body goes with the next GC seal that covers it.
    let named = versions
        .values()
        .map(|version| version.metadata.predecessor)
        .filter(|&predecessor| predecessor != 0)
        .collect::<BTreeSet<_>>();
    let orphans = versions
        .values()
        .filter(|version| {
            version.current_chain
                && version.metadata.predecessor == 0
                && !committed.contains_key(&version.raw)
                && !named.contains(&version.raw)
        })
        .map(|version| (version.raw, version.metadata.publication))
        .collect::<Vec<_>>();
    let orphan_births = u64::try_from(orphans.len())?;
    for (raw, key) in orphans {
        versions.remove(&raw);
        let (_, _, members) = publications.get_mut(&key).unwrap();
        members.retain(|&member| member != raw);
        if members.is_empty() {
            publications.remove(&key);
        }
    }

    // Reconstruct from immutable predecessor words only. The generation is
    // part of each key; missing/reused ancestry never falls back to ObjectId.
    let mut successors = BTreeMap::new();
    let mut roots = BTreeMap::new();
    for version in versions.values() {
        let predecessor = version.metadata.predecessor;
        if !version.current_chain {
            ensure!(predecessor == 0, "detached E member has a live predecessor");
            continue;
        }
        if predecessor == 0 {
            ensure!(
                roots.insert(version.object, version.raw).is_none(),
                "forked chain: multiple physical roots for one object"
            );
            continue;
        }
        ensure!(
            matches!(
                DirectRef::decode_durable(predecessor)?,
                DirectRef::Persistent(_)
            ),
            "chain predecessor is not a physical word"
        );
        let previous = versions.get(&predecessor).context(
            "chain recovery blocked: missing or superseded predecessor requires certified replacement topology",
        )?;
        ensure!(
            previous.current_chain
                && previous.object == version.object
                && previous.kind == version.kind
                && previous.layout == version.layout,
            "chain predecessor changes object identity or shape"
        );
        // An aborted reservation may reuse a logical version/stamp on retry.
        // Physical predecessor edges must nevertheless form an acyclic chain.
        ensure!(
            successors.insert(predecessor, version.raw).is_none(),
            "forked physical chain successor"
        );
    }
    // A unique root and successor are insufficient on their own: a disconnected
    // cycle could coexist with a valid chain for that same logical object.
    let mut reached = BTreeSet::new();
    let mut tails = BTreeMap::new();
    for root in roots.into_values() {
        let mut cursor = Some(root);
        let mut last_committed_stamp = None;
        while let Some(raw) = cursor {
            ensure!(
                reached.insert(raw),
                "cycle or merged path in physical chain"
            );
            let version = &versions[&raw];
            if committed.contains_key(&raw) {
                ensure!(
                    last_committed_stamp.is_none_or(|stamp| stamp < version.metadata.timestamp),
                    "committed chain timestamp does not advance"
                );
                last_committed_stamp = Some(version.metadata.timestamp);
            }
            cursor = successors.get(&raw).copied();
            if cursor.is_none() {
                tails.insert(version.object, raw);
            }
        }
    }
    ensure!(
        reached.len() == versions.values().filter(|v| v.current_chain).count(),
        "physical chain has cyclic or unrooted ancestry"
    );
    // Cells are disposable navigation hints. After authenticating the ENTIRE
    // immutable topology, repair each current member directly to its tail.
    // Keep every immutable predecessor, including pending/aborted history:
    // snapshot selection still walks that history after reaching the tail.
    // Detached E and unselected copies retain zero cells.
    for version in versions.values().filter(|v| v.current_chain) {
        let tail = tails[&version.object];
        cells.get_mut(&version.raw).unwrap().successor = if version.raw == tail { 0 } else { tail };
    }
    validate_current_application_edges(recovered, view, &versions, &committed)?;

    let mut committed_stamps = BTreeMap::new();
    let publications = publications
        .into_iter()
        .map(|(key, (stamp, committed, members))| {
            let record = CommitRecord::pending();
            if committed {
                ensure!(
                    committed_stamps.insert(stamp, key).is_none(),
                    "distinct committed chain transactions share a timestamp"
                );
                record.commit(stamp)?;
            } else {
                record.abort()?;
            }
            Ok(RecoveredDirectChainPublication {
                key,
                outcome: Arc::new(record),
                members,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(PreparedDirectChainRecovery {
        incarnation,
        versions: versions.into_values().collect(),
        forward_writes: cells.into_values().collect(),
        publications,
        timestamp_floor,
        orphan_births,
    })
}

/// Check raw application edges before admitting the reconstructed graph. Only
/// current heads are application values after quiescent recovery; older nodes
/// are routing history. Frozen E uses its separately certified logical inventory.
fn validate_current_application_edges(
    recovered: &RecoveredRegion,
    view: &BlockRegionBackendView<'_>,
    versions: &BTreeMap<u64, RecoveredDirectChainVersion>,
    committed: &BTreeMap<u64, DirectPublicationKey>,
) -> Result<()> {
    use crate::runtime::transaction::object_heap::{ObjectRecordProjection, project_object_record};
    use crate::runtime::transaction::object_value::{
        OBJECT_VALUE_ABI_TAG_DIRECT_REF, OBJECT_VALUE_ABI_TAG_REF, ObjectRead, ObjectValueAbi,
    };
    let mut heads = BTreeMap::<u64, &RecoveredDirectChainVersion>::new();
    for version in versions
        .values()
        .filter(|v| v.current_chain && committed.contains_key(&v.raw))
    {
        let head = heads.entry(version.object).or_insert(version);
        if head.metadata.timestamp < version.metadata.timestamp {
            *head = version;
        }
    }
    let mut pending = recovered
        .root_object_ids
        .iter()
        .copied()
        .collect::<Vec<_>>();
    validate_winning_root_words(recovered, view, versions, &mut pending)?;
    let mut seen = BTreeSet::new();
    while let Some(object) = pending.pop() {
        if !seen.insert(object) {
            continue;
        }
        let version = heads
            .get(&object)
            .context("recovered application root or child lacks a committed current chain")?;
        let DirectRef::Persistent(reference) = DirectRef::decode_durable(version.raw)? else {
            unreachable!()
        };
        let at = usize::try_from(reference.file_offset())?
            .checked_add(OUTER)
            .context("chain field offset overflow")?;
        let header =
            TxObjectHeader::read_from_prefix(&view.read(at, size_of::<TxObjectHeader>())?)?;
        let array_len = if version.kind == 7 {
            Some(u32::from_le_bytes(
                view.read(at + size_of::<TxObjectHeader>(), 4)?
                    .try_into()
                    .unwrap(),
            ))
        } else {
            None
        };
        let ObjectRecordProjection::Payload { offset, .. } =
            project_object_record(header, array_len, ObjectRead::Payload)?
        else {
            unreachable!()
        };
        let end = usize::try_from(header.record_len)?;
        let mut cursor = offset;
        while cursor < end {
            let count = (end - cursor).min(4000);
            ensure!(count % 20 == 0, "recovered chain field framing mismatch");
            for slot in view.read(at + cursor, count)?.chunks_exact(20) {
                let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
                let low = u64::from_le_bytes(slot[4..12].try_into().unwrap());
                let high = u64::from_le_bytes(slot[12..20].try_into().unwrap());
                ensure!(
                    tag != OBJECT_VALUE_ABI_TAG_REF,
                    "legacy logical field in recovered offset chain"
                );
                ObjectValueAbi::from_parts(tag, low, high)?;
                if tag == OBJECT_VALUE_ABI_TAG_DIRECT_REF {
                    match DirectRef::decode_durable(low)? {
                        DirectRef::Persistent(_) => {
                            let child = versions.get(&low).context(
                                "recovered application edge is absent from selected topology",
                            )?;
                            ensure!(
                                child.current_chain && child.object.checked_add(1) == Some(high),
                                "recovered application edge changes child identity or uses detached E storage"
                            );
                            pending.push(child.object);
                        }
                        DirectRef::Null | DirectRef::I31(_) => ensure!(
                            high == 0,
                            "recovered scalar reference has an object identity"
                        ),
                        _ => unreachable!(),
                    }
                }
            }
            cursor += count;
        }
    }
    Ok(())
}

/// Logical carried roots are rebound to authenticated current heads. Actual
/// winning ordinary and normalized root words require exact chain membership.
fn validate_winning_root_words(
    recovered: &RecoveredRegion,
    view: &BlockRegionBackendView<'_>,
    versions: &BTreeMap<u64, RecoveredDirectChainVersion>,
    pending: &mut Vec<u64>,
) -> Result<()> {
    // Temporary validation catalogs avoid rescanning every winner for every
    // root. These are discarded with recovery preparation, never live lookup.
    let ordinary = recovered
        .winners
        .iter()
        .map(|winner| ((winner.logical_id, winner.version), winner))
        .collect::<BTreeMap<_, _>>();
    #[cfg(feature = "transaction-gc-offset-moving")]
    let physical = recovered
        .selected_control()
        .into_iter()
        .flat_map(|selected| selected.physical_roots())
        .map(|root| ((root.key, root.version), root))
        .collect::<BTreeMap<_, _>>();
    let mut check = |bytes: &[u8]| -> Result<()> {
        use super::direct_address::{DirectObjectValue, decode_direct_root_slot};
        match decode_direct_root_slot(bytes)? {
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(reference),
                identity: Some(object),
            } => {
                let member = versions
                    .get(&reference.as_raw())
                    .context("winning application root is absent from selected chain topology")?;
                ensure!(
                    member.current_chain && member.object == object.object_index,
                    "winning application root changes identity or uses detached E storage"
                );
                // The alias may be aborted routing history; its committed head
                // is checked by the ensuing ID/head DFS.
                pending.push(object.object_index);
            }
            DirectObjectValue::Reference {
                reference: DirectRef::Null | DirectRef::I31(_),
                identity: None,
            } => {}
            _ => bail!("invalid winning application root reference"),
        }
        Ok(())
    };
    for root in &recovered.root_winners {
        if let Some(winner) = ordinary.get(&(root.logical_id, root.version)) {
            let at = (winner.data_block as usize)
                .checked_mul(BLOCK_SIZE)
                .and_then(|n| n.checked_add(winner.data_offset as usize))
                .context("winning root address overflow")?;
            let outer = TxDataRecordHeader::from_bytes(view.read(at, OUTER)?)?;
            ensure!(
                outer.role == 0
                    && outer.logical_id == root.logical_id
                    && outer.version == root.version
                    && matches!(outer.kind, k if k == crate::runtime::vm::PackedGranuleDomain::TGlobal as u16
                    || k == crate::runtime::vm::PackedGranuleDomain::TTable as u16)
                    && outer.payload_len % 16 == 0,
                "winning root differs from canonical root publication"
            );
            let mut offset = 0;
            while offset < outer.payload_len as usize {
                let count = (outer.payload_len as usize - offset).min(4096);
                for slot in view.read(at + OUTER + offset, count)?.chunks_exact(16) {
                    check(slot)?;
                }
                offset += count;
            }
            continue;
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            let key =
                crate::runtime::transaction::persistent_root_key_from_logical_id(root.logical_id)?
                    .context("winning application root has a nonroot identity")?;
            if let Some(root) = physical.get(&(key, root.version)) {
                for slot in &root.slots {
                    check(slot)?;
                }
            }
        }
    }
    Ok(())
}

/// True: complete uncovered application history; false: captured prefix.
/// None grants no classification authority. Keys identify suffix positions;
/// they never establish a committed outcome or authorize sibling members.
fn uncovered_application_body(
    recovered: &RecoveredRegion,
    incarnation: StorageIncarnation,
    body: &Scanned,
) -> Result<Option<bool>> {
    let Some(selected) = recovered.selected_control() else {
        return Ok(Some(true));
    };
    let scope = super::gc_control::ControlScope {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
    };
    let Some(replay) = selected.replay_stream(scope, body.stream)? else {
        return Ok(None);
    };
    if replay.kind() == StreamReplayKind::BornUntrimmed {
        return Ok(Some(true));
    }
    let captured = selected
        .contract()
        .streams
        .iter()
        .find(|s| s.scope == scope && s.stream == body.stream)
        .context("known chain stream has no captured contract")?;
    use super::gc_control::CapturedStreamState;
    match &captured.state {
        CapturedStreamState::GenesisRetained { .. } => Ok(Some(true)),
        CapturedStreamState::Closed(_) => Ok(Some(
            body.version.metadata.publication.transaction >= captured.state.next_txid_floor(),
        )),
        CapturedStreamState::Abandoned(_) => Ok((body.version.metadata.publication.transaction
            < captured.state.next_txid_floor())
        .then_some(false)),
        CapturedStreamState::SupersededPrefix(_) => {
            bail!("application chain body uses a maintenance prefix")
        }
    }
}

#[cfg(all(test, unix, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::commit_record::CommitState;
    use crate::runtime::transaction::type_layout::{PersistentTypeLayout, TypeLayoutId};
    use crate::runtime::vm::block_region::{
        FileBackedMemoryBlockRegion, recover_file_backed_region_snapshot,
    };
    use crate::runtime::vm::{PackedGranuleDomain, TxLogEntry, pack_object_granule_id};

    struct FileFixture {
        _directory: tempfile::TempDir,
        region: FileBackedMemoryBlockRegion,
    }

    impl FileFixture {
        fn new() -> Result<Self> {
            let directory = tempfile::tempdir()?;
            let mut region =
                FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("log"), 32)?;
            region.append_type_layout_metadata(&PersistentTypeLayout::Struct {
                id: TypeLayoutId::new(1).unwrap(),
                fingerprint: 1,
                body_size: 0,
                fields: Vec::new(),
            })?;
            Ok(Self {
                _directory: directory,
                region,
            })
        }

        fn append(
            &mut self,
            object: u64,
            version: u32,
            predecessor: u64,
            key: DirectPublicationKey,
            timestamp: u64,
        ) -> Result<u64> {
            self.append_in_stream(object, version, predecessor, key, timestamp, key.stream)
        }

        fn append_in_stream(
            &mut self,
            object: u64,
            version: u32,
            predecessor: u64,
            key: DirectPublicationKey,
            timestamp: u64,
            stream: u32,
        ) -> Result<u64> {
            let inner = TxObjectHeader {
                record_len: size_of::<TxObjectHeader>() as u64,
                object_id: object,
                version,
                kind: crate::runtime::transaction::ObjectKind::Struct as u16,
                flags: 0,
                type_layout_id: 1,
            };
            let outer = TxDataRecordHeader {
                logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, object)?,
                version,
                kind: PackedGranuleDomain::TStruct as u16,
                role: 0,
                payload_len: size_of::<TxObjectHeader>() as u32,
                type_info: 1,
            };
            let record = direct_chain_format::encode_version_record(
                [outer.as_bytes().as_slice(), inner.as_bytes().as_slice()].concat(),
                VersionMetadata {
                    predecessor,
                    timestamp,
                    publication: key,
                },
            )?;
            let stream = self.region.stream_cursor(0x4000_0000 | stream);
            let at = self.region.append_data_record(stream, &record)?;
            self.region.flush_data_chunk(at.chunk_start_block)?;
            self.region.fence()?;
            Ok(PersistentDirectRef::new(
                u64::from(at.data_block) * BLOCK_SIZE as u64 + u64::from(at.data_offset),
                self.region.block_generation(at.data_block)?,
            )?
            .as_raw())
        }

        // Write real native LPs: only the last member publishes the commit bit.
        fn commit(&mut self, key: DirectPublicationKey, members: &[u64]) -> Result<()> {
            let stream = self.region.stream_cursor(key.stream);
            for (ordinal, raw) in members.iter().enumerate() {
                let DirectRef::Persistent(reference) = DirectRef::decode(*raw)? else {
                    unreachable!()
                };
                let offset = usize::try_from(reference.file_offset())?;
                let outer = TxDataRecordHeader::from_bytes(self.region.read(offset, OUTER)?)?;
                let mut entry = TxLogEntry::new(
                    outer.logical_id,
                    outer.version,
                    (key.transaction << 1) | u32::from(ordinal + 1 == members.len()),
                    u32::try_from(offset / BLOCK_SIZE)?,
                    u32::try_from(offset % BLOCK_SIZE)?,
                );
                entry.set_data_block_generation(reference.generation())?;
                entry.seal_crc32();
                let block = self.region.append_log_entry(stream, entry)?;
                self.region.flush_log_block(block)?;
            }
            self.region.fence()
        }

        fn plan(&self) -> Result<PreparedDirectChainRecovery> {
            let recovered = recover_file_backed_region_snapshot(&self.region)?;
            let reader = GcPageReader::from_region_view(&self.region.view())?;
            plan(&recovered, &reader)
        }

        fn truncate_tail_before_cell(&mut self, raw: u64) -> Result<()> {
            let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
                unreachable!()
            };
            let offset = usize::try_from(reference.file_offset())?;
            let outer = TxDataRecordHeader::from_bytes(self.region.read(offset, OUTER)?)?;
            let inner = TxObjectHeader::read_from_prefix(
                &self
                    .region
                    .read(offset + OUTER, size_of::<TxObjectHeader>())?,
            )?;
            let meta = self
                .region
                .block_meta(u32::try_from(offset / BLOCK_SIZE)?)?;
            let base = meta.chunk_start as usize * BLOCK_SIZE;
            let tail = offset - base + direct_chain_format::immutable_record_len(outer, inner)?;
            let mut header = self.region.data_chunk_header(meta.chunk_start)?;
            header.tail_block_delta = u32::try_from(tail / BLOCK_SIZE)?;
            header.tail_in_block = u32::try_from(tail % BLOCK_SIZE)?;
            let bytes = header.as_bytes();
            self.region.write(base, &bytes)?;
            self.region.flush(base, bytes.len())?;
            self.region.fence()
        }
    }

    fn key(transaction: u32) -> DirectPublicationKey {
        DirectPublicationKey {
            stream: 7,
            transaction,
        }
    }

    #[test]
    fn file_winning_root_requires_its_raw_member_even_when_current_head_exists() -> Result<()> {
        let mut file = FileFixture::new()?;
        let alias = file.append(0, 1, 0, key(1), 1)?;
        let outer = TxDataRecordHeader {
            logical_id: (PackedGranuleDomain::TGlobal as u64) << 60,
            version: 1,
            kind: PackedGranuleDomain::TGlobal as u16,
            role: 0,
            payload_len: 16,
            type_info: 0,
        };
        let bytes = [
            outer.as_bytes().as_slice(),
            alias.to_le_bytes().as_slice(),
            1u64.to_le_bytes().as_slice(),
        ]
        .concat();
        let stream = file.region.stream_cursor(0x4000_0000 | key(1).stream);
        let root = file.region.append_data_record(stream, &bytes)?;
        file.region.flush_data_chunk(root.chunk_start_block)?;
        file.region.fence()?;
        let root_raw = PersistentDirectRef::new(
            u64::from(root.data_block) * BLOCK_SIZE as u64 + u64::from(root.data_offset),
            file.region.block_generation(root.data_block)?,
        )?
        .as_raw();
        file.commit(key(1), &[alias, root_raw])?;
        let head = file.append(0, 2, alias, key(2), 2)?;
        file.commit(key(2), &[head])?;
        let prepared = file.plan()?;
        let recovered = recover_file_backed_region_snapshot(&file.region)?;
        let mut versions = prepared
            .versions
            .into_iter()
            .map(|v| (v.raw, v))
            .collect::<BTreeMap<_, _>>();
        let committed = BTreeMap::from([(alias, key(1)), (head, key(2))]);
        validate_current_application_edges(&recovered, &file.region.view(), &versions, &committed)?;
        // Simulate a selected topology omitting a physically valid routing alias.
        // Identity-only root validation would accept the remaining current head.
        versions.remove(&alias);
        let error = validate_current_application_edges(
            &recovered,
            &file.region.view(),
            &versions,
            &committed,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("winning application root is absent"),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn file_rebuild_ignores_saved_cells_and_retains_aborted_middle() -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[a])?;
        let aborted = file.append(0, 2, a, key(2), 2)?;
        let b = file.append(0, 3, aborted, key(3), 3)?;
        let peer = file.append(1, 1, 0, key(3), 3)?;
        file.commit(key(3), &[b, peer])?;
        let before = file.plan()?;
        for write in &before.forward_writes {
            file.region
                .write(usize::try_from(write.cell_offset)?, &u64::MAX.to_le_bytes())?;
        }
        file.region
            .flush(0, file.region.num_blocks() * BLOCK_SIZE)?;
        file.region.fence()?;
        // Drop the original region mapping and recover through a fresh open.
        file.region =
            FileBackedMemoryBlockRegion::open_for_test(&file._directory.path().join("log"))?;
        let plan = file.plan()?;
        let links: BTreeMap<_, _> = plan
            .forward_writes
            .iter()
            .map(|w| (w.raw, w.successor))
            .collect();
        assert_eq!(links[&a], b);
        assert_eq!(links[&aborted], b);
        assert_eq!(links[&b], 0);
        assert_eq!(links[&peer], 0);
        assert_eq!(plan.timestamp_floor, 3);
        let aborted_outcome = plan.publications.iter().find(|p| p.key == key(2)).unwrap();
        assert_eq!(aborted_outcome.outcome.state(), CommitState::Aborted);
        let committed = plan.publications.iter().find(|p| p.key == key(3)).unwrap();
        assert_eq!(committed.outcome.state(), CommitState::Committed(3));
        assert_eq!(committed.members.len(), 2);
        use crate::runtime::transaction::ObjectId;
        use crate::runtime::transaction::direct_chain::{DirectChain, DirectChainMember};
        let publications = plan
            .publications
            .into_iter()
            .map(|publication| {
                let members = publication
                    .members
                    .into_iter()
                    .map(|raw| {
                        let version = plan
                            .versions
                            .iter()
                            .find(|v| v.raw == raw)
                            .context("test publication lacks its recovered version")?;
                        Ok(DirectChainMember {
                            object: ObjectId {
                                object_index: version.object,
                            },
                            raw,
                            predecessor: version.metadata.predecessor,
                            current_chain: version.current_chain,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((publication.key, publication.outcome, members))
            })
            .collect::<Result<Vec<_>>>()?;
        let prepared = DirectChain::prepare_recovered_state(plan.timestamp_floor, publications)?;
        let registry = DirectChain::default();
        let displaced = registry
            .lock_recovered_install()?
            .install_recovered(prepared);
        drop(displaced);
        assert_eq!(registry.outcome(key(3), peer)?, CommitState::Committed(3));
        assert_eq!(registry.outcome(key(3), b)?, CommitState::Committed(3));
        assert_eq!(registry.outcome(key(2), aborted)?, CommitState::Aborted);
        Ok(())
    }

    #[test]
    fn file_rebuild_requires_the_recovered_backing_even_without_committed_members() -> Result<()> {
        let empty = FileFixture::new()?;
        let mut other = FileFixture::new()?;
        other.append(0, 1, 0, key(1), 1)?;
        let recovered = recover_file_backed_region_snapshot(&empty.region)?;
        assert!(recovered.object_metadata.direct_chain_sources()?.is_empty());
        let reader = GcPageReader::from_region_view(&other.region.view())?;
        assert!(
            plan(&recovered, &reader)
                .unwrap_err()
                .to_string()
                .contains("backing mismatch")
        );
        Ok(())
    }

    #[test]
    fn file_rebuild_skips_valid_unaligned_maintenance_frames() -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[a])?;
        let stream_id = super::super::PAGED_GC_STREAM;
        let frame = super::super::RecoveredGcRecord {
            stream_id,
            txid: 1,
            epoch: 1,
            sequence: 1,
            payload: vec![7],
        }
        .encode()?;
        assert_ne!(frame.len() % 4, 0);
        let stream = file.region.stream_cursor(0x4000_0000 | stream_id);
        let at = file.region.append_data_record(stream, &frame)?;
        file.region.flush_data_chunk(at.chunk_start_block)?;
        file.region.fence()?;
        let plan = file.plan()?;
        assert_eq!(plan.versions.len(), 1);
        assert_eq!(plan.versions[0].raw, a);
        assert_eq!(plan.forward_writes.len(), 1);
        Ok(())
    }

    #[test]
    fn file_rebuild_rejects_copied_incarnation_but_accepts_a_fresh_mapping_of_same_file()
    -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[a])?;
        let recovered = recover_file_backed_region_snapshot(&file.region)?;
        let source = file._directory.path().join("log");
        let copy = file._directory.path().join("copied-log");
        std::fs::copy(&source, &copy)?;
        let copied = FileBackedMemoryBlockRegion::open_for_test(&copy)?;
        assert_eq!(
            file.region.view().storage_incarnation()?,
            copied.view().storage_incarnation()?
        );
        let copied_reader = GcPageReader::from_region_view(&copied.view())?;
        assert!(
            plan(&recovered, &copied_reader)
                .unwrap_err()
                .to_string()
                .contains("backing mismatch")
        );

        let reopened = FileBackedMemoryBlockRegion::open_for_test(&source)?;
        let reader = GcPageReader::from_region_view(&reopened.view())?;
        assert_eq!(plan(&recovered, &reader)?.versions[0].raw, a);
        Ok(())
    }

    #[test]
    fn file_rebuild_rejects_fork_identity_and_generation_mismatch() -> Result<()> {
        for scenario in 0..3 {
            let mut file = FileFixture::new()?;
            let a = file.append(0, 1, 0, key(1), 1)?;
            file.commit(key(1), &[a])?;
            match scenario {
                0 => {
                    file.append(0, 2, a, key(2), 2)?;
                    file.append(0, 3, a, key(3), 3)?;
                }
                1 => {
                    file.append(1, 1, a, key(2), 2)?;
                }
                _ => {
                    let DirectRef::Persistent(reference) = DirectRef::decode(a)? else {
                        unreachable!()
                    };
                    let stale = PersistentDirectRef::new(
                        reference.file_offset(),
                        reference.generation() + 1,
                    )?
                    .as_raw();
                    file.append(0, 2, stale, key(2), 2)?;
                }
            }
            assert!(file.plan().is_err(), "scenario {scenario} must fail closed");
        }
        Ok(())
    }

    #[test]
    fn file_rebuild_does_not_promote_a_plausible_auxiliary_transaction_key() -> Result<()> {
        let mut file = FileFixture::new()?;
        let committed = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[committed])?;
        file.append(1, 1, 0, key(1), 1)?; // No LP admits this physical member.
        assert!(
            file.plan()
                .unwrap_err()
                .to_string()
                .contains("mixes certified committed")
        );
        Ok(())
    }

    #[test]
    fn file_rebuild_binds_the_auxiliary_key_to_the_actual_committed_lp() -> Result<()> {
        let mut file = FileFixture::new()?;
        let body = file.append(0, 1, 0, key(2), 1)?;
        // The body names transaction 2, but the actual durable LP admits it as
        // a member of transaction 1. Neither key may silently replace the other.
        file.commit(key(1), &[body])?;
        assert!(
            file.plan()
                .unwrap_err()
                .to_string()
                .contains("canonical committed member authority")
        );
        Ok(())
    }

    #[test]
    fn file_rebuild_rejects_inconsistent_transaction_stamps() -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        let b = file.append(1, 1, 0, key(1), 2)?;
        file.commit(key(1), &[a, b])?;
        assert!(
            file.plan()
                .unwrap_err()
                .to_string()
                .contains("inconsistent timestamp")
        );
        Ok(())
    }

    #[test]
    fn file_rebuild_does_not_fork_on_unselected_gc_copy() -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[a])?;
        let copy = file.append_in_stream(0, 1, 0, key(1), 1, super::super::GC_COPY_STREAM)?;
        let plan = file.plan()?;
        assert_eq!(plan.versions.len(), 1);
        assert_eq!(plan.publications[0].members, vec![a]);
        assert_eq!(
            plan.forward_writes
                .iter()
                .find(|w| w.raw == copy)
                .unwrap()
                .successor,
            0
        );
        Ok(())
    }

    #[test]
    fn file_rebuild_stops_at_incomplete_durable_tail() -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[a])?;
        let stream = file.region.stream_cursor(0x4000_0000 | key(1).stream);
        let incomplete = TxDataRecordHeader {
            logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, 99)?,
            version: 1,
            kind: 6,
            role: 0,
            payload_len: 512,
            type_info: 1,
        };
        let location = file
            .region
            .append_data_record(stream, &incomplete.as_bytes())?;
        file.region.flush_data_chunk(location.chunk_start_block)?;
        file.region.fence()?;
        assert_eq!(file.plan()?.versions.len(), 1);
        Ok(())
    }

    #[test]
    fn file_rebuild_requires_the_whole_allocation_inside_the_durable_tail() -> Result<()> {
        for committed in [false, true] {
            let mut file = FileFixture::new()?;
            let a = file.append(0, 1, 0, key(1), 1)?;
            file.commit(key(1), &[a])?;
            let b = file.append(0, 2, a, key(2), 2)?;
            if committed {
                file.commit(key(2), &[b])?;
            }
            // Immutable metadata is present, but the durable append tail does
            // not include the cell. This is not a complete prepared member.
            file.truncate_tail_before_cell(b)?;
            if committed {
                assert!(
                    file.plan()
                        .unwrap_err()
                        .to_string()
                        .contains("beyond the durable tail")
                );
            } else {
                let plan = file.plan()?;
                assert_eq!(plan.versions.len(), 1);
                assert_eq!(plan.versions[0].raw, a);
                assert_eq!(plan.publications.len(), 1);
                assert_eq!(plan.forward_writes.len(), 1);
            }
        }
        Ok(())
    }

    #[test]
    fn file_rebuild_rejects_legacy_direct_object_without_chain_flag() -> Result<()> {
        let mut file = FileFixture::new()?;
        let a = file.append(0, 1, 0, key(1), 1)?;
        file.commit(key(1), &[a])?;
        let DirectRef::Persistent(reference) = DirectRef::decode(a)? else {
            unreachable!()
        };
        let flags_offset = usize::try_from(reference.file_offset())? + OUTER + 22;
        file.region
            .write(flags_offset, &DIRECT_OBJECT_RECORD_FLAG.to_le_bytes())?;
        file.region.flush(flags_offset, 2)?;
        file.region.fence()?;
        assert!(
            file.plan()
                .unwrap_err()
                .to_string()
                .contains("format mismatch")
        );
        Ok(())
    }
}
