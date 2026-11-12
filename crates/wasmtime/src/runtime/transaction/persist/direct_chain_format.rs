//! Offset-only immutable version metadata followed by a rebuildable cell.
//!
//! The application object frame retains its original payload length. A second
//! native frame follows it: 24 header bytes, 40 immutable metadata bytes, then
//! eight mutable cell bytes. GC hashes the object plus the first 64 auxiliary
//! bytes. The final cell never participates in a body/copy certificate.

use crate::prelude::*;
use crate::runtime::transaction::direct_address::{DIRECT_OBJECT_RECORD_FLAG, DirectRef};
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::object_heap::TxObjectHeader;
use crate::runtime::vm::TxDataRecordHeader;
use core::mem::size_of;

pub(crate) const CHAIN_RECORD_FLAG: u16 = 0x4000;
pub(crate) const AUX_IMMUTABLE_BYTES: usize = 64;
pub(crate) const AUX_ALLOCATION_BYTES: usize = 72;
pub(crate) const AUX_ROLE: u16 = 3;
const MAGIC: &[u8; 8] = b"TXCHAIN1";
const OUTER: usize = size_of::<TxDataRecordHeader>();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VersionMetadata {
    pub(crate) predecessor: u64,
    pub(crate) timestamp: u64,
    pub(crate) publication: DirectPublicationKey,
}

impl VersionMetadata {
    fn validate(self) -> Result<()> {
        ensure!(
            self.timestamp < u64::MAX,
            "invalid offset-version timestamp"
        );
        ensure!(
            self.publication.transaction <= u32::MAX >> 1,
            "invalid offset-version transaction"
        );
        ensure!(
            matches!(
                DirectRef::decode_durable(self.predecessor)?,
                DirectRef::Null | DirectRef::Persistent(_)
            ),
            "offset predecessor is not a physical reference"
        );
        Ok(())
    }
}

pub(crate) fn immutable_record_len(
    outer: TxDataRecordHeader,
    inner: TxObjectHeader,
) -> Result<usize> {
    let object = OUTER
        .checked_add(outer.payload_len as usize)
        .context("offset record length overflow")?;
    ensure!(
        inner.record_len == u64::from(outer.payload_len),
        "offset object length mismatch"
    );
    if inner.flags & CHAIN_RECORD_FLAG != 0 {
        ensure!(
            inner.flags & DIRECT_OBJECT_RECORD_FLAG != 0,
            "version chain requires direct references"
        );
        object
            .checked_add(AUX_IMMUTABLE_BYTES)
            .context("offset bundle length overflow")
    } else {
        Ok(object)
    }
}

fn frame(record: &[u8]) -> Result<(TxDataRecordHeader, TxObjectHeader, usize)> {
    ensure!(
        record.len() >= OUTER + size_of::<TxObjectHeader>(),
        "truncated offset object frame"
    );
    let outer = TxDataRecordHeader::from_bytes(&record[..OUTER])?;
    let inner = TxObjectHeader::read_from_prefix(&record[OUTER..])?;
    let object = OUTER
        .checked_add(outer.payload_len as usize)
        .context("offset frame overflow")?;
    ensure!(object <= record.len(), "truncated offset object payload");
    Ok((outer, inner, object))
}

fn encode_aux(
    outer: TxDataRecordHeader,
    value: VersionMetadata,
) -> Result<[u8; AUX_ALLOCATION_BYTES]> {
    value.validate()?;
    let header = TxDataRecordHeader {
        payload_len: 48,
        role: AUX_ROLE,
        ..outer
    };
    let mut bytes = [0; AUX_ALLOCATION_BYTES];
    bytes[..OUTER].copy_from_slice(&header.as_bytes());
    bytes[24..32].copy_from_slice(MAGIC);
    bytes[32..40].copy_from_slice(&value.predecessor.to_le_bytes());
    bytes[40..48].copy_from_slice(&value.timestamp.to_le_bytes());
    bytes[48..56].copy_from_slice(&value.publication.as_raw().to_le_bytes());
    let crc = crc32fast::hash(&bytes[..56]);
    bytes[56..60].copy_from_slice(&crc.to_le_bytes());
    Ok(bytes)
}

pub(crate) fn encode_version_record(
    mut object: Vec<u8>,
    value: VersionMetadata,
) -> Result<Vec<u8>> {
    let (outer, mut inner, end) = frame(&object)?;
    ensure!(
        end == object.len(),
        "offset version source already has an auxiliary frame"
    );
    ensure!(
        outer.role == 0,
        "offset version source is not an object publication"
    );
    inner.flags |= DIRECT_OBJECT_RECORD_FLAG | CHAIN_RECORD_FLAG;
    object[OUTER..OUTER + size_of::<TxObjectHeader>()].copy_from_slice(&inner.as_bytes());
    object.extend_from_slice(&encode_aux(outer, value)?);
    Ok(object)
}

