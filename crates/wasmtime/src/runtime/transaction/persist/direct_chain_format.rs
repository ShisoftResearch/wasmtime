//! Offset-only immutable version metadata followed by a rebuildable cell.
//!
//! The application object frame retains its original payload length. TXCHAIN2
//! adds an 80-byte auxiliary frame: 24 header bytes, 40 immutable metadata
//! bytes, and 16 reserved bytes. The aligned atomic cell lies inside that final
//! window. Only the first 64 auxiliary bytes participate in GC certificates.
//! Object references remain four-byte aligned; cell alignment is absolute.

use crate::prelude::*;
use crate::runtime::transaction::direct_address::{DIRECT_OBJECT_RECORD_FLAG, DirectRef};
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::object_heap::TxObjectHeader;
use crate::runtime::vm::TxDataRecordHeader;
use core::mem::size_of;

pub(crate) const CHAIN_RECORD_FLAG: u16 = 0x4000;
pub(crate) const AUX_IMMUTABLE_BYTES: usize = 64;
pub(crate) const AUX_RESERVED_BYTES: usize = 16;
pub(crate) const AUX_ALLOCATION_BYTES: usize = AUX_IMMUTABLE_BYTES + AUX_RESERVED_BYTES;
pub(crate) const AUX_ROLE: u16 = 3;
const MAGIC: &[u8; 8] = b"TXCHAIN2";
const OUTER: usize = size_of::<TxDataRecordHeader>();

/// Absolute cell address inside TXCHAIN2's reserved 16-byte window. Neither
/// the record nor its auxiliary frame needs eight-byte alignment. All callers
/// must separately authenticate the complete 80-byte auxiliary allocation.
pub(crate) fn forward_cell_offset(aux_base: usize) -> Result<usize> {
    ensure!(
        aux_base % 4 == 0,
        "offset auxiliary frame is not four-byte aligned"
    );
    let immutable_end = aux_base
        .checked_add(AUX_IMMUTABLE_BYTES)
        .context("offset immutable extent overflow")?;
    let cell = immutable_end
        .checked_add(7)
        .context("offset atomic cell alignment overflow")?
        & !7;
    let cell_end = cell
        .checked_add(8)
        .context("offset atomic cell extent overflow")?;
    let allocation_end = aux_base
        .checked_add(AUX_ALLOCATION_BYTES)
        .context("offset auxiliary allocation overflow")?;
    ensure!(
        cell_end <= allocation_end,
        "offset atomic cell exceeds reserved window"
    );
    Ok(cell)
}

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
        payload_len: 56,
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
    ensure!(end % 4 == 0, "offset object frame is not four-byte aligned");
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
        record.len() == immutable
            || record.len()
                == end
                    .checked_add(AUX_ALLOCATION_BYTES)
                    .context("offset allocation length overflow")?,
        "invalid offset bundle framing"
    );
    let aux = &record[end..];
    Ok(Some(metadata_from_aux(outer, aux)?))
}

