//! Test-only physical PGC inventory. Call under quiescent owned-mapping admission.
//! These are retained image categories, never reclamation or failed-attempt evidence.

use super::super::PAGED_GC_STREAM;
use super::super::durable_gc::page_store::{GcPageRef, MAX_GC_PAGE_BYTES};
use super::super::durable_gc::paged::{PagedDurableGc, PagedGcConfig};
use super::super::persist::GcPageReader;
use crate::prelude::*;
use crate::runtime::vm::TxLogEntryRole;
use crate::runtime::vm::block_region::{GcBlockKind, GcDataRecordHeader, GcDataRecordRole};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const LINK_BYTES: usize = 98;
type Images = BTreeMap<GcPageRef, Vec<u8>>;
// Physical address, independent of claimed length/checksum/logical identity.
type Address = (u64, u64, u32, u32, u32, u32, u32);
type PublicationAddress = (u64, u64, u32, u32, u32, u32);

fn address(r: GcPageRef) -> Address {
    (
        r.incarnation_high,
        r.incarnation_low,
        r.region,
        r.chunk,
        r.block,
        r.generation,
        r.offset,
    )
}

fn publication_address(r: GcPageRef) -> PublicationAddress {
    (
        r.incarnation_high,
        r.incarnation_low,
        r.region,
        r.block,
        r.generation,
        r.offset,
    )
}

fn add(total: &mut u64, value: u64) -> Result<()> {
    *total = total
        .checked_add(value)
        .context("history counter overflow")?;
    Ok(())
}

#[derive(Default)]
struct Bytes {
    records: u64,
    record_bytes: u64,
    payload_bytes: u64,
}
impl Bytes {
    fn push(&mut self, reference: GcPageRef, payload: &[u8]) -> Result<()> {
        add(&mut self.records, 1)?;
        add(&mut self.record_bytes, u64::from(reference.len))?;
        add(&mut self.payload_bytes, u64::try_from(payload.len())?)
    }
    fn json(&self) -> Value {
        json!({"records": self.records, "record_bytes": self.record_bytes,
            "payload_bytes": self.payload_bytes})
    }
}

