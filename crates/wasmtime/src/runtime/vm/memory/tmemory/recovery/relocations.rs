//! Active GCRL2 physical redirects, captured before original bodies are read.
//!
//! Canonical ordinary identities and retained certificate chains are checked
//! from committed metadata. Active replay still requires retained application
//! LPs. The inactive candidate API also accepts opaque selected-control witnesses;
//! it grants neither prefix retirement nor production control activation.
//! No former relocation format is accepted.

use super::*;
use crate::runtime::transaction::persist::{
    GcCopyCertificate, GcCopyOriginIndex, GcCopyScope, GcObjectValidation, MAX_GC_COPY_INCREMENT,
};
use crate::runtime::vm::pack_object_granule_id;
use core::sync::atomic::{AtomicBool, Ordering};

mod canonical;
#[cfg(feature = "transaction-gc-offset-moving")]
mod member_moving;
pub(crate) use canonical::CanonicalCandidateCursor;

/// Publication authority is either a retained ordinary LP or a genuine witness
/// minted by selected-control validation. A physical descriptor is never proof
/// that an ordinary application transaction committed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateEvidence {
    #[cfg(feature = "transaction-gc-offset-moving")]
    Moving {
        witness: control::semantic::CarriedMovingWitness,
    },
    Ordinary {
        origin: copy_origins::OrdinaryCopyOrigin,
        certificate: Option<GcCopyCertificate>,
    },
    Carried {
        witness: control::semantic::CarriedCopyWitness,
        latest: GcCopyCertificate,
    },
}

/// Metadata only. Keep every version through conflict/floor validation, and
/// materialize only selected records. All evidence construction stays private.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObjectCandidate {
    evidence: CandidateEvidence,
}

impl ObjectCandidate {
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn from_moving(witness: control::semantic::CarriedMovingWitness) -> Result<Self> {
        let value = Self {
            evidence: CandidateEvidence::Moving { witness },
        };
        value.selected_entry()?;
        Ok(value)
    }
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn moving_witness(&self) -> Option<&control::semantic::CarriedMovingWitness> {
        match &self.evidence {
            CandidateEvidence::Moving { witness } => Some(witness),
            _ => None,
        }
    }
    pub(crate) fn validation_reference(
        &self,
    ) -> Option<crate::runtime::transaction::persist::GcObjectRecordRef> {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(w) = self.moving_witness() {
            return Some(w.record().replacement);
        }
        self.certificate().map(|c| c.replacement)
    }

    pub(crate) fn from_ordinary(
        origin: copy_origins::OrdinaryCopyOrigin,
        certificate: Option<GcCopyCertificate>,
    ) -> Result<Self> {
        let candidate = Self {
            evidence: CandidateEvidence::Ordinary {
                origin,
                certificate,
            },
        };
        candidate.selected_entry()?;
        Ok(candidate)
    }

    pub(crate) fn from_carried(witness: control::semantic::CarriedCopyWitness) -> Result<Self> {
        let candidate = Self {
            evidence: CandidateEvidence::Carried {
                witness,
                latest: *witness.certificate(),
            },
        };
        candidate.selected_entry()?;
        Ok(candidate)
    }

    /// Advance an authenticated carried/ordinary anchor by one genuinely
    /// committed suffix certificate. This never fabricates an ordinary LP and
    /// never reads any predecessor's possibly retired physical body.
    pub(crate) fn with_committed_successor(self, certificate: GcCopyCertificate) -> Result<Self> {
        certificate.validate()?;
        let previous = self
            .certificate()
            .context("GC successor has no authenticated copy anchor")?;
        if *previous == certificate {
            return Ok(self);
        }
        ensure!(
            certificate.origin == previous.origin
                && certificate.kind == previous.kind
                && certificate.serial > previous.serial
                && certificate.epoch >= previous.epoch
                && certificate.predecessor_serial == previous.serial
                && certificate.expected == previous.replacement,
            "GC copy successor differs from selected authenticated anchor"
        );
        let evidence = match self.evidence {
            #[cfg(feature = "transaction-gc-offset-moving")]
            CandidateEvidence::Moving { .. } => {
                bail!("copy successor cannot replace moving authority")
            }
            CandidateEvidence::Ordinary { origin, .. } => CandidateEvidence::Ordinary {
                origin,
                certificate: Some(certificate),
            },
            CandidateEvidence::Carried { witness, .. } => CandidateEvidence::Carried {
                witness,
                latest: certificate,
            },
        };
        let candidate = Self { evidence };
        candidate.selected_entry()?;
        Ok(candidate)
    }

