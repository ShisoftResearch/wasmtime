//! Active GCRL2 physical redirects, captured before original bodies are read.
//!
//! Canonical ordinary identities and retained certificate chains are checked
//! from committed metadata. This stage still requires retained application LPs:
//! certificate-only winner reconstruction and certified prefix retirement are
//! separate work. No former relocation format is accepted.

use super::*;
use crate::runtime::transaction::persist::{
    GcCopyCertificate, GcCopyOriginIndex, GcObjectValidation, MAX_GC_COPY_INCREMENT,
};
use core::sync::atomic::{AtomicBool, Ordering};

/// One committed ordinary object/version and its optional latest copy. This is
/// metadata, not a validated body. Keep every version through global conflict
/// checks and floor observation, then materialize only selected reachable IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObjectCandidate {
    pub(crate) ordinary: copy_origins::OrdinaryCopyOrigin,
    pub(crate) certificate: Option<GcCopyCertificate>,
}

impl ObjectCandidate {
    fn selected_entry(&self) -> Result<TxLogEntry> {
        let mut entry = self.ordinary.entry;
        ensure!(
            entry.validate_crc32() && entry.role()? == TxLogEntryRole::TObjectPub,
            "invalid ordinary object candidate entry"
        );
        let (kind, _) = unpack_object_granule_id(entry.logical_id)?;
        if let Some(certificate) = self.certificate {
            certificate.validate()?;
            ensure!(
                kind as u32 == certificate.kind
                    && self
                        .ordinary
                        .bind(certificate.origin.initial, certificate.kind)?
                        == certificate.origin,
                "object candidate certificate differs from canonical ordinary publication"
            );
            entry.data_block = certificate.replacement.block;
            entry.data_offset = certificate.replacement.offset;
            entry.set_data_block_generation(certificate.replacement.generation)?;
            entry.seal_crc32();
        }
        Ok(entry)
    }

    /// Select the current address using metadata only, without probing allocation
    /// state or bytes at any original, intermediate or final object address.
    pub(crate) fn winner(&self) -> Result<RecoveryWinner> {
        let entry = self.selected_entry()?;
        Ok(RecoveryWinner {
            logical_id: entry.logical_id,
            version: entry.version,
            data_block: entry.data_block,
            data_offset: entry.data_offset,
        })
    }

    /// The caller routes the candidate to its original mapped-region index and
    /// calls this only for a selected reachable object (or applicable live proof).
    /// Missing bodies are errors; no old-version or certificate-origin fallback.
    pub(crate) fn validate_materialize(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<RecoveredObjectWinner> {
        ensure!(
            view.replay_incarnation()? == self.ordinary.publication.final_lp.incarnation,
            "object candidate storage incarnation mismatch"
        );
        let selected = self.selected_entry()?;
        let winner = self.winner()?;
        let (kind, object) = unpack_object_granule_id(winner.logical_id)?;
        if let Some(certificate) = self.certificate {
            // Validate the complete checksum with fixed-size range reads. The
            // proof binds both headers and every source block without retaining
            // an object-sized temporary during reachable-object admission.
            let mut validation =
                GcObjectValidation::from_reference(certificate.replacement, false)?;
            while !validation.step(view, MAX_GC_COPY_INCREMENT, 1)?.done {}
            let proof = validation.finish()?;
            let reference = proof.reference();
            ensure!(
                reference.object == object
                    && reference.version == winner.version
                    && proof.kind() == kind as u32
                    && proof.kind() == certificate.kind,
                "GC relocation changed publication kind or logical version"
            );
            let payload_len = usize::try_from(reference.len)?
                .checked_sub(size_of::<TxDataRecordHeader>())
                .context("GC object encoded length is shorter than its header")?;
            validate_gc_record_blocks(view, selected, payload_len)?;
        } else {
            ensure!(
                validate_entry_data_block(view, selected)?,
                "selected reachable ordinary object data is missing"
            );
        }
        validate_committed_entry(view, &DataChunkIndex, selected)?;
        let materialized = classify_object_winner(view, &DataChunkIndex, &winner, kind, object)?;
        // Validate the entire selected ordinary extent as well as its first
        // block. Classification supplies the checked object identity/length.
        validate_gc_record_blocks(view, selected, usize::try_from(materialized.record_len)?)?;
        Ok(materialized)
    }
}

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
    /// Enumerate all committed ordinary versions, including versions without a
    /// copy. No filtering by physical presence or liveness is performed here.
    pub(crate) fn candidates(&self) -> impl Iterator<Item = ObjectCandidate> + '_ {
        self.ordinary.iter().map(|(key, ordinary)| ObjectCandidate {
            ordinary: *ordinary,
            certificate: self.chains.get(key).map(|chain| chain.certificate),
        })
    }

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

pub(super) fn recover_relocations(
    view: &BlockRegionBackendView<'_>,
    region: u32,
) -> Result<RelocationIndex> {
    // Metadata-only discovery retains the complete certificate log sequence.
    // The normal replay discovery may summarize maintenance streams.
    let mut complete = discover_streams(view)?;
    let certificates = certificates::capture_copy_certificates(view, region, &complete)?;
    complete.retain(|stream| closed_cuts::is_application_log_stream(stream.stream_id));
    let ordinary = copy_origins::capture_copy_origins(view, region, &complete)?;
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