/// Inventory CRC-validated record envelopes in raw active/sealed PGC data tails.
/// Unknown bytes stop sequential parsing of that extent: no speculative resync.
/// A selected dependency in such an unknown span causes an error, not a partial
/// selected-byte total. Obsolete history can legitimately have missing children.
pub(super) fn observe(reader: &mut GcPageReader, selected: Option<GcPageRef>) -> Result<Value> {
    let mut images = Images::new();
    let mut locations = BTreeMap::new();
    let mut publication_locations = BTreeMap::new();
    let mut publications = Vec::new();
    let mut tail_bytes = 0;
    let mut header_bytes = 0;
    let mut residual = 0;
    let mut unknown_extents = 0;
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let inc = view.storage_incarnation()?;
            let size = view.block_size();
            for block in 0..view.num_blocks() {
                let block = u32::try_from(block)?;
                let meta = view.block_meta(block)?;
                if !meta.is_active_or_sealed()? || meta.chunk_start != block {
                    continue;
                }
                if meta.kind()? == GcBlockKind::Log {
                    let header = view.log_block_header(block)?;
                    if header.stream_id == PAGED_GC_STREAM {
                        for ordinal in 0..header.entry_count {
                            let entry = view.log_block_entry(block, ordinal)?;
                            ensure!(
                                entry.validate_crc32()
                                    && entry.role()? == TxLogEntryRole::Gc
                                    && entry.tx_meta & 1 == 1
                                    && entry.version == entry.tx_meta >> 1,
                                "invalid PGC publication metadata"
                            );
                            publications.push((region, inc.high, inc.low, entry));
                        }
                    }
                    continue;
                }
                if meta.kind()? != GcBlockKind::ObjectData {
                    continue;
                }
                let header = view.data_chunk_header(block)?;
                if header.stream_id != (PAGED_GC_STREAM | 0x4000_0000) {
                    continue;
                }
                let tail = usize::try_from(header.tail_block_delta)?
                    .checked_mul(size)
                    .and_then(|n| n.checked_add(header.tail_in_block as usize))
                    .context("PGC tail overflow")?;
                let mut at = core::mem::size_of_val(&header);
                ensure!(
                    header.chunk_blocks == meta.chunk_blocks
                        && at <= tail
                        && tail
                            <= (meta.chunk_blocks as usize)
                                .checked_mul(size)
                                .context("PGC capacity overflow")?,
                    "invalid PGC extent bounds"
                );
                add(&mut tail_bytes, tail as u64)?;
                add(&mut header_bytes, at as u64)?;
                while at < tail {
                    // Appends are contiguous and unaligned. On bad/truncated
                    // framing retain the entire remaining span as unknown.
                    let parsed = (|| -> Result<(GcPageRef, Vec<u8>)> {
                        ensure!(tail - at >= 44, "short PGC tail");
                        let base = (block as usize)
                            .checked_mul(size)
                            .and_then(|n| n.checked_add(at))
                            .context("PGC address overflow")?;
                        let prefix = view.read(base, 40)?;
                        let h = GcDataRecordHeader::from_bytes(&prefix[..24])?;
                        let len = (h.payload_len as usize)
                            .checked_add(24)
                            .context("PGC length overflow")?;
                        ensure!(
                            h.role()? == GcDataRecordRole::Gc
                                && (44..=MAX_GC_PAGE_BYTES).contains(&len)
                                && len <= tail - at,
                            "invalid PGC envelope bounds"
                        );
                        let kind = match &prefix[36..40] {
                            b"GCP1" => 0,
                            b"GCM1" => 1,
                            _ => bail!("unknown PGC envelope"),
                        };
                        let checksum = view.read(base + len - 4, 4)?;
                        let r = GcPageRef {
                            incarnation_high: inc.high,
                            incarnation_low: inc.low,
                            region,
                            chunk: block,
                            block: block
                                .checked_add(u32::try_from(at / size)?)
                                .context("PGC block overflow")?,
                            generation: meta.generation,
                            offset: u32::try_from(at % size)?,
                            len: u32::try_from(len)?,
                            stream: PAGED_GC_STREAM,
                            txid: h.version,
                            epoch: h.logical_id,
                            sequence: u64::from_le_bytes(prefix[24..32].try_into().unwrap()),
                            checksum: u32::from_le_bytes(checksum.try_into().unwrap()),
                            kind,
                        };
                        // Production reader validates CRC, roles, identity,
                        // generation and the complete physical extent span.
                        Ok((r, reader.read_page(r)?))
                    })();
                    let Ok((r, bytes)) = parsed else {
                        add(&mut residual, (tail - at) as u64)?;
                        add(&mut unknown_extents, 1)?;
                        break;
                    };
                    ensure!(
                        locations.insert(address(r), r).is_none(),
                        "duplicate physical PGC image"
                    );
                    ensure!(
                        publication_locations
                            .insert(publication_address(r), r)
                            .is_none(),
                        "overlapping physical PGC image"
                    );
                    at += r.len as usize;
                    images.insert(r, bytes);
                }
            }
            Ok(())
        })?;
    }
    let publication_entries = publications.len();
    let mut published = BTreeSet::new();
    let mut missing_publications = 0u64;
    for (region, high, low, entry) in publications {
        // Join by physical coordinates, then verify all LP identity fields.
        let found = publication_locations.get(&(
            high,
            low,
            region,
            entry.data_block,
            entry.data_block_generation(),
            entry.data_offset,
        ));
        if let Some(&r) = found {
            ensure!(
                r.kind == 1 && r.epoch == entry.logical_id && r.txid == entry.version,
                "PGC publication/image identity mismatch"
            );
            published.insert(r);
        } else {
            add(&mut missing_publications, 1)?;
        }
    }
    if let Some(r) = selected {
        ensure!(
            published.contains(&r),
            "selected manifest missing from raw published inventory"
        );
        // Reuse normal manifest/root validation, including partial checkpoints.
        PagedDurableGc::recover_ref(reader, r, PagedGcConfig::default())?;
    }
    let (selected_closure, selected_missing) = closure(&images, selected)?;
    ensure!(
        selected_missing.is_empty(),
        "selected metadata closure has missing physical images"
    );
    let (historical_closure, historical_missing) = closure(&images, published.iter().copied())?;
    let records = classify(&images, &selected_closure, &published, &historical_closure)?;
    let record_bytes = records["total"]["record_bytes"].as_u64().unwrap();
    ensure!(
        record_bytes
            .checked_add(header_bytes)
            .and_then(|n| n.checked_add(residual))
            == Some(tail_bytes),
        "PGC tail accounting does not balance"
    );
    Ok(json!({"format": "pgc-history-v1", "records": records,
        "selected_manifest_ref": selected.map(|r| r.encode().to_vec()),
        "publication_entries": publication_entries,
        "unique_resident_published_manifests": published.len(),
        "publication_entries_without_validated_image": missing_publications,
        "historical_missing_dependency_refs": historical_missing.len(),
        "physical": {"extent_tail_bytes": tail_bytes, "extent_header_bytes": header_bytes,
            "residual_or_padding_unknown_bytes": residual, "extents_with_unknown_residual": unknown_extents},
        "scope": "raw active/sealed PGC data extents and LP metadata under quiescent owned admission; record_bytes include 44-byte storage/envelope framing; payload_bytes exclude that framing; categories partition validated physical records, shared dependencies count once; historical closure follows resident images only and may have retired gaps",
        "limitations": "unreferenced images are not necessarily failed attempts or reclaimable: snapshots, control authority and readers may pin them; residual bytes are unknown, not garbage; no replay-work or device-I/O inference"}))
}

