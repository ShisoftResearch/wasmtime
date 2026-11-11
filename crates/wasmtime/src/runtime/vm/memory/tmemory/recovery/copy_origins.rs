//! Quiescent ordinary-publication provenance capture for the GCRL2 join.
//!
//! This scans only log metadata. In particular, original object addresses may
//! already be retired: neither their generation nor their bytes are consulted.
//! The caller supplies discovered application streams and holds storage stable
//! for the entire call. A successful result is derived RAM metadata, not a
//! persistent directory, a liveness decision, or a validated object body.

use super::committed_scan::{
    CommittedPublicationIdentity, CommittedScanEvent, CommittedStreamCursor, ReplayPosition,
    ScanStatus,
};
use super::{
    BlockRegionBackendView, PackedGranuleDomain, RecoveredStream, TxLogEntry, TxLogEntryRole,
};
use super::{packed_granule_domain, unpack_object_granule_id};
use crate::prelude::*;
use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};
use alloc::collections::BTreeMap;

mod initialization;
pub(crate) use initialization::{
    CopyContextStreamCursor, CopyContextStreamEvent, CopyContextStreamMode,
};

/// The complete log-side identity of an ordinary object publication.
///
/// `publication.final_lp` carries storage incarnation and stream scope; `region`
/// is the caller's global mapped-region index. `entry` retains the initial data
/// block, offset and generation, even if that address is no longer readable.
/// Layout, length and content checksum must come from a selected body or a
/// validated certificate later; they cannot be established by this prepass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OrdinaryCopyOrigin {
    pub(crate) region: u32,
    pub(crate) publication: CommittedPublicationIdentity,
    pub(crate) position: ReplayPosition,
    pub(crate) entry: TxLogEntry,
}

impl OrdinaryCopyOrigin {
    /// Join captured log provenance with a caller-validated original body ref.
    /// `body_kind` must be independently verified by the caller against the
    /// body. This checks its agreement with the log domain; it neither reads
    /// body bytes nor establishes the supplied kind, layout, length or checksum.
    pub(crate) fn bind(
        self,
        initial: GcObjectRecordRef,
        body_kind: u32,
    ) -> Result<GcPublicationOrigin> {
        initial.validate()?;
        ensure!(
            self.entry.validate_crc32(),
            "corrupt ordinary origin log entry"
        );
        ensure!(
            self.entry.role()? == TxLogEntryRole::TObjectPub,
            "ordinary origin is not an object publication"
        );
        let (domain, object) = unpack_object_granule_id(self.entry.logical_id)?;
        ensure!(
            domain as u32 == body_kind,
            "ordinary origin log domain does not match independently verified body kind"
        );
        let final_lp = self.publication.final_lp;
        ensure!(
            self.position.incarnation == final_lp.incarnation
                && self.position.stream == final_lp.stream
                && self.entry.tx_meta >> 1 == self.publication.txid,
            "ordinary origin transaction scope mismatch"
        );
        ensure!(
            initial.region == self.region
                && initial.incarnation_high == final_lp.incarnation.high
                && initial.incarnation_low == final_lp.incarnation.low
                && initial.object == object
                && initial.version == self.entry.version
                && initial.block == self.entry.data_block
                && initial.offset == self.entry.data_offset
                && initial.generation == self.entry.data_block_generation(),
            "ordinary origin initial body reference mismatch"
        );
        Ok(GcPublicationOrigin {
            stream: final_lp.stream,
            txid: self.publication.txid,
            final_log_block: final_lp.block,
            final_log_generation: final_lp.generation,
            final_log_sequence: final_lp.sequence,
            final_log_entry: final_lp.entry,
            publication_ordinal: self.publication.ordinal,
            initial,
        })
    }
}

/// Capture every committed ordinary object publication, including older versions.
/// Distinct canonical origins for an equal object/version are errors even when
/// their initial physical addresses agree. Repeated identical scan input is
/// idempotent. Nonobject entries still contribute to the scanner's ordinal.
///
/// An incomplete tail contributes nothing. Corrupt log metadata remains an
/// error, including in that tail. On any error no partial map is returned. This
/// does not update recovery commit counts, allocation floors or runtime state.
/// Retired log prefixes require separately certified boundary-aware scanning;
/// this helper does not silently skip missing prefixes or add an old reader.
pub(crate) fn capture_copy_origins(
    view: &BlockRegionBackendView<'_>,
    region_index: u32,
    streams: &[RecoveredStream],
) -> Result<BTreeMap<(u64, u32), OrdinaryCopyOrigin>> {
    // This is a scanner scheduling batch, not a memory or total-work limit.
    capture_with_budget(view, region_index, streams, 1024)
}

