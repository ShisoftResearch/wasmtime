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
}

impl RelocationIndex {
    /// Provenance was joined before replay. Never read original or intermediate
    /// bytes: their physical slots may already have been retired and reused.
    pub(super) fn redirect(
        &self,
        region: &BlockRegionBackendView<'_>,
        entry: TxLogEntry,
    ) -> Result<TxLogEntry> {
        if entry.role()? != TxLogEntryRole::TObjectPub {
            return Ok(entry);
        }
        let Ok((kind, object)) = unpack_object_granule_id(entry.logical_id) else {
            return Ok(entry);
        };
        let Some(chain) = self.chains.get(&(object, entry.version)) else {
            return Ok(entry);
        };
        ensure!(
            entry == chain.original_entry && kind as u32 == chain.certificate.kind,
            "GC certificate replay differs from canonical ordinary publication"
        );
        let last = chain.certificate.replacement;
        let bytes = read_gc_object_ref_in_view(region, region.storage_incarnation()?, last, false)?;
        let header = TxDataRecordHeader::from_bytes(&bytes[..24])?;
        ensure!(
            header.logical_id == entry.logical_id && header.version == entry.version,
            "GC relocation changed publication kind or logical version"
        );
        let mut redirected = entry;
        redirected.data_block = last.block;
        redirected.data_offset = last.offset;
        redirected.set_data_block_generation(last.generation)?;
        redirected.seal_crc32();
        validate_gc_record_blocks(region, redirected, bytes.len() - 24)?;
        chain.matched.store(true, Ordering::Relaxed);
        Ok(redirected)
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
    let mut result = RelocationIndex::default();
    for certificate in certificates {
        let initial = certificate.origin.initial;
        let key = (initial.object, initial.version);
        let raw = ordinary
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