    pub(crate) fn ordinary_origin(&self) -> Option<&copy_origins::OrdinaryCopyOrigin> {
        match &self.evidence {
            #[cfg(feature = "transaction-gc-offset-moving")]
            CandidateEvidence::Moving { .. } => None,
            CandidateEvidence::Ordinary { origin, .. } => Some(origin),
            CandidateEvidence::Carried { .. } => None,
        }
    }

    pub(crate) fn carried_witness(&self) -> Option<&control::semantic::CarriedCopyWitness> {
        match &self.evidence {
            #[cfg(feature = "transaction-gc-offset-moving")]
            CandidateEvidence::Moving { .. } => None,
            CandidateEvidence::Carried { witness, .. } => Some(witness),
            CandidateEvidence::Ordinary { .. } => None,
        }
    }

    pub(crate) fn certificate(&self) -> Option<&GcCopyCertificate> {
        match &self.evidence {
            #[cfg(feature = "transaction-gc-offset-moving")]
            CandidateEvidence::Moving { .. } => None,
            CandidateEvidence::Ordinary { certificate, .. } => certificate.as_ref(),
            CandidateEvidence::Carried { latest, .. } => Some(latest),
        }
    }

    pub(crate) fn region(&self) -> u32 {
        match &self.evidence {
            #[cfg(feature = "transaction-gc-offset-moving")]
            CandidateEvidence::Moving { witness } => witness.record().replacement.region,
            CandidateEvidence::Ordinary { origin, .. } => origin.region,
            CandidateEvidence::Carried { latest, .. } => latest.origin.initial.region,
        }
    }

    pub(crate) fn is_current_role(&self) -> bool {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(w) = self.moving_witness() {
            return w.record().roles
                & crate::runtime::transaction::persist::direct_move::MOVE_CURRENT
                != 0;
        }
        true
    }

    pub(crate) fn key(&self) -> Result<(u64, u32)> {
        let entry = self.selected_entry()?;
        Ok((unpack_object_granule_id(entry.logical_id)?.1, entry.version))
    }

