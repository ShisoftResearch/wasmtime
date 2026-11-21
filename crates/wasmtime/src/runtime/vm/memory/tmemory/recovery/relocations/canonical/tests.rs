use super::super::super::super::durable_log::StorageIncarnation;
use super::super::super::committed_scan::{CommittedPublicationIdentity, ReplayPosition};
use super::*;
use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};

fn raw(region: u32, object: u64, version: u32, txid: u32) -> copy_origins::OrdinaryCopyOrigin {
    let mut entry = TxLogEntry::new(
        pack_object_granule_id(PackedGranuleDomain::TStruct, object).unwrap(),
        version,
        (txid << 1) | 1,
        3,
        32,
    );
    entry.set_role(TxLogEntryRole::TObjectPub);
    entry.set_data_block_generation(1).unwrap();
    entry.seal_crc32();
    let position = ReplayPosition {
        incarnation: StorageIncarnation {
            high: 1,
            low: u64::from(region) + 1,
        },
        stream: 7,
        block: 2,
        generation: 1,
        sequence: 0,
        entry: txid,
    };
    copy_origins::OrdinaryCopyOrigin {
        region,
        position,
        entry,
        publication: CommittedPublicationIdentity {
            txid,
            final_lp: position,
            ordinal: 0,
        },
    }
}

fn candidate(region: u32, object: u64, version: u32, txid: u32) -> ObjectCandidate {
    ObjectCandidate::from_ordinary(raw(region, object, version, txid), None).unwrap()
}

fn certificate(
    raw: copy_origins::OrdinaryCopyOrigin,
    serial: u64,
    previous: Option<GcCopyCertificate>,
) -> GcCopyCertificate {
    let (_, object) = unpack_object_granule_id(raw.entry.logical_id).unwrap();
    let initial = GcObjectRecordRef {
        incarnation_high: raw.position.incarnation.high,
        incarnation_low: raw.position.incarnation.low,
        region: raw.region,
        chunk: 3,
        block: 3,
        generation: 1,
        offset: 32,
        len: 56,
        object,
        version: raw.entry.version,
        layout: 1,
        checksum: 42,
    };
    let origin: GcPublicationOrigin = raw
        .bind(initial, PackedGranuleDomain::TStruct as u32)
        .unwrap();
    let expected = previous.map_or(initial, |old| old.replacement);
    #[allow(unused_mut)]
    let mut replacement = expected;
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        replacement.chunk += 1;
        replacement.block += 1;
    }
    let certificate = GcCopyCertificate {
        serial,
        epoch: 1,
        predecessor_serial: previous.map_or(0, |old| old.serial),
        kind: PackedGranuleDomain::TStruct as u32,
        origin,
        expected,
        replacement,
    };
    certificate.validate().unwrap();
    certificate
}

#[test]
fn canonical_cursor_matches_all_version_validator_and_reduces_with_one_work_unit() {
    let candidates = [
        candidate(0, 513, 1, 1),
        candidate(0, 1, 3, 3),
        candidate(0, 1, 1, 1),
        candidate(1, 257, 2, 2),
        candidate(0, 1, 3, 3),
    ];
    validate_candidate_certificates(candidates.iter()).unwrap();
    for work in [1, 3, u64::MAX] {
        let mut cursor = CanonicalCandidateCursor::new();
        for item in candidates {
            cursor.admit(item.region(), item).unwrap();
        }
        cursor.seal().unwrap();
        loop {
            let progress = cursor.step(ReadBudget { bytes: 0, work }).unwrap();
            assert_eq!(
                progress.bytes, 0,
                "canonical reduction reads no source bodies"
            );
            assert!(progress.work <= work);
            if progress.done {
                break;
            }
            assert!(progress.work > 0);
        }
        let (selected, versions) = cursor.finish().unwrap();
        assert_eq!(versions, BTreeMap::from([(1, 3), (257, 2), (513, 1)]));
        assert_eq!(selected[&257].0, 1);
        for (object, (_, candidate)) in selected {
            assert_eq!(candidate.key().unwrap(), (object, versions[&object]));
        }
    }
}

