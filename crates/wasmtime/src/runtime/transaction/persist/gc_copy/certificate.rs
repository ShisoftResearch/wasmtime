//! Survivor authority framing. The proof kind is a property of each
//! certificate: a GCRL2 physical copy or a GCIP1 in-place witness. The
//! addressing states which kinds it produces (`GC_COPIES_SURVIVORS`,
//! `GC_WITNESSES_SURVIVORS`): object-table builds both, offset builds only
//! witnesses. Decoding is never commitment: copies need a GC LP, GCIP1 needs
//! the selected main control seal, and both require complete physical body
//! validation.
use super::*;
use crate::runtime::transaction::{GcRecordFormat, SelectedGcFormat};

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

/// Shared control-carrier fields of both proof kinds. GCRL2 describes a
/// physical copy; GCIP1 has identical original/expected/replacement records
/// and no predecessor. The kind follows from `expected == replacement`; the
/// wire tags and validators are disjoint.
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
    const COPY_MAGIC: &'static [u8; 5] = b"GCRL2";

    /// An in-place survivor witness (GCIP1), not a physical copy (GCRL2).
    pub(crate) fn is_witness(&self) -> bool {
        self.expected == self.replacement
    }

    fn magic(&self) -> &'static [u8; 5] {
        if self.is_witness() {
            crate::runtime::transaction::direct_gc::IN_PLACE_MAGIC
        } else {
            Self::COPY_MAGIC
        }
    }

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
                && self.expected.checksum == self.replacement.checksum,
            "GC certificate changes logical object contents or identity"
        );
        // A mode without copies validates every certificate as a witness, so
        // a copy frame there fails with the witness rules.
        if self.is_witness() || !<SelectedGcFormat as GcRecordFormat>::GC_COPIES_SURVIVORS {
            ensure!(
                <SelectedGcFormat as GcRecordFormat>::GC_WITNESSES_SURVIVORS,
                "GCIP1 witnesses are not a survivor proof of this addressing"
            );
            crate::runtime::transaction::direct_gc::validate_in_place(self)?;
        }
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
        bytes[..5].copy_from_slice(self.magic());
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

    /// A group is a nonempty concatenation of complete selected-format frames.
    /// No decoded prefix escapes if a later frame or group invariant is invalid.
    pub(crate) fn decode_group(bytes: &[u8]) -> Result<Vec<Self>> {
        ensure!(
            !bytes.is_empty() && bytes.len() % Self::ENCODED_LEN == 0,
            "invalid GC copy certificate group framing"
        );
        let certificates = bytes
            .chunks_exact(Self::ENCODED_LEN)
            .map(Self::decode)
            .collect::<Result<Vec<_>>>()?;
        Self::validate_group(&certificates)?;
        Ok(certificates)
    }

    pub(super) fn validate_group<'a>(
        certificates: impl IntoIterator<Item = &'a Self>,
    ) -> Result<()> {
        let mut certificates = certificates.into_iter();
        let first = certificates
            .next()
            .context("empty GC copy certificate group")?;
        first.validate()?;
        let scope = GcCopyScope::of(first.expected);
        let mut previous_serial = first.serial;
        for certificate in certificates {
            certificate.validate()?;
            ensure!(
                certificate.epoch == first.epoch && GcCopyScope::of(certificate.expected) == scope,
                "GC copy certificate group epoch or storage scope mismatch"
            );
            ensure!(
                certificate.serial > previous_serial,
                "GC copy certificate group serials are not strictly increasing"
            );
            previous_serial = certificate.serial;
        }
        Ok(())
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == Self::ENCODED_LEN
                && (&bytes[..5] == Self::COPY_MAGIC
                    || &bytes[..5] == crate::runtime::transaction::direct_gc::IN_PLACE_MAGIC)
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
        ensure!(
            &bytes[..5] == certificate.magic(),
            "GC certificate tag differs from its proof kind"
        );
        Ok(certificate)
    }
}

