//! Active GCRL2 physical redirects, captured before original bodies are read.
//!
//! Canonical ordinary identities and retained certificate chains are checked
//! from committed metadata. This stage still requires retained application LPs:
//! certificate-only winner reconstruction and certified prefix retirement are
//! separate work. No former relocation format is accepted.

use super::*;
use crate::runtime::transaction::persist::{GcCopyCertificate, GcCopyOriginIndex};
use crate::runtime::transaction::read_gc_object_ref_in_view;
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
struct Chain {
    original_entry: TxLogEntry,
    certificate: GcCopyCertificate,
    matched: AtomicBool,
}

#[derive(Debug, Default)]
pub(crate) struct RelocationIndex {
    chains: BTreeMap<(u64, u32), Chain>,
    ordinary: BTreeMap<(u64, u32), copy_origins::OrdinaryCopyOrigin>,
}

impl RelocationIndex {
    /// Resolve only committed metadata. No source, destination, allocation
    /// generation or object body is read before winner reduction.
    pub(super) fn redirect_metadata(&self, entry: TxLogEntry) -> Result<TxLogEntry> {
        if entry.role()? != TxLogEntryRole::TObjectPub {
            return Ok(entry);
        }
        let Ok((kind, object)) = unpack_object_granule_id(entry.logical_id) else {
            return Ok(entry);
        };
        let ordinary = self
            .ordinary
            .get(&(object, entry.version))
            .context("object replay has no canonical ordinary publication")?;
        ensure!(
            entry == ordinary.entry,
            "object replay differs from canonical ordinary publication"
        );
        let Some(chain) = self.chains.get(&(object, entry.version)) else {
            return Ok(entry);
        };
        ensure!(
            entry == chain.original_entry && kind as u32 == chain.certificate.kind,
            "GC certificate replay differs from canonical ordinary publication"
        );
        let last = chain.certificate.replacement;
        let mut redirected = entry;
        redirected.data_block = last.block;
        redirected.data_offset = last.offset;
        redirected.set_data_block_generation(last.generation)?;
        redirected.seal_crc32();
        chain.matched.store(true, Ordering::Relaxed);
        Ok(redirected)
    }

    /// Validate only the object version selected by metadata reduction. Missing
    /// ordinary storage retains the existing conservative discard behavior;
    /// a missing or corrupt selected copy is always an error. Neither outcome
    /// permits fallback to an older object version.
    pub(super) fn validate_selected(
        &self,
        view: &BlockRegionBackendView<'_>,
        data_chunk_index: &DataChunkIndex,
        winner: &RecoveryWinner,
    ) -> Result<bool> {
        let (kind, object) = unpack_object_granule_id(winner.logical_id)?;
        let ordinary = self
            .ordinary
            .get(&(object, winner.version))
            .context("selected object has no canonical ordinary publication")?;
        let selected = self.redirect_metadata(ordinary.entry)?;
        ensure!(
            winner.logical_id == selected.logical_id
                && winner.version == selected.version
                && winner.data_block == selected.data_block
                && winner.data_offset == selected.data_offset,
            "selected object differs from current committed source"
        );
        if let Some(chain) = self.chains.get(&(object, winner.version)) {
            let last = chain.certificate.replacement;
            let bytes = read_gc_object_ref_in_view(view, view.storage_incarnation()?, last, false)?;
            let header = TxDataRecordHeader::from_bytes(&bytes[..24])?;
            ensure!(
                header.logical_id == winner.logical_id
                    && header.version == winner.version
                    && u32::from(header.kind) == chain.certificate.kind
                    && kind as u32 == chain.certificate.kind,
                "GC relocation changed publication kind or logical version"
            );
            validate_gc_record_blocks(view, selected, bytes.len() - 24)?;
        } else if !validate_entry_data_block(view, selected)? {
            return Ok(false);
        }
        validate_committed_entry(view, data_chunk_index, selected)?;
        Ok(true)
    }

    pub(super) fn validate_origins(&self) -> Result<()> {
        ensure!(
            self.chains
                .values()
                .all(|chain| chain.matched.load(Ordering::Relaxed)),
            "committed GC certificate has no replayed application publication"
        );
        Ok(())
    }
}

pub(super) fn recover_relocations(view: &BlockRegionBackendView<'_>) -> Result<RelocationIndex> {
    // Metadata-only discovery retains the complete certificate log sequence.
    // The normal replay discovery may summarize maintenance streams.
    let mut complete = discover_streams(view)?;
    let certificates = certificates::capture_copy_certificates(view, 0, &complete)?;
    complete.retain(|stream| closed_cuts::is_application_log_stream(stream.stream_id));
    let ordinary = copy_origins::capture_copy_origins(view, 0, &complete)?;
    let mut provenance = GcCopyOriginIndex::new();
    let mut result = RelocationIndex {
        ordinary,
        ..RelocationIndex::default()
    };
    for certificate in certificates {
        let initial = certificate.origin.initial;
        let key = (initial.object, initial.version);
        let raw = result
            .ordinary
            .get(&key)
            .context("GC certificate origin has no retained application publication")?;
        ensure!(
            raw.bind(initial, certificate.kind)
                .context("GC certificate conflicts with retained ordinary origin")?
                == certificate.origin,
            "GC certificate conflicts with retained ordinary origin"
        );
        provenance.admit_committed(certificate)?;
        if result
            .chains
            .get(&key)
            .is_some_and(|chain| chain.certificate.serial >= certificate.serial)
        {
            // Exact older replays cannot replace a newer current source. The
            // index above has already rejected conflicting duplicate serials.
            continue;
        }
        result.chains.insert(
            key,
            Chain {
                original_entry: raw.entry,
                certificate,
                matched: AtomicBool::new(false),
            },
        );
    }
    Ok(result)
}