#[test]
fn canonical_cursor_does_not_hide_old_or_cross_region_origin_conflicts() {
    for other_region in [0, 1] {
        let mut cursor = CanonicalCandidateCursor::new();
        cursor.admit(0, candidate(0, 1, 9, 9)).unwrap();
        cursor.admit(0, candidate(0, 1, 1, 1)).unwrap();
        assert!(
            cursor
                .admit(other_region, candidate(other_region, 1, 1, 2))
                .is_err()
        );
        assert!(cursor.seal().is_err());
        assert!(cursor.finish().is_err());
    }
}

#[test]
fn canonical_cursor_checks_serial_conflicts_across_distinct_objects() {
    let mut cursor = CanonicalCandidateCursor::new();
    let first = raw(0, 1, 1, 1);
    let second = raw(0, 2, 1, 2);
    cursor
        .admit(
            0,
            ObjectCandidate::from_ordinary(first, Some(certificate(first, 1, None))).unwrap(),
        )
        .unwrap();
    assert!(
        cursor
            .admit(
                0,
                ObjectCandidate::from_ordinary(second, Some(certificate(second, 1, None))).unwrap()
            )
            .is_err()
    );
    assert!(cursor.finish().is_err());
}

#[test]
fn canonical_cursor_never_exposes_unfinished_maps() {
    assert!(CanonicalCandidateCursor::new().finish().is_err());
    let mut cursor = CanonicalCandidateCursor::new();
    cursor.admit(0, candidate(0, 1, 1, 1)).unwrap();
    cursor.seal().unwrap();
    assert_eq!(
        cursor.step(ReadBudget { bytes: 0, work: 0 }).unwrap(),
        SourcePreparation::default()
    );
    assert!(cursor.finish().is_err());
}

#[cfg(not(feature = "transaction-address-offset"))]
mod object_table_addressing {
    use super::*;

    #[test]
    fn canonical_cursor_checks_every_certificate_before_selecting_latest_copy() {
        let ordinary = raw(0, 1, 1, 1);
        let first = certificate(ordinary, 1, None);
        let second = certificate(ordinary, 2, Some(first));
        let mut cursor = CanonicalCandidateCursor::new();
        for cert in [second, first, second] {
            cursor
                .admit(
                    0,
                    ObjectCandidate::from_ordinary(ordinary, Some(cert)).unwrap(),
                )
                .unwrap();
        }
        cursor.seal().unwrap();
        while !cursor.step(ReadBudget { bytes: 0, work: 1 }).unwrap().done {}
        let (entries, _) = cursor.finish().unwrap();
        assert_eq!(entries[&1].1.certificate(), Some(&second));

        let mut fork = CanonicalCandidateCursor::new();
        fork.admit(
            0,
            ObjectCandidate::from_ordinary(ordinary, Some(second)).unwrap(),
        )
        .unwrap();
        let branch = certificate(ordinary, 3, Some(first));
        assert!(
            fork.admit(
                0,
                ObjectCandidate::from_ordinary(ordinary, Some(branch)).unwrap()
            )
            .is_err()
        );
        assert!(fork.finish().is_err());
    }

    #[test]
    fn snapshot_cursor_joins_committed_suffix_before_latest_version_reduction() {
        let ordinary = raw(0, 1, 1, 1);
        let first = certificate(ordinary, 1, None);
        let second = certificate(ordinary, 9, Some(first));
        for work in [1, 3, u64::MAX] {
            let mut cursor = CanonicalCandidateCursor::new_snapshot();
            cursor.admit(0, candidate(0, 1, 2, 2)).unwrap();
            cursor
                .admit(0, ObjectCandidate::from_ordinary(ordinary, None).unwrap())
                .unwrap();
            // Input order is immaterial, exact duplicates preserve current state.
            for cert in [second, first, second] {
                cursor.admit_committed_certificate(cert).unwrap();
            }
            cursor.seal().unwrap();
            while !cursor.step(ReadBudget { bytes: 0, work }).unwrap().done {}
            let (entries, versions) = cursor.finish().unwrap();
            assert_eq!(versions, BTreeMap::from([(1, 2)]));
            assert_eq!(entries[&1].1.key().unwrap(), (1, 2));
            assert!(entries[&1].1.certificate().is_none());
        }
        let mut cursor = CanonicalCandidateCursor::new_snapshot();
        cursor
            .admit(0, ObjectCandidate::from_ordinary(ordinary, None).unwrap())
            .unwrap();
        for cert in [second, first] {
            cursor.admit_committed_certificate(cert).unwrap();
        }
        cursor.seal().unwrap();
        while !cursor.step(ReadBudget { bytes: 0, work: 1 }).unwrap().done {}
        assert_eq!(
            cursor.finish().unwrap().0[&1].1.certificate(),
            Some(&second)
        );
    }