pub(crate) fn metadata_from_aux(outer: TxDataRecordHeader, aux: &[u8]) -> Result<VersionMetadata> {
    ensure!(
        aux.len() == AUX_IMMUTABLE_BYTES || aux.len() == AUX_ALLOCATION_BYTES,
        "invalid offset metadata extent"
    );
    let header = TxDataRecordHeader::from_bytes(&aux[..OUTER])?;
    ensure!(
        header.role == AUX_ROLE
            && header.payload_len == 56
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

/// Copy immutable certificate bytes and zero the entire reserved window.
/// Placement can change alignment, so never carry an old cell or its padding.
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
        result.resize(
            record
                .len()
                .checked_add(AUX_RESERVED_BYTES)
                .context("offset copy allocation overflow")?,
            0,
        );
    }
    Ok(result)
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;

    fn object(payload: usize) -> Vec<u8> {
        let len = size_of::<TxObjectHeader>() + payload;
        let inner = TxObjectHeader {
            record_len: len as u64,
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
            payload_len: len as u32,
            type_info: 1,
        };
        let mut record = [outer.as_bytes().as_slice(), inner.as_bytes().as_slice()].concat();
        record.resize(OUTER + len, 0);
        record
    }

    fn value() -> VersionMetadata {
        VersionMetadata {
            predecessor: 0,
            timestamp: 3,
            publication: DirectPublicationKey {
                stream: 7,
                transaction: 1,
            },
        }
    }

    fn reseal_aux(aux: &mut [u8]) {
        let crc = crc32fast::hash(&aux[..56]);
        aux[56..60].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn atomic_cell_is_aligned_without_aligning_object_references() -> Result<()> {
        for payload in [0, 20] {
            for base in [0usize, 4] {
                let mut allocation = encode_version_record(object(payload), value())?;
                let (outer, inner, aux_at) = frame(&allocation)?;
                let immutable = immutable_record_len(outer, inner)?;
                assert_eq!(allocation.len(), aux_at + 80);
                let absolute_cell = forward_cell_offset(base + aux_at)?;
                let relative_cell = absolute_cell - base;
                assert_eq!(absolute_cell % 8, 0);
                assert!(relative_cell >= immutable);
                assert!(relative_cell + 8 <= allocation.len());
                assert_eq!(
                    absolute_cell - (base + aux_at),
                    if (base + aux_at) % 8 == 0 { 64 } else { 68 }
                );
                let checksum = crc32fast::hash(&allocation[..immutable]);
                allocation[relative_cell..relative_cell + 8]
                    .copy_from_slice(&0x1234_u64.to_le_bytes());
                assert_eq!(metadata(&allocation)?, Some(value()));
                assert_eq!(metadata(&allocation[..immutable])?, Some(value()));
                assert_eq!(crc32fast::hash(&allocation[..immutable]), checksum);
                let copy = allocation_from_immutable(&allocation[..immutable])?;
                assert_eq!(&copy[immutable..], &[0; 16]);
                assert_eq!(metadata(&copy)?, Some(value()));
                assert!(allocation_from_immutable(&allocation).is_err());
                allocation[immutable - 16] ^= 1;
                assert!(metadata(&allocation).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn mutable_reserved_window_does_not_enter_metadata_replacement_or_checksum() -> Result<()> {
        let mut allocation = encode_version_record(object(20), value())?;
        let (outer, inner, _) = frame(&allocation)?;
        let immutable = immutable_record_len(outer, inner)?;
        allocation[immutable..].fill(0xa5);
        let changed = VersionMetadata {
            timestamp: 4,
            ..value()
        };
        replace_metadata(&mut allocation, changed)?;
        assert_eq!(metadata(&allocation)?, Some(changed));
        assert_eq!(&allocation[immutable..], &[0xa5; 16]);
        let copy = allocation_from_immutable(&allocation[..immutable])?;
        assert_eq!(metadata(&copy)?, Some(changed));
        assert_eq!(&copy[immutable..], &[0; 16]);
        Ok(())
    }

    #[test]
    fn old_magic_old_payload_and_old_allocation_framing_are_rejected() -> Result<()> {
        let allocation = encode_version_record(object(0), value())?;
        let (outer, inner, aux_at) = frame(&allocation)?;
        let immutable = immutable_record_len(outer, inner)?;
        let mut old_magic = allocation.clone();
        old_magic[aux_at + 24..aux_at + 32].copy_from_slice(b"TXCHAIN1");
        reseal_aux(&mut old_magic[aux_at..]);
        assert!(metadata(&old_magic).is_err());
        let mut old_payload = allocation.clone();
        old_payload[aux_at + 16..aux_at + 20].copy_from_slice(&48u32.to_le_bytes());
        reseal_aux(&mut old_payload[aux_at..]);
        assert!(metadata(&old_payload).is_err());
        assert!(metadata(&allocation[..immutable + 8]).is_err());
        assert!(metadata_from_aux(outer, &allocation[aux_at..aux_at + 72]).is_err());
        for len in [immutable - 1, immutable + 1, allocation.len() - 1] {
            assert!(metadata(&allocation[..len]).is_err());
        }
        let mut extra = allocation;
        extra.push(0);
        assert!(metadata(&extra).is_err());
        Ok(())
    }

    #[test]
    fn auxiliary_envelope_is_txchain2_with_56_payload_bytes() -> Result<()> {
        let allocation = encode_version_record(object(0), value())?;
        let (outer, _, at) = frame(&allocation)?;
        let header = TxDataRecordHeader::from_bytes(&allocation[at..at + OUTER])?;
        assert_eq!(header.payload_len, 56);
        assert_eq!(header.role, AUX_ROLE);
        assert_eq!(&allocation[at + 24..at + 32], b"TXCHAIN2");
        assert_eq!(metadata_from_aux(outer, &allocation[at..])?, value());
        Ok(())
    }

    #[test]
    fn cell_alignment_rejects_unaligned_and_overflowing_extents() -> Result<()> {
        assert_eq!(forward_cell_offset(0)?, 64);
        assert_eq!(forward_cell_offset(4)?, 72);
        assert!(forward_cell_offset(2).is_err());
        assert!(forward_cell_offset(usize::MAX & !3).is_err());
        assert!(forward_cell_offset((usize::MAX - 64) & !3).is_err());
        assert!(encode_version_record(object(1), value()).is_err());
        Ok(())
    }
}
