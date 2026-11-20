//! Exact retained physical membership. These records are selected-checkpoint
//! authority, never ordinary LPs or permission to expose aborted payloads.
use super::*;
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::persist::GcObjectRecordRef;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ChainMember {
    pub(crate) reference: GcObjectRecordRef,
    pub(crate) publication: DirectPublicationKey,
    pub(crate) timestamp: u64,
    pub(crate) predecessor: u64,
    pub(crate) committed: bool,
    /// False denotes detached historical E storage, not a live-chain root.
    pub(crate) current_chain: bool,
}
impl ChainMember {
    pub(crate) const ENCODED_LEN: usize = 104;
    pub(crate) fn validate(&self) -> Result<()> {
        self.reference.validate()?;
        ensure!(
            self.reference.region == 0
                && self.timestamp > 0
                && self.timestamp < u64::MAX
                && self.publication.transaction <= u32::MAX >> 1,
            "invalid retained chain member identity or stamp"
        );
        ensure!(
            self.predecessor == 0
                || matches!(
                    crate::runtime::transaction::direct_address::DirectRef::decode_durable(
                        self.predecessor
                    )?,
                    crate::runtime::transaction::direct_address::DirectRef::Persistent(_)
                ),
            "retained chain predecessor is not physical"
        );
        ensure!(
            self.current_chain || (self.committed && self.predecessor == 0),
            "detached E member is aborted or has a live predecessor"
        );
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = b"GCCM0001".to_vec();
        bytes.extend_from_slice(&self.reference.encode());
        bytes.extend_from_slice(&self.publication.as_raw().to_le_bytes());
        bytes.extend_from_slice(&self.timestamp.to_le_bytes());
        bytes.extend_from_slice(&self.predecessor.to_le_bytes());
        bytes.extend_from_slice(
            &(u32::from(self.committed) | (u32::from(self.current_chain) << 1)).to_le_bytes(),
        );
        bytes.extend_from_slice(&0u32.to_le_bytes());
        Ok(bytes)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == Self::ENCODED_LEN
                && &bytes[..8] == b"GCCM0001"
                && bytes[100..] == [0; 4],
            "invalid retained chain member framing"
        );
        let flags = u32::from_le_bytes(bytes[96..100].try_into().unwrap());
        ensure!(flags & !3 == 0, "unknown retained chain member role");
        let value = Self {
            reference: GcObjectRecordRef::decode(&bytes[8..72])?,
            publication: DirectPublicationKey::from_raw(u64::from_le_bytes(
                bytes[72..80].try_into().unwrap(),
            )),
            timestamp: u64::from_le_bytes(bytes[80..88].try_into().unwrap()),
            predecessor: u64::from_le_bytes(bytes[88..96].try_into().unwrap()),
            committed: flags & 1 != 0,
            current_chain: flags & 2 != 0,
        };
        value.validate()?;
        Ok(value)
    }
}

