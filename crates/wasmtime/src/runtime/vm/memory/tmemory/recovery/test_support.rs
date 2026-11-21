//! Test-only encodings. No resolver, repair pass, implicit target allocation,
//! publication proof or recovery capability is provided by this module.
use super::*;

/// Explicit new-format fixture allocation. Application framing is unchanged;
/// offset builds append the immutable auxiliary frame and a fresh zero cell.
/// The caller supplies the actual publication scope and predecessor word.
pub(super) fn object_allocation_record(
    record: Vec<u8>,
    stream: u32,
    transaction: u32,
    predecessor: u64,
    timestamp: u64,
) -> Vec<u8> {
    #[cfg(feature = "transaction-address-offset")]
    {
        assert!(timestamp > 0);
        crate::runtime::transaction::persist::direct_chain_format::encode_version_record(
            record,
            crate::runtime::transaction::persist::direct_chain_format::VersionMetadata {
                predecessor,
                timestamp,
                publication: crate::runtime::transaction::direct_chain::DirectPublicationKey {
                    stream,
                    transaction,
                },
            },
        )
        .unwrap()
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        let _ = (stream, transaction, predecessor, timestamp);
        record
    }
}

/// Certificate bytes are exactly the immutable bundle, never the live cell.
pub(super) fn immutable_object_record(allocation: &[u8]) -> &[u8] {
    #[cfg(feature = "transaction-address-offset")]
    {
        use crate::runtime::transaction::persist::direct_chain_format;
        let outer =
            TxDataRecordHeader::from_bytes(&allocation[..size_of::<TxDataRecordHeader>()]).unwrap();
        let inner =
            TxObjectHeader::read_from_prefix(&allocation[size_of::<TxDataRecordHeader>()..])
                .unwrap();
        assert!(direct_chain_format::metadata(allocation).unwrap().is_some());
        let len = direct_chain_format::immutable_record_len(outer, inner).unwrap();
        &allocation[..len]
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    allocation
}

/// Encode an explicit fixture outcome for an exact immutable member. The
/// caller supplies the decision from its publication scenario; auxiliary keys
/// and stamps alone never imply that a transaction committed. Authority still
/// requires publishing and validating the complete native control seal.
#[cfg(feature = "transaction-address-offset")]
pub(super) fn chain_member(
    reference: crate::runtime::transaction::persist::GcObjectRecordRef,
    immutable: &[u8],
    committed: bool,
    current_chain: bool,
) -> crate::runtime::transaction::persist::gc_control::ChainMember {
    use crate::runtime::transaction::persist::{direct_chain_format, gc_control::ChainMember};
    assert_eq!(immutable.len(), reference.len as usize);
    assert_eq!(crate::runtime::transaction::persist::gc_record_checksum(immutable), reference.checksum);
    let metadata = direct_chain_format::metadata(immutable)
        .unwrap()
        .expect("fixture member requires native chain metadata");
    let member = ChainMember {
        reference,
        publication: metadata.publication,
        timestamp: metadata.timestamp,
        predecessor: metadata.predecessor,
        committed,
        current_chain,
    };
    member.validate().unwrap();
    member
}

/// Explicit scalar-only draft header selection. Call before computing record
/// checksums or injecting malformed fields. Graph drafts use the shared reserve-
/// then-serialize builder, with caller-supplied exact referents, instead.
pub(super) fn scalar_object_body(bytes: &[u8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    #[cfg(feature = "transaction-address-offset")]
    {
        assert!(bytes.len() >= size_of::<crate::runtime::transaction::TxObjectHeader>());
        let flags = u16::from_le_bytes(bytes[22..24].try_into().unwrap())
            | crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG;
        bytes[22..24].copy_from_slice(&flags.to_le_bytes());
    }
    bytes
}

/// Explicit nullable scalar root draft; no referent is needed in either mode.
pub(super) fn null_root() -> Vec<u8> {
    vec![
        0;
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            16
        } else {
            8
        }
    ]
}

use super::super::block_region::{BlockRegionBackend, FileBackedMemoryBlockRegion};
use crate::runtime::transaction::persist::{
    DurableDataRecordPointer, test_support::encode_root_slots_for_test,
};
use crate::runtime::transaction::{
    ObjectId, ObjectPayload, ObjectValue, encode_object_record_for_test,
};

pub(super) trait FramingRegion: BlockRegionBackend {
    fn append_framing_data(&mut self, bytes: &[u8]) -> Result<super::super::DataRecordLocation>;
}
macro_rules! framing_region {
    ($ty:ty) => {
        impl FramingRegion for $ty {
            fn append_framing_data(
                &mut self,
                bytes: &[u8],
            ) -> Result<super::super::DataRecordLocation> {
                let cursor = self.stream_cursor(0x4000_0007);
                self.append_data_record(cursor, bytes)
            }
        }
    };
}
framing_region!(FileBackedMemoryBlockRegion);
framing_region!(VMemoryBlockRegion);

/// Data-only framing target, deliberately WITHOUT an object publication LP.
/// Caller explicitly requests this for decoded root facts/prefix checks, never
/// full graph recovery, liveness, or missing/dangling-referent fixtures.
pub(super) fn append_framing_only_root_target<R: FramingRegion>(
    region: &mut R,
    object: u64,
) -> Result<(ObjectId, DurableDataRecordPointer)> {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let body = scalar_object_body(&encode_object_record_for_test(
        object,
        1,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(0)]),
    )?);
    let logical = crate::runtime::vm::pack_object_granule_id(PackedGranuleDomain::TStruct, object)?;
    let record = TMemory::encode_publication_data_record(
        logical,
        1,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &body,
    )?;
    let record = object_allocation_record(record, 7, 1, 0, 1);
    let at = region.append_framing_data(&record)?;
    let generation = BlockRegionBackendView::new(region)
        .block_meta(at.data_block)?
        .generation;
    Ok((
        ObjectId {
            object_index: object,
        },
        DurableDataRecordPointer {
            chunk_start_block: at.chunk_start_block,
            data_block: at.data_block,
            data_offset: at.data_offset,
            data_block_generation: generation,
            durable_region_index: 0,
        },
    ))
}

/// Explicit metadata-only fixture, preserving absence of object LPs. TABLE
/// roots are ID words; OFFSET needs real data-only targets for prefix checks.
pub(super) fn framing_only_root_slots<R: FramingRegion>(
    region: &mut R,
    ids: &[Option<u64>],
) -> Result<Vec<u8>> {
    if !matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        return Ok(ids
            .iter()
            .flat_map(|id| id.map_or(0, |n| n + 1).to_le_bytes())
            .collect());
    }
    let mut slots = Vec::new();
    for id in ids {
        slots.push(
            id.map(|id| append_framing_only_root_target(region, id))
                .transpose()?,
        );
    }
    encode_root_slots_for_test(&slots)
}
