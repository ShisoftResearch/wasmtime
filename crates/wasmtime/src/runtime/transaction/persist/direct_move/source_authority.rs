//! Explicit own-payload provenance. Decoding this descriptor grants no source
//! capability: fresh moves rebind it to the actual selected bundle and bytes.
use super::*;
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::persist::gc_control::ChainMember;
use crate::runtime::vm::TxDataRecordHeader;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectMoveSourceAuthority {
    Ordinary(GcPublicationOrigin),
    SelectedCommittedMember {
        batch: ControlBatchId,
        member: ChainMember,
    },
}

impl DirectMoveSourceAuthority {
    pub(crate) fn publication(self) -> DirectPublicationKey {
        match self {
            Self::Ordinary(origin) => DirectPublicationKey {
                stream: origin.stream,
                transaction: origin.txid,
            },
            Self::SelectedCommittedMember { member, .. } => member.publication,
        }
    }

    pub(crate) fn ordinary(self) -> Option<GcPublicationOrigin> {
        match self {
            Self::Ordinary(origin) => Some(origin),
            _ => None,
        }
    }

    pub(super) fn validate(self, expected: GcObjectRecordRef, roles: u32) -> Result<()> {
        match self {
            Self::Ordinary(origin) => {
                origin.initial.validate()?;
                let o = origin.initial;
                ensure!(
                    origin.txid <= u32::MAX >> 1
                        && o.incarnation_high == expected.incarnation_high
                        && o.incarnation_low == expected.incarnation_low
                        && o.region == expected.region
                        && o.object == expected.object
                        && o.version == expected.version
                        && o.layout == expected.layout
                        && o.len == expected.len,
                    "moving ordinary authority changes original identity or shape"
                );
            }
            Self::SelectedCommittedMember { batch, member } => {
                member.validate()?;
                ensure!(
                    roles == MOVE_RETAINED_E && member.committed && member.reference == expected,
                    "selected moving source requires exact committed E-only membership"
                );
                ensure!(
                    batch.serial != 0 && batch.nonce != 0 && batch.scope == scope(expected),
                    "selected moving source batch/scope mismatch"
                );
            }
        }
        Ok(())
    }

    /// Called under source pins and real movement admission. The exact member
    /// comes from the current selected bundle; a prior descriptor is not reused
    /// as a fresh source capability after a move or an unchanged carry.
    pub(crate) fn selected_committed_member(
        selected: &ValidatedControlBundle,
        expected: GcObjectRecordRef,
        kind: u32,
        record: &[u8],
    ) -> Result<Self> {
        let member = *selected
            .chain_members()
            .find(|m| m.reference == expected)
            .context("E-only moving source lacks exact selected membership")?;
        if let Some(witness) = selected
            .moves()
            .find(|w| w.record().replacement == expected)
        {
            ensure!(
                witness.batch() == selected.id() && witness.record().kind == kind,
                "selected E moving witness differs from current source authority"
            );
        }
        let authority = Self::SelectedCommittedMember {
            batch: selected.id(),
            member,
        };
        authority.validate_fresh(selected, expected, kind, record)?;
        Ok(authority)
    }