impl ChainMember {
    /// Synchronous checkpoint preparation under the final capture barrier.
    /// Native planning authenticates outcomes; hashing adds no ordinary origin.
    /// Each ranged read is bounded, but this whole inventory is not a GC slice.
    #[cfg(not(feature = "transaction-address-offset"))]
    pub(crate) fn capture(
        _recovered: &crate::runtime::vm::RecoveredRegion,
        _reader: &crate::runtime::transaction::persist::GcPageReader,
        _live: &BTreeSet<u64>,
    ) -> Result<Vec<Self>> {
        bail!("retained chain membership requires offset addressing")
    }
    /// Synchronous checkpoint preparation under the final capture barrier.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn capture(
        recovered: &crate::runtime::vm::RecoveredRegion,
        reader: &crate::runtime::transaction::persist::GcPageReader,
        live: &BTreeSet<u64>,
    ) -> Result<Vec<Self>> {
        use crate::runtime::transaction::commit_record::CommitState;
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::runtime::transaction::object_heap::TxObjectHeader;
        use crate::runtime::transaction::persist::{
            direct_chain_recovery, gc_object_immutable_len,
        };
        use crate::runtime::vm::TxDataRecordHeader;
        let plan = direct_chain_recovery::plan(recovered, reader)?;
        let mut outcomes = BTreeMap::new();
        for publication in &plan.publications {
            let committed = match publication.outcome.state() {
                CommitState::Committed(_) => true,
                CommitState::Aborted => false,
                CommitState::Pending => bail!("checkpoint chain member outcome is still pending"),
            };
            for &raw in &publication.members {
                outcomes.insert(raw, committed);
            }
        }
        reader.with_region_view(0, |view| {
            ensure!(
                view.storage_incarnation()? == plan.incarnation,
                "chain checkpoint source incarnation changed"
            );
            let mut members = Vec::new();
            for version in plan.versions.iter().filter(|v| live.contains(&v.object)) {
                let DirectRef::Persistent(reference) = DirectRef::decode_durable(version.raw)?
                else {
                    unreachable!()
                };
                let at = usize::try_from(reference.file_offset())?;
                let prefix = view.read(at, 56)?;
                let outer = TxDataRecordHeader::from_bytes(&prefix[..24])?;
                let inner = TxObjectHeader::read_from_prefix(&prefix[24..])?;
                let len = gc_object_immutable_len(outer, inner)?;
                let block = u32::try_from(at / view.block_size())?;
                let meta = view.block_meta(block)?;
                ensure!(
                    meta.generation == reference.generation(),
                    "chain checkpoint generation changed"
                );
                let mut crc = crc32fast::Hasher::new();
                let skip = crate::runtime::transaction::persist::gc_uncertified_payload(&outer);
                let mut read = 0;
                while read < len {
                    let count = (len - read).min(4096);
                    crate::runtime::transaction::persist::gc_certify_bytes(
                        &mut crc,
                        read,
                        &view.read(at + read, count)?,
                        skip.as_ref(),
                    );
                    read += count;
                }
                let member = Self {
                    reference: GcObjectRecordRef {
                        incarnation_high: plan.incarnation.high,
                        incarnation_low: plan.incarnation.low,
                        region: 0,
                        chunk: meta.chunk_start,
                        block,
                        generation: reference.generation(),
                        offset: u32::try_from(at % view.block_size())?,
                        len: u32::try_from(len)?,
                        object: version.object,
                        version: version.version,
                        layout: version.layout,
                        checksum: crc.finalize(),
                    },
                    publication: version.metadata.publication,
                    timestamp: version.metadata.timestamp,
                    predecessor: version.metadata.predecessor,
                    committed: *outcomes
                        .get(&version.raw)
                        .context("checkpoint chain member lacks outcome")?,
                    current_chain: version.current_chain,
                };
                member.validate()?;
                members.push(member);
            }
            Ok(members)
        })
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn normalized(
        reader: &crate::runtime::transaction::persist::GcPageReader,
        records: &[super::super::direct_move::DirectMoveRecord],
    ) -> Result<Vec<Self>> {
        reader.with_region_view(0, |view| {
            records
                .iter()
                .map(|record| {
                    let r = record.replacement;
                    let at = r.block as usize * view.block_size() + r.offset as usize;
                    let prefix = view.read(at, 56)?;
                    let outer = crate::runtime::vm::TxDataRecordHeader::from_bytes(&prefix[..24])?;
                    let inner =
                        crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(
                            &prefix[24..],
                        )?;
                    let len = super::super::gc_object_immutable_len(outer, inner)?;
                    ensure!(
                        len == r.len as usize,
                        "normalized member reference length mismatch"
                    );
                    let metadata = super::super::direct_chain_format::metadata_from_aux(
                        outer,
                        &view.read(at + len - 64, 64)?,
                    )?;
                    ensure!(
                        metadata.predecessor == 0,
                        "normalized member retains an unselected predecessor"
                    );
                    let member = Self {
                        reference: r,
                        publication: metadata.publication,
                        timestamp: metadata.timestamp,
                        predecessor: 0,
                        committed: true,
                        current_chain: record.roles & super::super::direct_move::MOVE_CURRENT != 0,
                    };
                    member.validate()?;
                    Ok(member)
                })
                .collect()
        })
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;

    fn member() -> ChainMember {
        ChainMember {
            reference: GcObjectRecordRef {
                incarnation_high: 11,
                incarnation_low: 22,
                region: 0,
                chunk: 1,
                block: 1,
                generation: 7,
                offset: 28,
                len: 120,
                object: 3,
                version: 1,
                layout: 1,
                checksum: 0x12345678,
            },
            publication: DirectPublicationKey {
                stream: 7,
                transaction: 1,
            },
            timestamp: 9,
            predecessor: 0,
            committed: true,
            current_chain: true,
        }
    }

    #[test]
    fn terminal_outcomes_and_detached_e_roles_round_trip_exactly() -> Result<()> {
        for (committed, current_chain) in [(true, true), (false, true), (true, false)] {
            let mut member = member();
            member.committed = committed;
            member.current_chain = current_chain;
            let encoded = member.encode()?;
            assert_eq!(encoded.len(), ChainMember::ENCODED_LEN);
            assert_eq!(ChainMember::decode(&encoded)?, member);
        }
        let mut member = member();
        member.predecessor = PersistentDirectRef::new(16384, 8191)?.as_raw();
        assert_eq!(ChainMember::decode(&member.encode()?)?, member);
        member.current_chain = false;
        assert!(member.encode().is_err());
        member.predecessor = 0;
        member.committed = false;
        assert!(member.encode().is_err());
        Ok(())
    }

    #[test]
    fn member_framing_unknown_roles_and_invalid_metadata_are_rejected() -> Result<()> {
        let encoded = member().encode()?;
        for index in [0, 99, 100] {
            let mut bytes = encoded.clone();
            bytes[index] ^= 0x80;
            assert!(ChainMember::decode(&bytes).is_err());
        }
        assert!(ChainMember::decode(&encoded[..encoded.len() - 1]).is_err());
        for timestamp in [0, u64::MAX] {
            let mut invalid = member();
            invalid.timestamp = timestamp;
            assert!(invalid.encode().is_err());
        }
        let mut invalid = member();
        invalid.publication.transaction = u32::MAX;
        assert!(invalid.encode().is_err());
        Ok(())
    }
}