fn closure(
    images: &Images,
    roots: impl IntoIterator<Item = GcPageRef>,
) -> Result<(BTreeSet<GcPageRef>, BTreeSet<GcPageRef>)> {
    let mut pending = roots.into_iter().collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    let mut missing = BTreeSet::new();
    while let Some(r) = pending.pop() {
        if seen.contains(&r) || missing.contains(&r) {
            continue;
        }
        let Some(bytes) = images.get(&r) else {
            missing.insert(r);
            continue;
        };
        seen.insert(r);
        pending.extend(dependencies(bytes)?);
    }
    Ok((seen, missing))
}

fn classify(
    images: &Images,
    selected: &BTreeSet<GcPageRef>,
    published: &BTreeSet<GcPageRef>,
    history: &BTreeSet<GcPageRef>,
) -> Result<Value> {
    let mut total = Bytes::default();
    let mut classes: [Bytes; 4] = core::array::from_fn(|_| Bytes::default());
    for (&r, bytes) in images {
        total.push(r, bytes)?;
        let class = if selected.contains(&r) {
            0
        } else if published.contains(&r) {
            1
        } else if history.contains(&r) {
            2
        } else {
            3
        };
        classes[class].push(r, bytes)?;
    }
    Ok(
        json!({"total": total.json(), "selected_closure": classes[0].json(),
        "other_published_manifests": classes[1].json(),
        "other_published_dependencies": classes[2].json(),
        "unreferenced_images": classes[3].json()}),
    )
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn checked_frame(bytes: &[u8]) -> Result<&[u8]> {
    ensure!(bytes.len() >= 12, "short GC metadata image");
    let end = bytes.len() - 8;
    let sum = bytes[..end].iter().fold(0xcbf29ce484222325u64, |sum, b| {
        (sum ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    ensure!(
        sum == u64_at(bytes, end),
        "GC metadata image checksum mismatch"
    );
    Ok(&bytes[..end])
}

fn link(bytes: &[u8], out: &mut Vec<GcPageRef>) -> Result<()> {
    ensure!(
        bytes.len() == LINK_BYTES && bytes[0] <= 1 && bytes[1] <= 1,
        "invalid GC link framing"
    );
    if bytes[0] == 0 {
        ensure!(bytes.iter().all(|b| *b == 0), "nonzero absent GC link");
    } else {
        let r = GcPageRef::decode(&bytes[2..82])?;
        let live = u64_at(bytes, 82);
        let pending = u64_at(bytes, 90);
        ensure!(
            r.kind == 0 && live > 0 && pending <= live && (bytes[1] == 1) == (pending > 0),
            "invalid GC link counts"
        );
        out.push(r);
    }
    Ok(())
}

/// Explicit format walk: never treat arbitrary payload bytes as references.
pub(super) fn dependencies(bytes: &[u8]) -> Result<Vec<GcPageRef>> {
    let b = checked_frame(bytes)?;
    let mut out = Vec::new();
    match &b[..4] {
        b"PGC1" => {
            const CONTEXT: usize = 6 + 10 * 8 + LINK_BYTES + 4;
            ensure!(
                b.len() >= CONTEXT && b[4] == 1 && matches!(b[5], 0 | 1 | 3),
                "invalid PGC manifest framing"
            );
            link(&b[86..184], &mut out)?;
            let len = u32::from_le_bytes(b[184..188].try_into().unwrap()) as usize;
            ensure!(b.len() == CONTEXT + len, "PGC context length mismatch");
            let c = &b[CONTEXT..];
            // Empty contexts support backend-independent fixture manifests.
            if !c.is_empty() {
                ensure!(
                    c.len() == 340
                        && c.starts_with(b"RGC6")
                        && c[252] <= 1
                        && c[253] <= 1
                        && c[254] <= 1
                        && c[255..260] == [0; 5]
                        && (c[253] == 1 || c[260..] == [0; 80])
                        && (c[253] == 0 || c[252] == 1),
                    "unsupported runtime context; exact closure unavailable"
                );
                for at in [12, 92, 172]
                    .into_iter()
                    .chain((c[253] == 1).then_some(260))
                {
                    let r = GcPageRef::decode(&c[at..at + 80])?;
                    ensure!(r.kind == 0, "manifest used as runtime context");
                    out.push(r);
                }
            }
        }
        b"GPI1" => {
            ensure!(
                b.len() == 13 + 16 * LINK_BYTES && b[4] < 14,
                "invalid GC index framing"
            );
            for child in b[13..].chunks_exact(LINK_BYTES) {
                link(child, &mut out)?;
            }
        }
        b"GPL1" => {
            ensure!(
                b.len() == 12 + 256 * 9 && u64_at(b, 4) <= u64::MAX >> 8,
                "invalid GC leaf framing"
            );
            for entry in b[12..].chunks_exact(9) {
                ensure!(
                    entry[0] & !7 == 0 && (entry[0] & 1 != 0 || entry.iter().all(|b| *b == 0)),
                    "invalid GC leaf entry"
                );
            }
        }
        b"RGL5" | b"RGI5" => {
            ensure!(
                b.len() >= 32 && matches!(b[4], 1 | 2 | 5) && b[6..8] == [0, 0],
                "invalid context header"
            );
            let level = b[5];
            let start = u64_at(b, 8);
            let span = u64_at(b, 16);
            let len = u64_at(b, 24);
            ensure!(start.checked_add(len).is_some(), "context range overflow");
            if &b[..4] == b"RGL5" {
                ensure!(
                    level == 0
                        && span == 0
                        && start % 4096 == 0
                        && len <= 4096
                        && b.len() == 32 + len as usize,
                    "invalid context leaf"
                );
            } else {
                ensure!((1..=9).contains(&level) && len > 0, "invalid context level");
                let expected = 4096u64
                    .checked_mul(64u64.pow(u32::from(level) - 1))
                    .context("context span overflow")?;
                ensure!(span == expected, "invalid context span");
                if let Some(capacity) = span.checked_mul(64) {
                    ensure!(
                        start % capacity == 0 && len <= capacity,
                        "invalid context alignment"
                    );
                } else {
                    ensure!(start == 0, "invalid wide context root");
                }
                let count = len.div_ceil(span);
                ensure!(
                    (1..=64).contains(&count) && b.len() == 32 + count as usize * 80,
                    "invalid context index length"
                );
                for child in b[32..].chunks_exact(80) {
                    let r = GcPageRef::decode(child)?;
                    ensure!(r.kind == 0, "manifest used as context child");
                    out.push(r);
                }
            }
        }
        _ => bail!("unknown GC metadata schema; exact dependency closure unavailable"),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::super::durable_gc::context::{ContextBuilder, ContextTag};
    use super::super::super::durable_gc::page_store::GcPageStore;
    use super::super::super::persist::TxDurableLog;
    use super::*;

    fn seal(mut bytes: Vec<u8>) -> Vec<u8> {
        let sum = bytes.iter().fold(0xcbf29ce484222325u64, |sum, b| {
            (sum ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        });
        bytes.extend_from_slice(&sum.to_le_bytes());
        bytes
    }

    // An empty Roots checkpoint isolates runtime context dependencies from
    // mark-tree contents. The actual backend supplies framing and publication.
    fn manifest(sequence: u64, context: &[u8]) -> Vec<u8> {
        let mut bytes = b"PGC1\x01\x00".to_vec();
        for n in [1, sequence, 0, 0, 0, 0, 0, 0, 0, 0] {
            bytes.extend_from_slice(&n.to_le_bytes());
        }
        bytes.extend_from_slice(&[0; LINK_BYTES]);
        bytes.extend_from_slice(&(context.len() as u32).to_le_bytes());
        bytes.extend_from_slice(context);
        seal(bytes)
    }

    fn context(
        roots: GcPageRef,
        frontier: GcPageRef,
        view: GcPageRef,
        final_view: Option<GcPageRef>,
    ) -> Vec<u8> {
        let mut c = b"RGC6".to_vec();
        c.extend_from_slice(&0u64.to_le_bytes());
        for r in [roots, frontier, view] {
            c.extend_from_slice(&r.encode());
        }
        c.extend_from_slice(&[1, u8::from(final_view.is_some()), 0, 0, 0, 0, 0, 0]);
        c.extend_from_slice(&final_view.map_or([0; 80], |r| r.encode()));
        c
    }

    #[test]
    fn raw_shared_history_and_staged_images_partition_exactly() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut log = TxDurableLog::create_file_backed(&dir.path().join("pages"), 64)?;
        let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 1, 1)?;
        let mut make_blob = |tag, bytes: &[u8]| -> Result<GcPageRef> {
            let mut builder = ContextBuilder::new(tag);
            builder.write(&mut store, bytes)?;
            builder.finish(&mut store)
        };
        let roots = make_blob(ContextTag::Roots, &[])?;
        // A full leaf exercises the maximum context-leaf payload size.
        let frontier = make_blob(ContextTag::Frontier, &[42; 4096])?;
        let old_view = make_blob(ContextTag::View, b"old retained descriptor")?;
        let view = make_blob(ContextTag::View, b"new retained descriptor")?;
        let final_view = make_blob(ContextTag::View, b"final descriptor")?;
        let old = store.publish(&manifest(1, &context(roots, frontier, old_view, None)))?;
        drop(store);
        let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 2, 2)?;
        let staged = store.append_page(b"staged but not referenced by either publication")?;
        let selected = store.publish(&manifest(
            2,
            &context(roots, frontier, view, Some(final_view)),
        ))?;
        drop(store);
        let mut reader = log.gc_page_reader()?;
        let observed = observe(&mut reader, Some(selected))?;
        let records = &observed["records"];
        assert_eq!(records["selected_closure"]["records"], 5);
        assert_eq!(records["other_published_manifests"]["records"], 1);
        assert_eq!(
            records["other_published_manifests"]["record_bytes"],
            old.len
        );
        assert_eq!(records["other_published_dependencies"]["records"], 1);
        assert_eq!(
            records["other_published_dependencies"]["record_bytes"],
            old_view.len
        );
        assert_eq!(records["unreferenced_images"]["records"], 1);
        assert_eq!(records["unreferenced_images"]["record_bytes"], staged.len);
        assert_eq!(records["total"]["records"], 8);
        assert_eq!(observed["historical_missing_dependency_refs"], 0);
        assert_eq!(observed["physical"]["residual_or_padding_unknown_bytes"], 0);
        let selected_bytes = [selected, roots, frontier, view, final_view]
            .iter()
            .map(|r| u64::from(r.len))
            .sum::<u64>();
        assert_eq!(records["selected_closure"]["record_bytes"], selected_bytes);
        assert_eq!(
            records["selected_closure"]["payload_bytes"],
            selected_bytes - 5 * 44
        );

        // No selected checkpoint does not turn published dependencies into
        // abandoned images, nor make shared references count twice.
        let unselected = observe(&mut reader, None)?;
        assert_eq!(unselected["records"]["selected_closure"]["records"], 0);
        assert_eq!(
            unselected["records"]["other_published_manifests"]["records"],
            2
        );
        assert_eq!(
            unselected["records"]["other_published_dependencies"]["records"],
            5
        );
        assert_eq!(unselected["records"]["unreferenced_images"]["records"], 1);
        Ok(())
    }

    #[test]
    fn context_tree_closure_deduplicates_shared_transitive_children() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut log = TxDurableLog::create_file_backed(&dir.path().join("pages"), 64)?;
        let mut store = log.gc_page_store(PAGED_GC_STREAM, 1, 1, 1)?;
        let mut builder = ContextBuilder::new(ContextTag::Frontier);
        builder.write(&mut store, &[7; 4096])?;
        builder.write(&mut store, &[8; 4096])?;
        let root = builder.finish(&mut store)?;
        let mut images = Images::new();
        let bytes = store.read_page(root)?;
        let children = dependencies(&bytes)?;
        assert_eq!(children.len(), 2);
        for &r in &children {
            images.insert(r, store.read_page(r)?);
        }
        images.insert(root, bytes);
        let (seen, missing) = closure(&images, [root, root, children[0]])?;
        assert_eq!(seen.len(), 3);
        assert!(missing.is_empty());
        images.remove(&children[0]);
        let (seen, missing) = closure(&images, [root])?;
        assert_eq!(seen.len(), 2);
        assert_eq!(missing, BTreeSet::from([children[0]]));
        Ok(())
    }

    #[test]
    fn bad_checksums_and_unknown_contexts_cannot_claim_exact_closure() {
        let mut bytes = manifest(1, &[]);
        assert!(dependencies(&bytes).unwrap().is_empty());
        bytes[20] ^= 1;
        assert!(dependencies(&bytes).is_err());
        assert!(dependencies(&manifest(1, b"future opaque runtime schema")).is_err());
        for len in 0..188 {
            assert!(dependencies(&seal(vec![0; len])).is_err());
        }
    }
}