    #[test]
    fn snapshot_cursor_rejects_orphan_old_version_and_bypassed_chain() {
        let ordinary = raw(0, 1, 1, 1);
        let first = certificate(ordinary, 1, None);
        let missing = certificate(ordinary, 3, Some(first));
        let third = certificate(ordinary, 7, Some(missing));
        for fault in 0..3 {
            let mut cursor = CanonicalCandidateCursor::new_snapshot();
            cursor.admit(0, candidate(0, 1, 9, 9)).unwrap();
            match fault {
                0 => {} // New version cannot hide a certificate with no old anchor.
                1 => {
                    cursor.admit(0, candidate(0, 1, 1, 2)).unwrap();
                }
                _ => {
                    cursor
                        .admit(0, ObjectCandidate::from_ordinary(ordinary, None).unwrap())
                        .unwrap();
                    cursor.admit_committed_certificate(third).unwrap();
                }
            }
            cursor.admit_committed_certificate(first).unwrap();
            cursor.seal().unwrap();
            loop {
                match cursor.step(ReadBudget { bytes: 0, work: 1 }) {
                    Ok(progress) => assert!(!progress.done),
                    Err(_) => break,
                }
            }
            assert!(cursor.finish().is_err());
        }
    }

    #[test]
    fn snapshot_join_ready_resolves_regional_app_entry_before_latest_discard() {
        let raw = raw(0, 1, 1, 1);
        let first = certificate(raw, 1, None);
        let second = certificate(raw, 9, Some(first));
        let mut cursor = CanonicalCandidateCursor::new_snapshot();
        cursor
            .admit(0, ObjectCandidate::from_ordinary(raw, None).unwrap())
            .unwrap();
        for cert in [second, first] {
            cursor.admit_committed_certificate(cert).unwrap();
        }
        cursor.seal().unwrap();
        while !cursor
            .step_join(ReadBudget { bytes: 0, work: 1 })
            .unwrap()
            .done
        {}
        let candidate = cursor.replay_candidate(0, raw.entry).unwrap();
        assert_eq!(
            candidate.winner().unwrap().data_block,
            second.replacement.block
        );
        assert_eq!(candidate.ordinary_origin(), Some(&raw));
        assert!(cursor.replay_candidate(1, raw.entry).is_err());
        let mut altered = raw.entry;
        altered.tx_meta ^= 2;
        altered.seal_crc32();
        assert!(cursor.replay_candidate(0, altered).is_err());
        while !cursor.step(ReadBudget { bytes: 0, work: 1 }).unwrap().done {}
        assert_eq!(
            cursor.finish().unwrap().0[&1].1.certificate(),
            Some(&second)
        );
    }
}

#[cfg(feature = "transaction-address-offset")]
mod offset {
    use super::*;

    #[test]
    fn snapshot_cursor_rejects_raw_direct_suffix_without_selected_authority() {
        let ordinary = raw(0, 1, 1, 1);
        let mut cursor = CanonicalCandidateCursor::new_snapshot();
        cursor.admit(0, candidate(0, 1, 1, 1)).unwrap();
        assert!(
            cursor
                .admit_committed_certificate(certificate(ordinary, 1, None))
                .is_err()
        );
        assert!(cursor.finish().is_err());
    }
}