    /// Join canonical identity before choosing a physical copy. Batch identities
    /// may differ; the original LP + ordinal + full initial ref may not. Keep
    /// references into the existing metadata instead of copying a whole map.
    pub(super) fn join<'a>(&'a self, other: &'a Self) -> Result<&'a Self> {
        self.selected_entry()?;
        other.selected_entry()?;
        let (object, version) = self.key()?;
        ensure!(
            (object, version) == other.key()?,
            "object candidate key mismatch"
        );
        #[cfg(feature = "transaction-gc-offset-moving")]
        if [self, other].into_iter().any(|candidate| candidate.moving_witness().is_some_and(|w|
            matches!(w.record().authority, crate::runtime::transaction::persist::direct_move::DirectMoveSourceAuthority::SelectedCommittedMember { .. }))) {
            return self.join_member_moving(other);
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(witness) = self.moving_witness().or_else(|| other.moving_witness()) {
            let record = witness.record();
            let origin = record
                .authority
                .ordinary()
                .context("ordinary moving reducer has member authority")?;
            for candidate in [self, other] {
                if let Some(raw) = candidate.ordinary_origin() {
                    ensure!(
                        raw.bind(origin.initial, record.kind)? == origin,
                        "moving candidate conflicts with ordinary origin"
                    );
                }
                if let Some(copy) = candidate.certificate() {
                    ensure!(
                        copy.origin == origin && copy.kind == record.kind,
                        "moving candidate conflicts with carried origin"
                    );
                }
                if let Some(moving) = candidate.moving_witness() {
                    ensure!(
                        moving.record().authority.ordinary() == Some(origin)
                            && moving.record().kind == record.kind,
                        "moving candidate canonical origin conflict"
                    );
                }
            }
            return match (self.moving_witness(), other.moving_witness()) {
                (Some(a), Some(b)) => {
                    if a.record().epoch == b.record().epoch {
                        ensure!(a.record() == b.record(), "conflicting moving epoch record");
                    }
                    Ok(if b.record().epoch > a.record().epoch {
                        other
                    } else {
                        self
                    })
                }
                (Some(_), None) => Ok(self),
                _ => Ok(other),
            };
        }
        match (self.ordinary_origin(), other.ordinary_origin()) {
            (Some(a), Some(b)) => ensure!(
                a == b,
                "distinct committed ordinary origins for object {object} version {version}"
            ),
            (Some(a), None) => {
                let b = other.certificate().expect("carried certificate");
                ensure!(
                    a.bind(b.origin.initial, b.kind)? == b.origin,
                    "distinct committed ordinary origins for object {object} version {version}"
                );
            }
            (None, Some(b)) => {
                let a = self.certificate().expect("carried certificate");
                ensure!(
                    b.bind(a.origin.initial, a.kind)? == a.origin,
                    "distinct committed ordinary origins for object {object} version {version}"
                );
            }
            (None, None) => {}
        }
        match (self.certificate(), other.certificate()) {
            (Some(a), Some(b)) => {
                ensure!(
                    a.origin == b.origin && a.kind == b.kind,
                    "distinct committed ordinary origins for object {object} version {version}"
                );
                if a.serial == b.serial {
                    ensure!(a == b, "conflicting GC copy certificate serial");
                }
                Ok(if b.serial > a.serial { other } else { self })
            }
            (None, Some(_)) => Ok(other),
            _ => Ok(self),
        }
    }

    /// An adapter for existing body validators ONLY. For carried evidence this
    /// entry is deliberately non-final (tx_meta=0): it cannot stand in for an
    /// application LP or be used to capture an OrdinaryCopyOrigin.
    fn selected_entry(&self) -> Result<TxLogEntry> {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(w) = self.moving_witness() {
            let r = w.record();
            r.validate()?;
            let domain = if r.kind == 6 {
                PackedGranuleDomain::TStruct
            } else {
                PackedGranuleDomain::TArray
            };
            let mut entry = TxLogEntry::new(
                pack_object_granule_id(domain, r.replacement.object)?,
                r.replacement.version,
                0,
                r.replacement.block,
                r.replacement.offset,
            );
            entry.set_data_block_generation(r.replacement.generation)?;
            entry.seal_crc32();
            return Ok(entry);
        }

        let mut entry = if let Some(origin) = self.ordinary_origin() {
            let entry = origin.entry;
            ensure!(
                entry.validate_crc32() && entry.role()? == TxLogEntryRole::TObjectPub,
                "invalid ordinary object candidate entry"
            );
            let (kind, _) = unpack_object_granule_id(entry.logical_id)?;
            ensure!(
                matches!(
                    kind,
                    PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray
                ),
                "ordinary candidate is not a typed object"
            );
            entry
        } else {
            let certificate = self.certificate().expect("carried certificate");
            let domain = match certificate.kind {
                6 => PackedGranuleDomain::TStruct,
                7 => PackedGranuleDomain::TArray,
                _ => bail!("invalid carried object kind"),
            };
            TxLogEntry::new(
                pack_object_granule_id(domain, certificate.origin.initial.object)?,
                certificate.origin.initial.version,
                0,
                certificate.replacement.block,
                certificate.replacement.offset,
            )
        };
        if let Some(certificate) = self.certificate() {
            certificate.validate()?;
            if let Some(origin) = self.ordinary_origin() {
                ensure!(
                    origin.bind(certificate.origin.initial, certificate.kind)?
                        == certificate.origin,
                    "object candidate certificate differs from canonical ordinary publication"
                );
            }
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

    /// Fixed-size selected-source description for incremental retained readers.
    /// This checks two headers and the extent head, not all span blocks or the
    /// copied-body checksum. Callers must finish those before exposing edges.
    pub(super) fn retained_header(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<(RecoveredObjectWinner, u32, u32)> {
        let entry = self.selected_entry()?;
        let selected = self.winner()?;
        let inc = view.storage_incarnation()?;
        let (high, low) = if let Some(origin) = self.ordinary_origin() {
            (
                origin.publication.final_lp.incarnation.high,
                origin.publication.final_lp.incarnation.low,
            )
        } else {
            let reference = self
                .validation_reference()
                .context("retained carried source missing authority")?;
            (reference.incarnation_high, reference.incarnation_low)
        };
        ensure!(
            (inc.high, inc.low) == (high, low),
            "retained source incarnation changed"
        );
        let meta = view.block_meta(entry.data_block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::ObjectData
                && meta.generation == entry.data_block_generation(),
            "retained selected body missing or reused"
        );
        let head = view.block_meta(meta.chunk_start)?;
        ensure!(
            head.is_active_or_sealed()?
                && head.kind()? == BlockKind::ObjectData
                && head.chunk_start == meta.chunk_start
                && head.generation == meta.generation
                && head.chunk_blocks == meta.chunk_blocks
                && head.chunk_blocks > 0,
            "retained source extent head mismatch"
        );
        ensure!(
            (entry.data_offset as usize) < view.block_size(),
            "retained source offset outside block"
        );
        let absolute = (entry.data_block as usize)
            .checked_mul(view.block_size())
            .and_then(|n| n.checked_add(entry.data_offset as usize))
            .context("retained source offset overflow")?;
        let prefix = view.read(absolute, 56)?;
        let outer = TxDataRecordHeader::from_bytes(&prefix[..24])?;
        let inner = TxObjectHeader::read_from_prefix(&prefix[24..])?;
        #[cfg(feature = "transaction-address-offset")]
        ensure!(
            inner.flags & crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                != 0,
            "recovered object uses the old non-direct record format"
        );
        let (domain, object) = unpack_object_granule_id(selected.logical_id)?;
        ensure!(
            outer.role()? == TxDataRecordRole::TObjectPub
                && outer.logical_id == selected.logical_id
                && outer.version == selected.version
                && outer.kind == domain as u16
                && outer.type_info == inner.type_layout_id
                && inner.object_id == object
                && inner.version == selected.version
                && object_domain_matches_object_kind(domain, inner.kind)
                && inner.record_len == u64::from(outer.payload_len)
                && inner.record_len >= 32,
            "retained selected source header mismatch"
        );
        TypeLayoutId::new(inner.type_layout_id).context("retained source has zero layout")?;
        let encoded_len =
            crate::runtime::transaction::persist::gc_object_immutable_len(outer, inner)?;
        #[cfg(feature = "transaction-address-offset")]
        let allocation_len = encoded_len
            .checked_add(crate::runtime::transaction::persist::direct_chain_format::AUX_ALLOCATION_BYTES
                - crate::runtime::transaction::persist::direct_chain_format::AUX_IMMUTABLE_BYTES)
            .context("retained bundle allocation overflow")?;
        #[cfg(not(feature = "transaction-address-offset"))]
        let allocation_len = encoded_len;
        let end = absolute
            .checked_add(allocation_len)
            .context("retained source end overflow")?;
        let extent_end = (meta.chunk_start as usize)
            .checked_add(meta.chunk_blocks as usize)
            .and_then(|n| n.checked_mul(view.block_size()))
            .context("retained extent end overflow")?;
        ensure!(
            end <= view.bytes_len() && end <= extent_end,
            "retained body exceeds mapped extent"
        );
        #[cfg(feature = "transaction-address-offset")]
        {
            use crate::runtime::transaction::persist::direct_chain_format::{
                AUX_IMMUTABLE_BYTES, metadata_from_aux,
            };
            metadata_from_aux(
                outer,
                &view.read(
                    absolute + encoded_len - AUX_IMMUTABLE_BYTES,
                    AUX_IMMUTABLE_BYTES,
                )?,
            )?;
        }
        if let Some(reference) = self.validation_reference() {
            ensure!(
                reference.region == self.region()
                    && reference.incarnation_high == inc.high
                    && reference.incarnation_low == inc.low
                    && reference.chunk == meta.chunk_start
                    && reference.block == entry.data_block
                    && reference.offset == entry.data_offset
                    && reference.generation == meta.generation
                    && reference.len as usize == encoded_len
                    && reference.layout == inner.type_layout_id,
                "retained certificate differs from selected source"
            );
        }
        Ok((
            RecoveredObjectWinner {
                object_id: object,
                version: selected.version,
                kind: inner.kind,
                type_layout_id: inner.type_layout_id,
                data_block: entry.data_block,
                data_offset: entry.data_offset,
                data_record_offset: absolute,
                record_len: inner.record_len,
            },
            meta.chunk_start,
            meta.chunk_blocks,
        ))
    }

    /// The caller routes the candidate to its original mapped-region index and
    /// calls this only for a selected reachable object (or applicable live proof).
    /// Missing bodies are errors; no old-version or certificate-origin fallback.
    pub(crate) fn validate_materialize(
        &self,
        view: &BlockRegionBackendView<'_>,
    ) -> Result<RecoveredObjectWinner> {
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.materialization_attempts,
                valid,
            )
        });
        ensure!(
            match self.ordinary_origin() {
                Some(origin) =>
                    view.replay_incarnation()? == origin.publication.final_lp.incarnation,
                None => {
                    let inc = view.replay_incarnation()?;
                    let initial = self
                        .validation_reference()
                        .expect("carried source authority");
                    inc.high == initial.incarnation_high && inc.low == initial.incarnation_low
                }
            },
            "object candidate storage incarnation mismatch"
        );
        let selected = self.selected_entry()?;
        let winner = self.winner()?;
        let (kind, object) = unpack_object_granule_id(winner.logical_id)?;
        if let Some(reference) = self.validation_reference() {
            // Validate the complete checksum with fixed-size range reads. The
            // proof binds both headers and every source block without retaining
            // an object-sized temporary during reachable-object admission.
            let mut validation = GcObjectValidation::from_reference(reference, false)?;
            while !validation.step(view, MAX_GC_COPY_INCREMENT, 1)?.done {}
            let proof = validation.finish()?;
            let reference = proof.reference();
            ensure!(
                reference.object == object
                    && reference.version == winner.version
                    && proof.kind() == kind as u32,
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
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.materialization_successes,
                valid,
            )
        });
        Ok(materialized)
    }
}