fn capture_with_budget(
    view: &BlockRegionBackendView<'_>,
    region_index: u32,
    streams: &[RecoveredStream],
    operation_budget: usize,
) -> Result<BTreeMap<(u64, u32), OrdinaryCopyOrigin>> {
    let incarnation = view.replay_incarnation()?;
    let mut origins = BTreeMap::new();
    for stream in streams {
        let mut cursor = CommittedStreamCursor::new(incarnation, stream.stream_id);
        loop {
            let progress = cursor.step(view, stream, operation_budget, &mut |event| {
                if let CommittedScanEvent::Entry {
                    entry,
                    position,
                    publication,
                } = event
                {
                    if entry.role()? != TxLogEntryRole::TObjectPub {
                        return Ok(());
                    }
                    // Linear-memory publication IDs are raw granule addresses,
                    // not necessarily packed object domains. Their validation
                    // belongs to normal replay, not this object-only prepass.
                    if !matches!(
                        packed_granule_domain(entry.logical_id),
                        Ok(PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
                    ) {
                        return Ok(());
                    }
                    let (_, object) = unpack_object_granule_id(entry.logical_id)?;
                    let origin = OrdinaryCopyOrigin {
                        region: region_index,
                        publication,
                        position,
                        entry,
                    };
                    let key = (object, entry.version);
                    if let Some(previous) = origins.get(&key) {
                        ensure!(
                            *previous == origin,
                            "duplicate committed object version {} for object id {object}: distinct committed ordinary origins",
                            entry.version
                        );
                    } else {
                        origins.insert(key, origin);
                    }
                }
                Ok(())
            })?;
            match progress.status {
                ScanStatus::More => {}
                ScanStatus::Exhausted | ScanStatus::AwaitingCommit => break,
            }
        }
    }
    Ok(origins)
}

#[cfg(test)]
mod tests {
    use super::super::super::block_region::{BLOCK_SIZE, FileBackedMemoryBlockRegion};
    use super::super::super::durable_log::LogBlockHeader;
    use super::*;
    use crate::runtime::vm::pack_object_granule_id;
    use core::mem::size_of;

    fn object(id: u64, version: u32, txid: u32, final_lp: bool) -> TxLogEntry {
        let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, id).unwrap();
        // Intentionally impossible data addresses: capture must never read them.
        let mut entry = TxLogEntry::new(
            logical,
            version,
            (txid << 1) | u32::from(final_lp),
            u32::MAX,
            u32::MAX - 1,
        );
        entry.set_data_block_generation(19).unwrap();
        entry.seal_crc32();
        entry
    }

    fn nonobject(txid: u32, final_lp: bool, role: TxLogEntryRole) -> TxLogEntry {
        let mut entry = object(0, 1, txid, final_lp);
        entry.logical_id = (PackedGranuleDomain::TGlobal as u64) << 60;
        entry.set_role(role);
        entry.seal_crc32();
        entry
    }

    fn write_entries(region: &mut FileBackedMemoryBlockRegion, block: u32, entries: &[TxLogEntry]) {
        let mut header = region.view().log_block_header(block).unwrap();
        header.entry_count = u32::try_from(entries.len()).unwrap();
        let base = block as usize * BLOCK_SIZE;
        region.write(base, &header.as_bytes()).unwrap();
        for (i, entry) in entries.iter().enumerate() {
            let mut bytes = [0; 32];
            bytes[..8].copy_from_slice(&entry.logical_id.to_le_bytes());
            for (i, field) in [
                entry.version,
                entry.tx_meta,
                entry.data_block,
                entry.data_offset,
                entry.crc32,
                entry.entry_meta,
            ]
            .into_iter()
            .enumerate()
            {
                bytes[8 + i * 4..12 + i * 4].copy_from_slice(&field.to_le_bytes());
            }
            region
                .write(base + size_of::<LogBlockHeader>() + i * 32, &bytes)
                .unwrap();
        }
    }

    fn stream(id: u32, blocks: Vec<u32>) -> RecoveredStream {
        RecoveredStream {
            stream_id: id,
            log_blocks: blocks,
            data_chunks: vec![],
        }
    }

    fn binding_fixture() -> (OrdinaryCopyOrigin, GcObjectRecordRef) {
        let incarnation = super::super::super::durable_log::StorageIncarnation { high: 1, low: 2 };
        let position = ReplayPosition {
            incarnation,
            stream: 7,
            block: 10,
            generation: 2,
            sequence: 1,
            entry: 0,
        };
        let final_lp = ReplayPosition {
            block: 11,
            generation: 3,
            sequence: 2,
            entry: 5,
            ..position
        };
        let mut entry = object(2, 5, 4, false);
        entry.data_block = 21;
        entry.data_offset = 64;
        entry.set_data_block_generation(4).unwrap();
        entry.seal_crc32();
        (
            OrdinaryCopyOrigin {
                region: 12,
                publication: CommittedPublicationIdentity {
                    txid: 4,
                    final_lp,
                    ordinal: 1,
                },
                position,
                entry,
            },
            GcObjectRecordRef {
                incarnation_high: 1,
                incarnation_low: 2,
                region: 12,
                chunk: 20,
                block: 21,
                generation: 4,
                offset: 64,
                len: 64,
                object: 2,
                version: 5,
                layout: 101,
                checksum: 0x12345678,
            },
        )
    }

    #[test]
    fn copy_origins_capture_uses_explicit_volatile_identity_without_persistent_header() {
        let mut region =
            super::super::super::block_region::VMemoryBlockRegion::new_for_test(4).unwrap();
        let stream_cursor = region.alloc_stream(7).unwrap();
        let block = region
            .append_log_entry(stream_cursor, object(2, 5, 4, true))
            .unwrap();
        let view = region.view();
        assert!(view.storage_incarnation().is_err());
        let streams = [stream(7, vec![block])];
        let first = capture_copy_origins(&view, 12, &streams).unwrap();
        let second = capture_copy_origins(&view, 12, &streams).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            first[&(2, 5)].publication.final_lp.incarnation,
            view.replay_incarnation().unwrap()
        );
    }

    #[test]
    fn copy_origins_bind_retains_exact_publication_and_supplied_body_identity() {
        let (origin, initial) = binding_fixture();
        let bound = origin
            .bind(initial, PackedGranuleDomain::TStruct as u32)
            .unwrap();
        assert_eq!(
            bound,
            GcPublicationOrigin {
                stream: 7,
                txid: 4,
                final_log_block: 11,
                final_log_generation: 3,
                final_log_sequence: 2,
                final_log_entry: 5,
                publication_ordinal: 1,
                initial,
            }
        );
        let mut array = origin;
        array.entry.logical_id = pack_object_granule_id(PackedGranuleDomain::TArray, 2).unwrap();
        array.entry.seal_crc32();
        assert_eq!(
            array
                .bind(initial, PackedGranuleDomain::TArray as u32)
                .unwrap(),
            bound
        );
        // Layout/content are supplied by the body validator, not derived from a log address.
        let supplied = GcObjectRecordRef {
            layout: 102,
            checksum: 0,
            len: 80,
            ..initial
        };
        assert_eq!(
            origin
                .bind(supplied, PackedGranuleDomain::TStruct as u32)
                .unwrap()
                .initial,
            supplied
        );
    }

    #[test]
    fn copy_origins_bind_rejects_both_log_and_body_domain_mismatch_directions() {
        let (struct_log, initial) = binding_fixture();
        let mut array_log = struct_log;
        array_log.entry.logical_id =
            pack_object_granule_id(PackedGranuleDomain::TArray, 2).unwrap();
        array_log.entry.seal_crc32();
        // Each body ref is otherwise identical, including its caller-supplied
        // checksum/layout. No backing access occurs in either mismatch check.
        let struct_to_array = struct_log
            .bind(initial, PackedGranuleDomain::TArray as u32)
            .unwrap_err();
        assert!(struct_to_array.to_string().contains("body kind"));
        let array_to_struct = array_log
            .bind(initial, PackedGranuleDomain::TStruct as u32)
            .unwrap_err();
        assert!(array_to_struct.to_string().contains("body kind"));
        for invalid in [0, PackedGranuleDomain::TGlobal as u32, u32::MAX] {
            assert!(struct_log.bind(initial, invalid).is_err());
            assert!(array_log.bind(initial, invalid).is_err());
        }
    }

    #[test]
    fn copy_origins_bind_rejects_each_initial_address_and_identity_mismatch() {
        let (origin, initial) = binding_fixture();
        for (name, bad) in [
            (
                "region",
                GcObjectRecordRef {
                    region: 13,
                    ..initial
                },
            ),
            (
                "incarnation high",
                GcObjectRecordRef {
                    incarnation_high: 3,
                    ..initial
                },
            ),
            (
                "incarnation low",
                GcObjectRecordRef {
                    incarnation_low: 3,
                    ..initial
                },
            ),
            (
                "object",
                GcObjectRecordRef {
                    object: 3,
                    ..initial
                },
            ),
            (
                "version",
                GcObjectRecordRef {
                    version: 6,
                    ..initial
                },
            ),
            (
                "block",
                GcObjectRecordRef {
                    block: 22,
                    ..initial
                },
            ),
            (
                "offset",
                GcObjectRecordRef {
                    offset: 96,
                    ..initial
                },
            ),
            (
                "generation",
                GcObjectRecordRef {
                    generation: 5,
                    ..initial
                },
            ),
            (
                "invalid layout",
                GcObjectRecordRef {
                    layout: 0,
                    ..initial
                },
            ),
            ("invalid size", GcObjectRecordRef { len: 0, ..initial }),
            (
                "invalid incarnation",
                GcObjectRecordRef {
                    incarnation_high: 0,
                    incarnation_low: 0,
                    ..initial
                },
            ),
        ] {
            assert!(
                origin
                    .bind(bad, PackedGranuleDomain::TStruct as u32)
                    .is_err(),
                "accepted mismatching {name}"
            );
        }
    }

    #[test]
    fn copy_origins_bind_rejects_nonobject_role_domain_crc_and_scope() {
        let (origin, initial) = binding_fixture();
        for role in [TxLogEntryRole::TMemoryUndo, TxLogEntryRole::Gc] {
            let mut bad = origin;
            bad.entry.set_role(role);
            bad.entry.seal_crc32();
            assert!(
                bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                    .is_err()
            );
        }
        let mut bad = origin;
        bad.entry.logical_id = (PackedGranuleDomain::TGlobal as u64) << 60;
        bad.entry.seal_crc32();
        assert!(
            bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                .is_err()
        );
        bad.entry.logical_id = 0;
        bad.entry.seal_crc32();
        assert!(
            bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                .is_err()
        );
        let mut bad = origin;
        bad.entry.crc32 ^= 1;
        assert!(
            bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                .is_err()
        );
        let mut bad = origin;
        bad.publication.txid += 1;
        assert!(
            bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                .is_err()
        );
        let mut bad = origin;
        bad.position.stream += 1;
        assert!(
            bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                .is_err()
        );
        let mut bad = origin;
        bad.position.incarnation.high += 1;
        assert!(
            bad.bind(initial, PackedGranuleDomain::TStruct as u32)
                .is_err()
        );
    }

    #[test]
    fn copy_origins_capture_mixed_cross_block_transaction_without_reading_bodies() {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("origins"), 32)
                .unwrap();
        let first = region.alloc_log_block(7, 0).unwrap();
        let second = region.alloc_log_block(7, 1).unwrap();
        let array_logical = pack_object_granule_id(PackedGranuleDomain::TArray, 9).unwrap();
        let mut array = object(9, 3, 4, false);
        array.logical_id = array_logical;
        array.seal_crc32();
        write_entries(
            &mut region,
            first,
            &[
                object(99, 999, 3, false), // Abandoned transaction, never eligible.
                nonobject(4, false, TxLogEntryRole::TMemoryUndo),
                object(2, 5, 4, false),
            ],
        );
        write_entries(
            &mut region,
            second,
            &[
                nonobject(4, false, TxLogEntryRole::TObjectPub),
                array,
                nonobject(4, true, TxLogEntryRole::TObjectPub),
                object(2, 1000, 5, false), // Incomplete tail cannot raise a floor.
            ],
        );
        let streams = [stream(7, vec![first, second])];
        let view = region.view();
        let incarnation = view.storage_incarnation().unwrap();
        let generation = view.block_meta(second).unwrap().generation;
        let expected_final = ReplayPosition {
            incarnation,
            stream: 7,
            block: second,
            generation,
            sequence: 1,
            entry: 2,
        };
        let baseline = capture_copy_origins(&view, 12, &streams).unwrap();
        assert_eq!(
            baseline.keys().copied().collect::<Vec<_>>(),
            [(2, 5), (9, 3)]
        );
        for budget in [1, 2, 7, 128] {
            let found = capture_with_budget(&view, 12, &streams, budget).unwrap();
            assert_eq!(found, baseline);
            for (key, ordinal, block, sequence, position_entry) in
                [((2, 5), 1, first, 0, 2), ((9, 3), 3, second, 1, 1)]
            {
                let origin = found[&key];
                assert_eq!(origin.region, 12);
                assert_eq!(origin.publication.txid, 4);
                assert_eq!(origin.publication.final_lp, expected_final);
                assert_eq!(origin.publication.ordinal, ordinal);
                assert_eq!(origin.position.block, block);
                assert_eq!(origin.position.sequence, sequence);
                assert_eq!(origin.position.entry, position_entry);
                assert_eq!(origin.entry.data_block, u32::MAX);
                assert_eq!(origin.entry.data_offset, u32::MAX - 1);
                assert_eq!(origin.entry.data_block_generation(), 19);
            }
        }
    }

    #[test]
    fn copy_origins_reject_equal_version_origins_even_at_identical_data_address() {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("conflict"), 32)
                .unwrap();
        let block = region.alloc_log_block(7, 0).unwrap();
        let streams = [stream(7, vec![block])];
        for entries in [
            // Different final LPs, same txid and same physical source.
            vec![object(2, 5, 4, true), object(2, 5, 4, true)],
            // Same final LP and txid, distinct entry ordinals.
            vec![object(2, 5, 4, false), object(2, 5, 4, true)],
            // A newer version must not hide an older equal-version conflict.
            vec![
                object(2, 5, 4, true),
                object(2, 9, 5, true),
                object(2, 5, 6, true),
            ],
        ] {
            write_entries(&mut region, block, &entries);
            let error = capture_copy_origins(&region.view(), 0, &streams).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("distinct committed ordinary origins")
            );
        }
    }

    #[test]
    fn copy_origins_stream_scope_distinguishes_same_txid_and_address() {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("streams"), 32)
                .unwrap();
        let a = region.alloc_log_block(7, 0).unwrap();
        let b = region.alloc_log_block(8, 0).unwrap();
        write_entries(&mut region, a, &[object(2, 5, 4, true)]);
        write_entries(&mut region, b, &[object(2, 5, 4, true)]);
        assert!(
            capture_copy_origins(&region.view(), 0, &[stream(7, vec![a]), stream(8, vec![b])])
                .is_err()
        );
    }

    #[test]
    fn copy_origins_repeat_scan_is_idempotent_and_keeps_all_versions() {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("repeat"), 32)
                .unwrap();
        let block = region.alloc_log_block(7, 0).unwrap();
        write_entries(
            &mut region,
            block,
            &[object(2, 5, 4, true), object(2, 6, 5, true)],
        );
        let streams = [stream(7, vec![block]), stream(7, vec![block])];
        let found = capture_copy_origins(&region.view(), 0, &streams).unwrap();
        assert_eq!(found.keys().copied().collect::<Vec<_>>(), [(2, 5), (2, 6)]);
        assert_eq!(found[&(2, 5)].publication.final_lp.entry, 0);
        assert_eq!(found[&(2, 6)].publication.final_lp.entry, 1);
        let other_region = capture_copy_origins(&region.view(), 1, &streams).unwrap();
        assert_ne!(found[&(2, 5)], other_region[&(2, 5)]);
        let mut other_image = FileBackedMemoryBlockRegion::create_for_test(
            &directory.path().join("other-incarnation"),
            32,
        )
        .unwrap();
        let other_block = other_image.alloc_log_block(7, 0).unwrap();
        write_entries(&mut other_image, other_block, &[object(2, 5, 4, true)]);
        let other =
            capture_copy_origins(&other_image.view(), 0, &[stream(7, vec![other_block])]).unwrap();
        assert_ne!(
            found[&(2, 5)].publication.final_lp.incarnation,
            other[&(2, 5)].publication.final_lp.incarnation
        );
        assert_ne!(found[&(2, 5)], other[&(2, 5)]);
    }

    #[test]
    fn copy_origins_ignore_uncommitted_and_gc_entries_but_reject_corrupt_log_crc() {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("crc"), 32)
                .unwrap();
        let block = region.alloc_log_block(7, 0).unwrap();
        let streams = [stream(7, vec![block])];
        let mut gc = object(2, 5, 4, true);
        gc.set_role(TxLogEntryRole::Gc);
        gc.seal_crc32();
        let tail = object(2, 999, 5, false);
        write_entries(&mut region, block, &[gc, tail]);
        assert!(
            capture_copy_origins(&region.view(), 0, &streams)
                .unwrap()
                .is_empty()
        );
        let mut corrupt = tail;
        corrupt.crc32 ^= 1;
        write_entries(&mut region, block, &[object(3, 1, 4, true), corrupt]);
        let error = capture_copy_origins(&region.view(), 0, &streams).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("corrupt committed scan log entry")
        );
    }
}
