//! Scan-native copy certificate representation. Decoding is not commit evidence:
//! callers must establish a committed GC LP and validate the destination bytes.
//! This codec deliberately does not accept the former GCRL1 format.
use super::*;

/// Canonical ordinary publication, retained as identity after its bytes retire.
/// Storage incarnation/region and initial content identity are in `initial`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcPublicationOrigin {
    pub(crate) stream: u32,
    pub(crate) txid: u32,
    pub(crate) final_log_block: u32,
    pub(crate) final_log_generation: u32,
    pub(crate) final_log_sequence: u32,
    pub(crate) final_log_entry: u32,
    pub(crate) publication_ordinal: u64,
    pub(crate) initial: GcObjectRecordRef,
}

/// A self-contained physical-copy decision. The predecessor serial identifies
/// the expected prior decision; it is not a pointer that recovery dereferences.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcCopyCertificate {
    pub(crate) serial: u64,
    pub(crate) epoch: u64,
    /// Zero denotes an ordinary publication; otherwise strictly below serial.
    pub(crate) predecessor_serial: u64,
    pub(crate) kind: u32,
    pub(crate) origin: GcPublicationOrigin,
    pub(crate) expected: GcObjectRecordRef,
    pub(crate) replacement: GcObjectRecordRef,
}

impl GcCopyCertificate {
    pub(crate) const ENCODED_LEN: usize = 264;

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.serial != 0 && self.predecessor_serial < self.serial,
            "invalid GC certificate serial order"
        );
        ensure!(
            self.kind == PackedGranuleDomain::TStruct as u32
                || self.kind == PackedGranuleDomain::TArray as u32,
            "invalid GC certificate object kind"
        );
        ensure!(self.origin.txid <= u32::MAX >> 1, "invalid GC origin txid");
        self.origin.initial.validate()?;
        self.expected.validate()?;
        self.replacement.validate()?;
        ensure!(
            self.expected.object == self.replacement.object
                && self.expected.version == self.replacement.version
                && self.expected.region == self.replacement.region
                && self.expected.incarnation_high == self.replacement.incarnation_high
                && self.expected.incarnation_low == self.replacement.incarnation_low
                && self.expected.layout == self.replacement.layout
                && self.expected.len == self.replacement.len
                && self.expected.checksum == self.replacement.checksum
                && self.expected != self.replacement,
            "GC certificate changes logical object contents or identity"
        );
        let original = self.origin.initial;
        let expected = self.expected;
        ensure!(
            original.incarnation_high == expected.incarnation_high
                && original.incarnation_low == expected.incarnation_low
                && original.region == expected.region
                && original.object == expected.object
                && original.version == expected.version
                && original.layout == expected.layout
                && original.len == expected.len
                && original.checksum == expected.checksum,
            "GC certificate changes original identity or contents"
        );
        ensure!(
            self.predecessor_serial != 0 || original == expected,
            "first GC certificate does not start at ordinary publication"
        );
        Ok(())
    }

    pub(crate) fn encode(&self) -> Result<[u8; Self::ENCODED_LEN]> {
        self.validate()?;
        let mut bytes = [0; Self::ENCODED_LEN];
        bytes[..5].copy_from_slice(b"GCRL2");
        for (offset, value) in [
            (8, self.serial),
            (16, self.epoch),
            (24, self.predecessor_serial),
            (64, self.origin.publication_ordinal),
        ] {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        bytes[32..36].copy_from_slice(&self.kind.to_le_bytes());
        for (i, value) in [
            self.origin.stream,
            self.origin.txid,
            self.origin.final_log_block,
            self.origin.final_log_generation,
            self.origin.final_log_sequence,
            self.origin.final_log_entry,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[40 + i * 4..44 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[72..136].copy_from_slice(&self.origin.initial.encode());
        bytes[136..200].copy_from_slice(&self.expected.encode());
        bytes[200..264].copy_from_slice(&self.replacement.encode());
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == Self::ENCODED_LEN
                && &bytes[..5] == b"GCRL2"
                && bytes[5..8] == [0; 3]
                && bytes[36..40] == [0; 4],
            "invalid GC copy certificate framing"
        );
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let certificate = Self {
            serial: u64_at(8),
            epoch: u64_at(16),
            predecessor_serial: u64_at(24),
            kind: u32_at(32),
            origin: GcPublicationOrigin {
                stream: u32_at(40),
                txid: u32_at(44),
                final_log_block: u32_at(48),
                final_log_generation: u32_at(52),
                final_log_sequence: u32_at(56),
                final_log_entry: u32_at(60),
                publication_ordinal: u64_at(64),
                initial: GcObjectRecordRef::decode(&bytes[72..136])?,
            },
            expected: GcObjectRecordRef::decode(&bytes[136..200])?,
            replacement: GcObjectRecordRef::decode(&bytes[200..264])?,
        };
        certificate.validate()?;
        Ok(certificate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn certificate() -> GcCopyCertificate {
        let initial = GcObjectRecordRef {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 10,
            block: 10,
            generation: 3,
            offset: 32,
            len: 64,
            object: 42,
            version: 7,
            layout: 19,
            checksum: 1234,
        };
        GcCopyCertificate {
            serial: 1,
            epoch: 5,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin: GcPublicationOrigin {
                stream: 3,
                txid: 8,
                final_log_block: 6,
                final_log_generation: 2,
                final_log_sequence: 9,
                final_log_entry: 10,
                publication_ordinal: 11,
                initial,
            },
            expected: initial,
            replacement: GcObjectRecordRef {
                chunk: 20,
                block: 20,
                ..initial
            },
        }
    }

    #[test]
    fn gc_certificate_preserves_canonical_origin_across_moves() {
        let first = certificate();
        let first_bytes = first.encode().unwrap();
        assert_eq!(&first_bytes[..8], b"GCRL2\0\0\0");
        assert_eq!(&first_bytes[64..72], &11u64.to_le_bytes());
        assert_eq!(GcCopyCertificate::decode(&first_bytes).unwrap(), first);
        let second = GcCopyCertificate {
            serial: 2,
            predecessor_serial: 1,
            expected: first.replacement,
            replacement: GcObjectRecordRef {
                chunk: 30,
                block: 30,
                ..first.replacement
            },
            ..first
        };
        let decoded = GcCopyCertificate::decode(&second.encode().unwrap()).unwrap();
        assert_eq!(decoded.origin, first.origin);
        assert_eq!(decoded.expected, first.replacement);
        // There is no backend or predecessor body needed to decode its identity.
        assert_ne!(decoded.origin.initial, decoded.expected);
    }

    #[test]
    fn gc_certificate_rejects_truncation_padding_and_old_format() {
        let bytes = certificate().encode().unwrap();
        for len in 0..bytes.len() {
            assert!(GcCopyCertificate::decode(&bytes[..len]).is_err());
        }
        let mut extra = bytes.to_vec();
        extra.push(0);
        assert!(GcCopyCertificate::decode(&extra).is_err());
        for at in [5, 6, 7, 36, 37, 38, 39, 132, 196, 260] {
            let mut bad = bytes;
            bad[at] = 1;
            assert!(GcCopyCertificate::decode(&bad).is_err(), "offset {at}");
        }
        let mut old_magic = bytes;
        old_magic[4] = b'1';
        assert!(GcCopyCertificate::decode(&old_magic).is_err());
        assert!(GcCopyCertificate::decode(&[0; 136]).is_err());
    }

    #[test]
    fn gc_certificate_rejects_changed_identity_and_invalid_lineage() {
        let valid = certificate();
        let mut variants = Vec::new();
        let mut v = valid;
        v.serial = 0;
        variants.push(v);
        let mut v = valid;
        v.predecessor_serial = v.serial;
        variants.push(v);
        let mut v = valid;
        v.kind = PackedGranuleDomain::TGlobal as u32;
        variants.push(v);
        let mut v = valid;
        v.origin.txid = u32::MAX;
        variants.push(v);
        let mut v = valid;
        v.origin.initial.object += 1;
        variants.push(v);
        let mut v = valid;
        v.origin.initial.version += 1;
        variants.push(v);
        let mut v = valid;
        v.origin.initial.layout += 1;
        variants.push(v);
        let mut v = valid;
        v.origin.initial.checksum += 1;
        variants.push(v);
        let mut v = valid;
        v.origin.initial.region += 1;
        variants.push(v);
        let mut v = valid;
        v.origin.initial.block += 1;
        variants.push(v);
        let mut v = valid;
        v.replacement = v.expected;
        variants.push(v);
        let mut v = valid;
        v.replacement.version += 1;
        variants.push(v);
        for bad in variants {
            assert!(bad.encode().is_err());
        }
    }

    #[test]
    fn gc_certificate_decoder_validates_untrusted_semantic_fields() {
        let valid = certificate().encode().unwrap();
        for (offset, bytes) in [
            (8, 0u64.to_le_bytes().to_vec()),
            (24, 1u64.to_le_bytes().to_vec()),
            (32, 3u32.to_le_bytes().to_vec()),
            (44, u32::MAX.to_le_bytes().to_vec()),
            (72 + 40, 43u64.to_le_bytes().to_vec()),
            (72 + 56, 0u32.to_le_bytes().to_vec()),
            (200 + 48, 8u32.to_le_bytes().to_vec()),
        ] {
            let mut bad = valid;
            bad[offset..offset + bytes.len()].copy_from_slice(&bytes);
            assert!(GcCopyCertificate::decode(&bad).is_err(), "offset {offset}");
        }
    }
}
