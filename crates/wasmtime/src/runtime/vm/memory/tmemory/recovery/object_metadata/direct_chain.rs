//! Export canonical committed-member authority without probing retired bodies.
#![allow(dead_code)]
use super::*;
use crate::runtime::transaction::direct_address::PersistentDirectRef;
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::persist::GcObjectRecordRef;
use crate::runtime::transaction::persist::direct_chain_recovery::CommittedDirectChainSource;

fn raw(block: u32, offset: u32, generation: u32) -> Result<u64> {
    ensure!(
        (offset as usize) < BLOCK_SIZE,
        "chain source offset outside block"
    );
    let absolute = u64::from(block)
        .checked_mul(BLOCK_SIZE as u64)
        .and_then(|n| n.checked_add(u64::from(offset)))
        .context("chain source offset overflow")?;
    Ok(PersistentDirectRef::new(absolute, generation)?.as_raw())
}

fn reference_raw(reference: GcObjectRecordRef) -> Result<u64> {
    ensure!(
        reference.region == 0,
        "chain recovery requires region-local sources"
    );
    raw(reference.block, reference.offset, reference.generation)
}

impl RecoveredObjectMetadata {
    /// One selected physical source per canonical object/version, including old
    /// versions. Only groups() may choose between ordinary and selected GC
    /// evidence. Auxiliary bytes never construct or extend this authority.
    /// Exact older certified addresses are exclusions, not new aborted tails.
    pub(crate) fn direct_chain_sources(&self) -> Result<Vec<CommittedDirectChainSource>> {
        ensure!(
            self.regions.len() <= 1
                && self
                    .regions
                    .iter()
                    .all(|r| r.index == 0 && r.byte_base == 0),
            "chain recovery requires a single native region"
        );
        let groups = self.groups()?;
        let mut observed_sources = BTreeMap::<(u64, u32), BTreeSet<u64>>::new();
        for observed in self.regions.iter().flat_map(|region| &region.candidates) {
            let sources = observed_sources.entry(observed.key()?).or_default();
            if let Some(origin) = observed.ordinary_origin() {
                sources.insert(raw(
                    origin.entry.data_block,
                    origin.entry.data_offset,
                    origin.entry.data_block_generation(),
                )?);
            }
            if let Some(certificate) = observed.certificate() {
                for reference in [
                    certificate.origin.initial,
                    certificate.expected,
                    certificate.replacement,
                ] {
                    sources.insert(reference_raw(reference)?);
                }
            }
            #[cfg(feature = "transaction-gc-offset-moving")]
            if let Some(witness) = observed.moving_witness() {
                let record = witness.record();
                for reference in [record.expected, record.replacement] {
                    sources.insert(reference_raw(reference)?);
                }
                if let Some(origin) = record.authority.ordinary() {
                    sources.insert(reference_raw(origin.initial)?);
                }
            }
        }
        let mut result = Vec::with_capacity(groups.len());
        for ((object, version), (_, candidate)) in groups {
            let winner = candidate.winner()?; // validates private selected_entry
            let validation = candidate.validation_reference();
            let (publication, generation, incarnation) =
                if let Some(origin) = candidate.ordinary_origin() {
                    (
                        DirectPublicationKey {
                            stream: origin.publication.final_lp.stream,
                            transaction: origin.publication.txid,
                        },
                        validation.map_or(origin.entry.data_block_generation(), |r| r.generation),
                        origin.publication.final_lp.incarnation,
                    )
                } else {
                    let reference =
                        validation.context("selected GC chain source lacks body reference")?;
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    let publication = candidate
                        .moving_witness()
                        .map(|w| w.record().authority.publication());
                    #[cfg(not(feature = "transaction-gc-offset-moving"))]
                    let publication = None;
                    let publication = publication
                        .or_else(|| {
                            candidate.certificate().map(|c| DirectPublicationKey {
                                stream: c.origin.stream,
                                transaction: c.origin.txid,
                            })
                        })
                        .context("selected chain source lacks committed member authority")?;
                    (
                        publication,
                        reference.generation,
                        crate::runtime::vm::StorageIncarnation {
                            high: reference.incarnation_high,
                            low: reference.incarnation_low,
                        },
                    )
                };
            let selected = raw(winner.data_block, winner.data_offset, generation)?;
            let (domain, _) = unpack_object_granule_id(winner.logical_id)?;
            let mut superseded = observed_sources
                .remove(&(object, version))
                .unwrap_or_default();
            superseded.remove(&selected);
            result.push(CommittedDirectChainSource {
                incarnation,
                raw: selected,
                object,
                version,
                kind: domain as u16,
                publication,
                validation,
                superseded: superseded.into_iter().collect(),
            });
        }
        Ok(result)
    }
}
