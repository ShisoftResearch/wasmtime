//! GCMV0003 codec and descriptor validation only. These synthetic wire inputs
//! neither construct a producer capability nor prove selected-bundle membership,
//! source durability, semantic equality, or permission to retire physical data.
//! The source authority contract is in selected-member-copy/README.md.
use super::*;
use crate::runtime::transaction::direct_chain::DirectPublicationKey;
use crate::runtime::transaction::persist::gc_control::ChainMember;

// Wire sizes/offsets from the agreed contract, independent of Rust enum layout.
const ORDINARY_BYTES: usize = 288;
const MEMBER_BYTES: usize = 332;
const AUTHORITY_TAG: usize = 24;
const AUTHORITY_RESERVED: core::ops::Range<usize> = 28..32;
const MEMBER_AT: usize = 32 + 36; // Common prefix, then ControlBatchId.
const MEMBER_EXPECTED_AT: usize = MEMBER_AT + ChainMember::ENCODED_LEN;

fn source() -> GcObjectRecordRef {
    GcObjectRecordRef {
        incarnation_high: 17,
        incarnation_low: 29,
        region: 0,
        chunk: 4,
        block: 4,
        generation: 3,
        offset: 28,
        len: 140,
        object: 41,
        version: 7,
        layout: 101,
        checksum: 0xaabb_ccdd,
    }
}

fn batch() -> ControlBatchId {
    ControlBatchId {
        scope: ControlScope {
            incarnation_high: source().incarnation_high,
            incarnation_low: source().incarnation_low,
            region: 0,
        },
        serial: 7,
        nonce: 13,
    }
}

fn ordinary_record() -> DirectMoveRecord {
    DirectMoveRecord {
        epoch: 8,
        kind: 6,
        roles: MOVE_CURRENT,
        authority: DirectMoveSourceAuthority::Ordinary(GcPublicationOrigin {
            stream: 11,
            txid: 3,
            final_log_block: 3,
            final_log_generation: 2,
            final_log_sequence: 4,
            final_log_entry: 5,
            publication_ordinal: 2,
            initial: source(),
        }),
        expected: source(),
        replacement: GcObjectRecordRef {
            chunk: 8,
            block: 8,
            generation: 4,
            offset: 64,
            checksum: 0x1122_3344,
            ..source()
        },
        semantic_digest: [0x5a; 32],
    }
}

fn selected_record(current_chain: bool) -> DirectMoveRecord {
    DirectMoveRecord {
        roles: MOVE_RETAINED_E,
        authority: DirectMoveSourceAuthority::SelectedCommittedMember {
            batch: batch(),
            member: ChainMember {
                reference: source(),
                publication: DirectPublicationKey {
                    stream: 11,
                    transaction: 3,
                },
                timestamp: 19,
                predecessor: 0,
                committed: true,
                current_chain,
            },
        },
        ..ordinary_record()
    }
}

fn selected_parts(record: DirectMoveRecord) -> (ControlBatchId, ChainMember) {
    match record.authority {
        DirectMoveSourceAuthority::SelectedCommittedMember { batch, member } => (batch, member),
        DirectMoveSourceAuthority::Ordinary(_) => panic!("expected member authority fixture"),
    }
}

fn assert_invalid(record: DirectMoveRecord, case: &str) {
    assert!(record.validate().is_err(), "validate accepted {case}");
    assert!(record.encode().is_err(), "encode accepted {case}");
}

fn replace_reference(bytes: &mut [u8], at: usize, reference: GcObjectRecordRef) {
    bytes[at..at + GcObjectRecordRef::ENCODED_LEN].copy_from_slice(&reference.encode());
}

#[test]
fn source_authority_wire_round_trips_exact_tag_dependent_lengths() -> Result<()> {
    let ordinary = ordinary_record();
    let selected = selected_record(false);
    let a = ordinary.encode()?;
    let b = selected.encode()?;
    assert_eq!(a.len(), ORDINARY_BYTES);
    assert_eq!(b.len(), MEMBER_BYTES);
    for (record, bytes) in [(ordinary, a.as_slice()), (selected, b.as_slice())] {
        assert_eq!(&bytes[..8], b"GCMV0003");
        assert_eq!(&bytes[AUTHORITY_RESERVED], &[0; 4]);
        assert_eq!(DirectMoveRecord::decode(bytes)?, record);
        // Source/destination immutable CRCs may differ after authorized
        // normalization; semantic equality is a producer comparison, not CRC.
        assert_ne!(record.expected.checksum, record.replacement.checksum);
    }
    assert_ne!(&a[AUTHORITY_TAG..28], &b[AUTHORITY_TAG..28]);
    let (_, member) = selected_parts(selected);
    assert_eq!(
        &b[MEMBER_AT..MEMBER_EXPECTED_AT],
        member.encode()?.as_slice()
    );
    assert_eq!(
        &b[MEMBER_EXPECTED_AT..MEMBER_EXPECTED_AT + 64],
        selected.expected.encode().as_slice(),
    );
    Ok(())
}