pub(crate) fn metadata(record: &[u8]) -> Result<Option<VersionMetadata>> {
    let (outer, inner, end) = frame(record)?;
    if inner.flags & CHAIN_RECORD_FLAG == 0 {
        return Ok(None);
    }
    let immutable = immutable_record_len(outer, inner)?;
    ensure!(
        record.len() == immutable || record.len() == immutable + 8,
        "invalid offset bundle framing"
    );
    let aux = &record[end..];
    Ok(Some(metadata_from_aux(outer, aux)?))
}

pub(crate) fn metadata_from_aux(outer: TxDataRecordHeader, aux: &[u8]) -> Result<VersionMetadata> {
    ensure!(
        aux.len() >= AUX_IMMUTABLE_BYTES,
        "truncated offset metadata"
    );
    let header = TxDataRecordHeader::from_bytes(&aux[..OUTER])?;
    ensure!(
        header.role == AUX_ROLE
            && header.payload_len == 48
            && header.logical_id == outer.logical_id
            && header.version == outer.version
            && header.kind == outer.kind
            && header.type_info == outer.type_info,
        "offset metadata owner mismatch"
    );
    ensure!(
        &aux[24..32] == MAGIC && aux[60..64] == [0; 4],
        "invalid offset metadata envelope"
    );
    ensure!(
        crc32fast::hash(&aux[..56]) == u32::from_le_bytes(aux[56..60].try_into().unwrap()),
        "offset metadata checksum mismatch"
    );
    let value = VersionMetadata {
        predecessor: u64::from_le_bytes(aux[32..40].try_into().unwrap()),
        timestamp: u64::from_le_bytes(aux[40..48].try_into().unwrap()),
        publication: DirectPublicationKey::from_raw(u64::from_le_bytes(
            aux[48..56].try_into().unwrap(),
        )),
    };
    value.validate()?;
    Ok(value)
}

pub(crate) fn replace_metadata(record: &mut [u8], value: VersionMetadata) -> Result<()> {
    ensure!(
        metadata(record)?.is_some(),
        "record has no offset version metadata"
    );
    let (outer, _, end) = frame(record)?;
    record[end..end + AUX_IMMUTABLE_BYTES]
        .copy_from_slice(&encode_aux(outer, value)?[..AUX_IMMUTABLE_BYTES]);
    Ok(())
}

/// Copy immutable certificate bytes and create a fresh zero-valued live cell.
pub(crate) fn allocation_from_immutable(record: &[u8]) -> Result<Vec<u8>> {
    let (_, inner, _) = frame(record)?;
    let mut result = record.to_vec();
    if inner.flags & CHAIN_RECORD_FLAG != 0 {
        ensure!(
            metadata(record)?.is_some(),
            "missing offset version metadata"
        );
        let (outer, _, _) = frame(record)?;
        ensure!(
            record.len() == immutable_record_len(outer, inner)?,
            "copy source includes a mutable cell"
        );
        result.extend_from_slice(&0_u64.to_le_bytes());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object() -> Vec<u8> {
        let inner = TxObjectHeader {
            record_len: 32,
            object_id: 0,
            version: 1,
            kind: 0,
            flags: 0,
            type_layout_id: 1,
        };
        let outer = TxDataRecordHeader {
            logical_id: 5 << 60,
            version: 1,
            kind: 5,
            role: 0,
            payload_len: 32,
            type_info: 1,
        };
        [outer.as_bytes().as_slice(), inner.as_bytes().as_slice()].concat()
    }

    #[test]
    fn mutable_cell_is_outside_immutable_version_certificate() -> Result<()> {
        let value = VersionMetadata {
            predecessor: 0,
            timestamp: 3,
            publication: DirectPublicationKey {
                stream: 7,
                transaction: 1,
            },
        };
        let mut allocation = encode_version_record(object(), value)?;
        let immutable_len = allocation.len() - 8;
        let checksum = crc32fast::hash(&allocation[..immutable_len]);
        allocation[immutable_len..].copy_from_slice(&0x1234_u64.to_le_bytes());
        assert_eq!(metadata(&allocation)?, Some(value));
        assert_eq!(crc32fast::hash(&allocation[..immutable_len]), checksum);
        let copy = allocation_from_immutable(&allocation[..immutable_len])?;
        assert_eq!(&copy[immutable_len..], &[0; 8]);
        assert_eq!(metadata(&copy)?, Some(value));
        allocation[immutable_len - 16] ^= 1;
        assert!(metadata(&allocation).is_err());
        Ok(())
    }
}