/// Check the union of observed evidence, including superseded/dead versions.
/// Self-contained suffixes may lack predecessors; every predecessor that IS
/// observed must agree, and two observed successors may not fork one serial.
/// This does not reconstruct or grant commitment to an unobserved certificate.
pub(super) fn validate_candidate_certificates<'a>(
    candidates: impl Iterator<Item = &'a ObjectCandidate>,
) -> Result<()> {
    let mut serials: BTreeMap<(GcCopyScope, u64), &GcCopyCertificate> = BTreeMap::new();
    let mut successors: BTreeMap<(GcCopyScope, u64), &GcCopyCertificate> = BTreeMap::new();
    for candidate in candidates {
        candidate.selected_entry()?;
        let Some(certificate) = candidate.certificate() else {
            continue;
        };
        let scope = GcCopyScope::of(certificate.origin.initial);
        if let Some(previous) = serials.insert((scope, certificate.serial), certificate) {
            ensure!(
                previous == certificate,
                "conflicting GC copy certificate serial"
            );
        }
        if certificate.predecessor_serial != 0 {
            if let Some(previous) =
                successors.insert((scope, certificate.predecessor_serial), certificate)
            {
                ensure!(previous == certificate, "forked GC copy successor");
            }
        }
    }
    let mut latest = BTreeMap::new();
    for ((scope, _), certificate) in &serials {
        let key = (
            *scope,
            certificate.origin.initial.object,
            certificate.origin.initial.version,
        );
        if let Some(previous) = latest.insert(key, *certificate) {
            let previous: &GcCopyCertificate = previous;
            ensure!(
                certificate.origin == previous.origin && certificate.kind == previous.kind,
                "distinct committed ordinary origins for equal object version"
            );
            ensure!(
                certificate.predecessor_serial >= previous.serial,
                "GC copy certificate bypasses an observed predecessor"
            );
        }
        if let Some(previous) = serials.get(&(*scope, certificate.predecessor_serial)) {
            ensure!(
                certificate.origin == previous.origin
                    && certificate.kind == previous.kind
                    && certificate.expected == previous.replacement,
                "GC copy predecessor belongs to a different origin, kind, or source"
            );
        }
    }
    Ok(())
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
            evidence: CandidateEvidence::Ordinary {
                origin: *ordinary,
                certificate: self.chains.get(key).map(|chain| chain.certificate),
            },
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