#[test]
fn source_authority_wire_rejects_every_prefix_truncation_and_trailing_bytes() -> Result<()> {
    for record in [
        ordinary_record(),
        selected_record(false),
        selected_record(true),
    ] {
        let bytes = record.encode()?;
        for len in 0..bytes.len() {
            assert!(
                DirectMoveRecord::decode(&bytes[..len]).is_err(),
                "accepted prefix {len}/{}",
                bytes.len(),
            );
        }
        for suffix in [&[0][..], &[0xff][..], &[0; 44][..], bytes.as_slice()] {
            let mut trailing = bytes.clone();
            trailing.extend_from_slice(suffix);
            assert!(DirectMoveRecord::decode(&trailing).is_err());
        }
    }
    Ok(())
}

#[test]
fn source_authority_wire_rejects_unknown_tags_and_tag_length_confusion() -> Result<()> {
    let ordinary = ordinary_record().encode()?;
    let selected = selected_record(false).encode()?;
    for bytes in [&ordinary, &selected] {
        let mut unknown = bytes.clone();
        unknown[AUTHORITY_TAG..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(DirectMoveRecord::decode(&unknown).is_err());
        let mut old = bytes.clone();
        old[..8].copy_from_slice(b"GCMV0002");
        assert!(DirectMoveRecord::decode(&old).is_err());
    }
    let mut wrong = ordinary.clone();
    wrong[AUTHORITY_TAG..28].copy_from_slice(&selected[AUTHORITY_TAG..28]);
    assert!(DirectMoveRecord::decode(&wrong).is_err());
    let mut wrong = selected;
    wrong[AUTHORITY_TAG..28].copy_from_slice(&ordinary[AUTHORITY_TAG..28]);
    assert!(DirectMoveRecord::decode(&wrong).is_err());
    Ok(())
}

#[test]
fn source_authority_wire_rejects_every_nonzero_reserved_byte() -> Result<()> {
    let ordinary = ordinary_record().encode()?;
    let selected = selected_record(false).encode()?;
    // Ref encodings reserve their last four bytes; the member frame also has
    // its own reserved word. Mutate each byte independently, with valid peers.
    for (bytes, ranges) in [
        (
            ordinary,
            vec![AUTHORITY_RESERVED, 124..128, 188..192, 252..256],
        ),
        (
            selected,
            vec![AUTHORITY_RESERVED, 136..140, 168..172, 232..236, 296..300],
        ),
    ] {
        for at in ranges.into_iter().flatten() {
            for nonzero in [1, 0x80, 0xff] {
                let mut bad = bytes.clone();
                bad[at] = nonzero;
                assert!(
                    DirectMoveRecord::decode(&bad).is_err(),
                    "reserved byte {at}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn selected_member_authority_is_e_only_without_assigning_a_source_chain_role() -> Result<()> {
    // A committed source can be in the retained live chain or already detached
    // E storage. Frozen-E admission is checked separately by the producer.
    for current_chain in [false, true] {
        let record = selected_record(current_chain);
        assert_eq!(DirectMoveRecord::decode(&record.encode()?)?, record);
        for roles in [0, MOVE_CURRENT, MOVE_CURRENT | MOVE_RETAINED_E, 4, u32::MAX] {
            let mut bad = record;
            bad.roles = roles;
            assert_invalid(bad, "selected authority with non-E-only destination role");
            let mut bytes = record.encode()?;
            bytes[12..16].copy_from_slice(&roles.to_le_bytes());
            assert!(DirectMoveRecord::decode(&bytes).is_err());
        }
    }
    // Ordinary evidence retains its existing CURRENT/E/combined role support.
    for roles in [
        MOVE_CURRENT,
        MOVE_RETAINED_E,
        MOVE_CURRENT | MOVE_RETAINED_E,
    ] {
        let mut ordinary = ordinary_record();
        ordinary.roles = roles;
        assert_eq!(DirectMoveRecord::decode(&ordinary.encode()?)?, ordinary);
    }
    Ok(())
}

#[test]
fn selected_member_authority_rejects_aborted_routing_member() -> Result<()> {
    let valid = selected_record(true);
    let (batch, mut member) = selected_parts(valid);
    member.committed = false;
    // An aborted routing member is valid checkpoint metadata, but can never
    // authorize copying its payload merely because the key is retained.
    member.validate()?;
    let mut bad = valid;
    bad.authority = DirectMoveSourceAuthority::SelectedCommittedMember { batch, member };
    assert_invalid(bad, "aborted routing member");
    let mut bytes = valid.encode()?;
    bytes[MEMBER_AT..MEMBER_EXPECTED_AT].copy_from_slice(&member.encode()?);
    assert!(DirectMoveRecord::decode(&bytes).is_err());
    Ok(())
}

#[test]
fn selected_member_same_publication_key_cannot_authorize_another_physical_node() -> Result<()> {
    let valid = selected_record(false);
    let (_, member) = selected_parts(valid);
    for field in [
        "chunk",
        "block",
        "offset",
        "generation",
        "checksum",
        "object",
        "version",
        "layout",
        "len",
    ] {
        let mut other = valid.expected;
        match field {
            "chunk" => other.chunk += 1,
            "block" => other.block += 1,
            "offset" => other.offset += 4,
            "generation" => other.generation += 1,
            "checksum" => other.checksum ^= 1,
            "object" => other.object += 1,
            "version" => other.version += 1,
            "layout" => other.layout += 1,
            "len" => other.len += 4,
            _ => unreachable!(),
        }
        let mut bad = valid;
        bad.expected = other;
        assert_eq!(selected_parts(bad).1.publication, member.publication);
        assert_invalid(bad, field);
        let mut bytes = valid.encode()?;
        replace_reference(&mut bytes, MEMBER_EXPECTED_AT, other);
        assert!(
            DirectMoveRecord::decode(&bytes).is_err(),
            "accepted other {field}"
        );
    }
    Ok(())
}

#[test]
fn selected_member_authority_requires_nonzero_batch_and_matching_scope() -> Result<()> {
    let valid = selected_record(false);
    let (batch, member) = selected_parts(valid);
    for field in ["serial", "nonce", "high", "low", "region"] {
        let mut other = batch;
        match field {
            "serial" => other.serial = 0,
            "nonce" => other.nonce = 0,
            "high" => other.scope.incarnation_high ^= 1,
            "low" => other.scope.incarnation_low ^= 1,
            "region" => other.scope.region = 1,
            _ => unreachable!(),
        }
        let mut bad = valid;
        bad.authority = DirectMoveSourceAuthority::SelectedCommittedMember {
            batch: other,
            member,
        };
        assert_invalid(bad, field);
        // ControlBatchId is 16-byte incarnation, region:u32, serial:u64,
        // nonce:u64. Alter the corresponding field in otherwise valid bytes.
        let mut bytes = valid.encode()?;
        bytes[32..40].copy_from_slice(&other.scope.incarnation_high.to_le_bytes());
        bytes[40..48].copy_from_slice(&other.scope.incarnation_low.to_le_bytes());
        bytes[48..52].copy_from_slice(&other.scope.region.to_le_bytes());
        bytes[52..60].copy_from_slice(&other.serial.to_le_bytes());
        bytes[60..68].copy_from_slice(&other.nonce.to_le_bytes());
        assert!(DirectMoveRecord::decode(&bytes).is_err(), "batch {field}");
    }
    for field in [
        "source high",
        "source low",
        "source region",
        "destination high",
        "destination low",
        "destination region",
    ] {
        let mut bad = valid;
        let reference = if field.starts_with("source") {
            &mut bad.expected
        } else {
            &mut bad.replacement
        };
        if field.ends_with("high") {
            reference.incarnation_high ^= 1;
        } else if field.ends_with("low") {
            reference.incarnation_low ^= 1;
        } else {
            reference.region = 1;
        }
        assert_invalid(bad, field);
        let mut bytes = valid.encode()?;
        replace_reference(&mut bytes, MEMBER_EXPECTED_AT, bad.expected);
        replace_reference(&mut bytes, MEMBER_EXPECTED_AT + 64, bad.replacement);
        assert!(DirectMoveRecord::decode(&bytes).is_err(), "{field}");
    }
    Ok(())
}

#[test]
fn selected_member_frame_rejects_invalid_outcome_flags_and_visibility_stamp() -> Result<()> {
    let valid = selected_record(false).encode()?;
    for timestamp in [0, u64::MAX] {
        let mut bytes = valid.clone();
        bytes[MEMBER_AT + 80..MEMBER_AT + 88].copy_from_slice(&timestamp.to_le_bytes());
        assert!(DirectMoveRecord::decode(&bytes).is_err());
    }
    for flags in [4_u32, 5, 7, u32::MAX] {
        let mut bytes = valid.clone();
        bytes[MEMBER_AT + 96..MEMBER_AT + 100].copy_from_slice(&flags.to_le_bytes());
        assert!(DirectMoveRecord::decode(&bytes).is_err());
    }
    Ok(())
}