    pub(super) fn validate_fresh(
        self,
        selected: &ValidatedControlBundle,
        expected: GcObjectRecordRef,
        kind: u32,
        record: &[u8],
    ) -> Result<()> {
        let Self::SelectedCommittedMember { batch, member } = self else {
            bail!("fresh selected source has ordinary authority");
        };
        self.validate(expected, MOVE_RETAINED_E)?;
        ensure!(
            batch == selected.id() && selected.chain_members().any(|m| *m == member),
            "moving source is not a member of the currently selected checkpoint"
        );
        ensure!(
            record.len() == expected.len as usize
                && crate::runtime::transaction::persist::gc_record_checksum(record)
                    == expected.checksum,
            "selected moving source immutable hash/length mismatch"
        );
        let outer = TxDataRecordHeader::from_bytes(&record[..24])?;
        let inner = crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(
            &record[24..],
        )?;
        let (_, object) = crate::runtime::vm::unpack_object_granule_id(outer.logical_id)?;
        ensure!(
            outer.role == 0
                && outer.kind as u32 == kind
                && object == expected.object
                && outer.version == expected.version
                && outer.type_info == expected.layout
                && inner.object_id == expected.object
                && inner.version == expected.version
                && inner.type_layout_id == expected.layout
                && super::super::gc_object_immutable_len(outer, inner)? == expected.len as usize,
            "selected moving source headers differ from exact member reference"
        );
        // The graph frame validator checks own identity/version/layout and all
        // value slots; the footer comparison binds original decision metadata.
        super::super::direct_move_graph::normalization_digest(record)?;
        let metadata = super::super::direct_chain_format::metadata(record)?
            .context("selected moving source lacks native metadata")?;
        ensure!(
            metadata.publication == member.publication
                && metadata.timestamp == member.timestamp
                && metadata.predecessor == member.predecessor,
            "selected moving source differs from member decision or ancestry"
        );
        Ok(())
    }

    pub(super) fn encode(self, bytes: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Ordinary(origin) => {
                put32(bytes, 0);
                put32(bytes, 0);
                for n in [
                    origin.stream,
                    origin.txid,
                    origin.final_log_block,
                    origin.final_log_generation,
                    origin.final_log_sequence,
                    origin.final_log_entry,
                ] {
                    put32(bytes, n);
                }
                put64(bytes, origin.publication_ordinal);
                bytes.extend_from_slice(&origin.initial.encode());
            }
            Self::SelectedCommittedMember { batch, member } => {
                put32(bytes, 1);
                put32(bytes, 0);
                put64(bytes, batch.scope.incarnation_high);
                put64(bytes, batch.scope.incarnation_low);
                put32(bytes, batch.scope.region);
                put64(bytes, batch.serial);
                put64(bytes, batch.nonce);
                bytes.extend_from_slice(&member.encode()?);
            }
        }
        Ok(())
    }

    pub(super) fn decode(r: &mut Wire<'_>, len: usize) -> Result<Self> {
        let tag = r.u32()?;
        ensure!(r.u32()? == 0, "moving authority reserved word is nonzero");
        match tag {
            0 => {
                ensure!(
                    len == DirectMoveRecord::ORDINARY_ENCODED_LEN,
                    "ordinary moving record length mismatch"
                );
                Ok(Self::Ordinary(GcPublicationOrigin {
                    stream: r.u32()?,
                    txid: r.u32()?,
                    final_log_block: r.u32()?,
                    final_log_generation: r.u32()?,
                    final_log_sequence: r.u32()?,
                    final_log_entry: r.u32()?,
                    publication_ordinal: r.u64()?,
                    initial: GcObjectRecordRef::decode(r.take(64)?)?,
                }))
            }
            1 => {
                ensure!(
                    len == DirectMoveRecord::SELECTED_MEMBER_ENCODED_LEN,
                    "selected moving record length mismatch"
                );
                let batch = ControlBatchId {
                    scope: ControlScope {
                        incarnation_high: r.u64()?,
                        incarnation_low: r.u64()?,
                        region: r.u32()?,
                    },
                    serial: r.u64()?,
                    nonce: r.u64()?,
                };
                Ok(Self::SelectedCommittedMember {
                    batch,
                    member: ChainMember::decode(r.take(ChainMember::ENCODED_LEN)?)?,
                })
            }
            _ => bail!("unknown moving source authority tag"),
        }
    }
}

pub(super) fn scope(reference: GcObjectRecordRef) -> ControlScope {
    ControlScope {
        incarnation_high: reference.incarnation_high,
        incarnation_low: reference.incarnation_low,
        region: reference.region,
    }
}