/// Construct a selected-format fixture from a known-valid copy template.
/// Offsets discard the template's copy/predecessor fields and use the original
/// source. Apply faults AFTER this constructor; never wrap a malformed input
/// or a successor whose rejection is under test.
#[cfg(test)]
pub(crate) fn selected_certificate_for_test(mut copy: GcCopyCertificate) -> GcCopyCertificate {
    if !<SelectedGcFormat as GcRecordFormat>::GC_COPIES_SURVIVORS {
        copy.predecessor_serial = 0;
        copy.expected = copy.origin.initial;
        copy.replacement = copy.origin.initial;
    }
    copy.validate().unwrap();
    copy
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
        selected_certificate_for_test(GcCopyCertificate {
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
        })
    }

    #[test]
    fn gc_certificate_preserves_canonical_origin_across_moves() {
        let first = certificate();
        let first_bytes = first.encode().unwrap();
        // The first certificate of a copying mode is a copy; a mode without
        // copies has only witnesses.
        assert_eq!(&first_bytes[..5], first.magic());
        assert_eq!(first.is_witness(), SELECTED_IS_OFFSET);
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
        if SELECTED_IS_OFFSET {
            assert!(second.encode().unwrap_err().to_string().contains("GCIP1"));
            assert_eq!(GcCopyCertificate::decode(&first_bytes).unwrap(), first);
            assert_eq!(first.origin.initial, first.replacement);
            return;
        }
        let decoded = GcCopyCertificate::decode(&second.encode().unwrap()).unwrap();
        assert_eq!(decoded.origin, first.origin);
        assert_eq!(decoded.expected, first.replacement);
        // There is no backend or predecessor body needed to decode its identity.
        assert_ne!(decoded.origin.initial, decoded.expected);
    }

    /// Object-table builds have both proof kinds: an identity certificate at
    /// the ordinary publication is a GCIP1 witness, tagged as one; the tag
    /// must match the kind. Standalone groups never accept it.
    #[test]
    fn gc_certificate_proof_kind_follows_the_certificate() {
        let copy = certificate();
        let witness = GcCopyCertificate {
            expected: copy.origin.initial,
            replacement: copy.origin.initial,
            predecessor_serial: 0,
            ..copy
        };
        assert!(witness.is_witness());
        let bytes = witness.encode().unwrap();
        assert_eq!(&bytes[..5], b"GCIP1");
        assert_eq!(GcCopyCertificate::decode(&bytes).unwrap(), witness);
        let mut relabeled = bytes;
        relabeled[..5].copy_from_slice(b"GCRL2");
        assert!(GcCopyCertificate::decode(&relabeled).is_err());
        if SELECTED_IS_OFFSET {
            return;
        }
        assert!(!copy.is_witness());
        let bytes = copy.encode().unwrap();
        assert_eq!(&bytes[..5], b"GCRL2");
        // A witness is never a copy successor or an intermediate step.
        let late = GcCopyCertificate {
            serial: 3,
            predecessor_serial: 2,
            ..witness
        };
        assert!(
            late.validate()
                .unwrap_err()
                .to_string()
                .contains("GCIP1 requires")
        );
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
        old_magic[..5].copy_from_slice(if SELECTED_IS_OFFSET {
            b"GCRL2"
        } else {
            b"GCIP1"
        });
        assert!(GcCopyCertificate::decode(&old_magic).is_err());
        old_magic[..5].copy_from_slice(b"GCRL1");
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
        v.replacement = if SELECTED_IS_OFFSET {
            GcObjectRecordRef {
                block: v.expected.block + 1,
                ..v.expected
            }
        } else {
            // An identity record with a predecessor: neither a copy nor a
            // witness (a witness starts at the ordinary publication).
            v.serial = 2;
            v.predecessor_serial = 1;
            v.expected
        };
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

    #[test]
    fn gc_certificate_groups_preserve_complete_frames_and_sparse_serials() {
        let first = certificate();
        for count in [1, 2, 3] {
            let certificates = (0..count)
                .map(|index| GcCopyCertificate {
                    serial: first.serial + index * 7,
                    ..first
                })
                .collect::<Vec<_>>();
            let bytes = certificates
                .iter()
                .flat_map(|c| c.encode().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                GcCopyCertificate::decode_group(&bytes).unwrap(),
                certificates
            );
        }
    }

    #[test]
    fn gc_certificate_groups_reject_bad_later_frames_and_group_invariants() {
        let first = certificate();
        let second = GcCopyCertificate { serial: 9, ..first };
        let mut variants = Vec::new();
        let mut bad = second;
        bad.epoch += 1;
        variants.push(bad);
        for field in 0..3 {
            let mut bad = second;
            for reference in [
                &mut bad.origin.initial,
                &mut bad.expected,
                &mut bad.replacement,
            ] {
                match field {
                    0 => reference.region += 1,
                    1 => reference.incarnation_high ^= 1,
                    2 => reference.incarnation_low ^= 1,
                    _ => unreachable!(),
                }
            }
            variants.push(bad);
        }
        variants.push(first);
        variants.push(GcCopyCertificate {
            serial: 8,
            ..second
        });
        for (index, bad) in variants.into_iter().enumerate() {
            // A nonzero region is itself invalid GCIP1, before group admission.
            if SELECTED_IS_OFFSET && bad.expected.region != 0 {
                assert!(bad.encode().is_err());
                continue;
            }
            // All remaining frames are independently valid; only the group fails.
            let mut bytes = second.encode().unwrap().to_vec();
            bytes.extend_from_slice(&bad.encode().unwrap());
            assert!(
                GcCopyCertificate::decode_group(&bytes).is_err(),
                "case {index}"
            );
        }
        let mut bytes = first.encode().unwrap().to_vec();
        bytes.extend_from_slice(&second.encode().unwrap());
        bytes[GcCopyCertificate::ENCODED_LEN] ^= 1;
        assert!(GcCopyCertificate::decode_group(&bytes).is_err());
        assert!(GcCopyCertificate::decode_group(&[]).is_err());
        let mut bytes = first.encode().unwrap().to_vec();
        bytes.extend_from_slice(&second.encode().unwrap());
        for length in GcCopyCertificate::ENCODED_LEN + 1..bytes.len() {
            assert!(GcCopyCertificate::decode_group(&bytes[..length]).is_err());
        }
        bytes.push(0);
        assert!(GcCopyCertificate::decode_group(&bytes).is_err());
    }
}
