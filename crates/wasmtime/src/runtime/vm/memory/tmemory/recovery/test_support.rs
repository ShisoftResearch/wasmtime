//! Test-only encodings. No resolver, repair pass, implicit target allocation,
//! publication proof or recovery capability is provided by this module.
use super::*;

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
        if cfg!(feature = "transaction-address-offset") {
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
    if !cfg!(feature = "transaction-address-offset") {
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
