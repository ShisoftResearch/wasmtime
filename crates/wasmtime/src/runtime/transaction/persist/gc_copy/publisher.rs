//! GCRL2 publication routed to the verified source/replacement storage region.

use super::*;

pub(crate) struct GcCopyGroupEntry<'a> {
    pub(crate) certificate: GcCopyCertificate,
    pub(crate) source: &'a GcValidatedObject,
    pub(crate) replacement: &'a GcValidatedObject,
}

impl TxDurableLog {
    #[cfg(test)]
    pub(crate) fn publish_gc_copy_certificate(
        &mut self,
        certificate: GcCopyCertificate,
        source: &GcValidatedObject,
        replacement: &GcValidatedObject,
    ) -> Result<()> {
        self.publish_gc_copy_group(&[GcCopyGroupEntry {
            certificate,
            source,
            replacement,
        }])
    }

    /// The caller holds quiescent admission, has joined canonical provenance,
    /// and has checked every expected resident source immediately before this
    /// call. Validate the entire group and all proofs before appending one GC
    /// wrapper and one final LP. Success commits certificates, not resident
    /// mapping updates; any append error requires committed replay before
    /// retrying or retiring source bytes. All frames share a region and epoch.
    pub(crate) fn publish_gc_copy_group(&mut self, entries: &[GcCopyGroupEntry<'_>]) -> Result<()> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Publish);
        // A standalone relocation group commits copies only; a witness is
        // committed by the selected main control seal alone.
        ensure!(
            <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_COPIES_SURVIVORS
                && entries.iter().all(|entry| !entry.certificate.is_witness()),
            "GCIP1 witnesses require a selected main control seal"
        );
        let capacity = entries
            .len()
            .checked_mul(GcCopyCertificate::ENCODED_LEN)
            .context("GC copy certificate group size overflow")?;
        ensure!(
            capacity <= 64 * 1024,
            "GC copy certificate group exceeds 64 KiB producer limit"
        );
        GcCopyCertificate::validate_group(entries.iter().map(|entry| &entry.certificate))?;
        let first = entries[0].certificate;
        self.storage
            .ensure_gc_relocation_region(first.expected.region)
            .context("GC certificate requires a mapped source/replacement region")?;
        let incarnation = self.storage.gc_storage_incarnation(first.expected.region)?;
        ensure!(
            first.expected.incarnation_high == incarnation.high
                && first.expected.incarnation_low == incarnation.low,
            "GC certificate storage incarnation mismatch"
        );
        let reader = self.gc_page_reader()?;
        for entry in entries {
            let certificate = entry.certificate;
            let source = entry.source;
            let replacement = entry.replacement;
            ensure!(
                source.reference() == certificate.expected
                    && replacement.reference() == certificate.replacement
                    && source.kind() == certificate.kind
                    && replacement.kind() == certificate.kind
                    && !source.unpublished
                    && !replacement.unpublished,
                "GC certificate differs from verified source/destination proofs"
            );
            // Recheck fixed identity/generation/extent metadata, never bodies.
            for proof in [source, replacement] {
                reader.with_region_view(proof.reference().region, |view| proof.check(view))?;
            }
        }
        let mut payload = Vec::with_capacity(capacity);
        for entry in entries {
            payload.extend_from_slice(&entry.certificate.encode()?);
        }
        // One LP transaction identity, independent of every certificate serial.
        let txid = self
            .storage
            .gc_next_relocation_txid(first.expected.region)?;
        self.storage.append_gc_record_in_region(
            first.expected.region,
            GC_RELOCATION_STREAM,
            txid,
            first.epoch,
            first.serial,
            &payload,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::object_heap::encode_object_record_for_test;
    use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};
    use crate::runtime::vm::block_region::{capture_copy_certificates, discover_streams};

    fn validated(log: &TxDurableLog, reference: GcObjectRecordRef) -> Result<GcValidatedObject> {
        let mut validation = GcObjectValidation::from_reference(reference, false)?;
        while !log.validate_gc_object_step(&mut validation, 4096, 1)?.done {}
        validation.finish()
    }
    fn begin_copy(log: &mut TxDurableLog, reference: GcObjectRecordRef) -> GcObjectCopy {
        let proof = validated(log, reference).unwrap();
        log.begin_gc_object_copy(proof).unwrap()
    }
    fn finish_copy(
        log: &mut TxDurableLog,
        copy: &mut GcObjectCopy,
    ) -> (GcObjectRecordRef, PersistentObjectRecordSource) {
        while !log.verify_gc_copy_step(copy, 4096, 1).unwrap().done {}
        let (proof, source) = log.finish_gc_object_copy(copy).unwrap();
        (proof.reference(), source)
    }
    fn publish_copy(log: &mut TxDurableLog, certificate: GcCopyCertificate) -> Result<()> {
        let source = validated(log, certificate.expected)?;
        let replacement = validated(log, certificate.replacement)?;
        log.publish_gc_copy_certificate(certificate, &source, &replacement)
    }

    fn fixture(path: &Path) -> (TxDurableLog, GcCopyCertificate) {
        let mut log = TxDurableLog::create_file_backed(path, 64).unwrap();
        let payload = encode_object_record_for_test(
            42,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
        )
        .unwrap();
        let record_len = payload.len() as u64;
        let publication = PendingPublication::persistent_object(
            PackedGranuleDomain::TStruct,
            42,
            1,
            101,
            payload,
        )
        .unwrap();
        let marker =
            crate::runtime::transaction::persist::test_support::publish_raw_publications_for_test(
                &mut log,
                7,
                8,
                &[publication],
            )
            .unwrap()[0];
        let source = log
            .describe_gc_object_source(PersistentRecoveredRecordLocation {
                object_id: ObjectId { object_index: 42 },
                version: 1,
                data_block: marker.data_block,
                data_offset: marker.data_offset,
                record_len,
            })
            .unwrap();
        let origins = log
            .gc_page_reader()
            .unwrap()
            .capture_ordinary_copy_origins()
            .unwrap();
        let origin = origins[0][&(42, 1)]
            .bind(source, PackedGranuleDomain::TStruct as u32)
            .unwrap();
        let replacement = if SELECTED_IS_OFFSET {
            source
        } else {
            let mut copy = begin_copy(&mut log, source);
            while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
            finish_copy(&mut log, &mut copy).0
        };
        let certificate = GcCopyCertificate {
            serial: u64::from(u32::MAX) + 17,
            epoch: 9,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin,
            expected: source,
            replacement,
        };
        (log, certificate)
    }

    fn captured(log: &TxDurableLog) -> Vec<GcCopyCertificate> {
        log.gc_page_reader()
            .unwrap()
            .with_region_view(0, |view| {
                capture_copy_certificates(view, 0, &discover_streams(view)?)
            })
            .unwrap()
    }

    #[test]
    fn gc_certificate_publisher_commits_scanned_origin_with_independent_txid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("publisher");
        let (mut log, first) = fixture(&path);
        assert!(captured(&log).is_empty());
        let mut context = log
            .gc_page_reader()
            .unwrap()
            .capture_copy_context()
            .unwrap();
        assert_eq!(
            context
                .prepare_source(first.expected, first.kind)
                .unwrap()
                .origin,
            first.origin
        );
        if SELECTED_IS_OFFSET {
            super::super::tests::assert_copy_refused_without_effects(&mut log, first.expected);
            drop(log);
            let reopened = TxDurableLog::open_file_backed(&path).unwrap();
            assert!(captured(&reopened).is_empty());
            assert_eq!(
                validated(&reopened, first.expected).unwrap().reference(),
                first.expected
            );
            return;
        }
        publish_copy(&mut log, first).unwrap();
        assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 2);
        let mut copy = begin_copy(&mut log, first.replacement);
        while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
        let (replacement, _) = finish_copy(&mut log, &mut copy);
        let second = GcCopyCertificate {
            serial: first.serial + 1,
            predecessor_serial: first.serial,
            expected: first.replacement,
            replacement,
            ..first
        };
        publish_copy(&mut log, second).unwrap();
        assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 3);
        assert_eq!(captured(&log), vec![first, second]);
        let mut context = log
            .gc_page_reader()
            .unwrap()
            .capture_copy_context()
            .unwrap();
        assert!(context.prepare_source(first.expected, first.kind).is_err());
        let provenance = context
            .prepare_source(second.replacement, second.kind)
            .unwrap();
        assert_eq!(provenance.origin, first.origin);
        assert_eq!(provenance.predecessor_serial, second.serial);
        drop(log);
        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let view = region.view();
        assert_eq!(
            capture_copy_certificates(&view, 0, &discover_streams(&view).unwrap()).unwrap(),
            vec![first, second]
        );
        let mut context = GcPageReader::from_region_view(&view)
            .unwrap()
            .capture_copy_context()
            .unwrap();
        assert_eq!(
            context
                .prepare_source(second.replacement, second.kind)
                .unwrap(),
            provenance
        );
    }

    #[test]
    fn gc_certificate_publisher_rejects_invalid_scope_kind_and_body_without_commit() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, good) = fixture(&dir.path().join("reject"));
        for case in 0..6 {
            let mut bad = good;
            match case {
                0 => bad.serial = 0,
                1 => {
                    bad.origin.initial.region = 1;
                    bad.expected.region = 1;
                    bad.replacement.region = 1;
                }
                2 => {
                    bad.origin.initial.incarnation_low ^= 1;
                    bad.expected.incarnation_low ^= 1;
                    bad.replacement.incarnation_low ^= 1;
                }
                3 => bad.kind = PackedGranuleDomain::TArray as u32,
                4 => {
                    bad.origin.initial.generation += 1;
                    bad.expected.generation += 1;
                }
                5 => bad.replacement.generation += 1,
                _ => unreachable!(),
            }
            assert!(publish_copy(&mut log, bad).is_err(), "case {case}");
            assert!(captured(&log).is_empty());
            assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 1);
        }
        if SELECTED_IS_OFFSET {
            let source = validated(&log, good.expected).unwrap();
            assert!(
                publish_copy(&mut log, good)
                    .unwrap_err()
                    .to_string()
                    .contains("selected main control seal")
            );
            assert_eq!(source.reference(), good.expected);
            assert!(captured(&log).is_empty());
            assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 1);
            super::super::tests::assert_copy_refused_without_effects(&mut log, good.expected);
            return;
        }
        publish_copy(&mut log, good).unwrap();
        assert_eq!(captured(&log), vec![good]);
    }

    fn copy_chain(
        log: &mut TxDurableLog,
        first: GcCopyCertificate,
        count: usize,
    ) -> Vec<GcCopyCertificate> {
        if SELECTED_IS_OFFSET {
            // These are proposed original-source frames, not a fabricated
            // committed relocation chain. No standalone LP may accept them.
            return (0..count)
                .map(|i| GcCopyCertificate {
                    serial: first.serial + i as u64 * 7,
                    ..first
                })
                .collect();
        }
        let mut certificates = vec![first];
        while certificates.len() < count {
            let previous = *certificates.last().unwrap();
            let mut copy = begin_copy(log, previous.replacement);
            while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
            let (replacement, _) = finish_copy(log, &mut copy);
            certificates.push(GcCopyCertificate {
                serial: previous.serial + 7,
                predecessor_serial: previous.serial,
                expected: previous.replacement,
                replacement,
                ..previous
            });
        }
        certificates
    }

    #[test]
    fn gc_copy_groups_commit_one_lp_and_recover_complete_chains() {
        let dir = tempfile::tempdir().unwrap();
        for count in [1, 2, 3] {
            let _io = (!SELECTED_IS_OFFSET)
                .then(crate::runtime::vm::block_region::io_measurement::begin);
            let path = dir.path().join(format!("publisher-group-{count}"));
            let (mut log, first) = fixture(&path);
            let certificates = copy_chain(&mut log, first, count);
            let sources = certificates
                .iter()
                .map(|c| validated(&log, c.expected).unwrap())
                .collect::<Vec<_>>();
            let replacements = certificates
                .iter()
                .map(|c| validated(&log, c.replacement).unwrap())
                .collect::<Vec<_>>();
            let entries = certificates
                .iter()
                .zip(&sources)
                .zip(&replacements)
                .map(|((&certificate, source), replacement)| GcCopyGroupEntry {
                    certificate,
                    source,
                    replacement,
                })
                .collect::<Vec<_>>();
            assert!(captured(&log).is_empty());
            if SELECTED_IS_OFFSET {
                let bytes = certificates
                    .iter()
                    .flat_map(|c| c.encode().unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(
                    GcCopyCertificate::decode_group(&bytes).unwrap(),
                    certificates
                );
                let error = log.publish_gc_copy_group(&entries).unwrap_err();
                assert!(error.to_string().contains("selected main control seal"));
                assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 1);
                super::super::tests::assert_copy_refused_without_effects(&mut log, first.expected);
                continue;
            }
            let run = copy_measurement::begin();
            if count == 1 {
                log.publish_gc_copy_certificate(first, &sources[0], &replacements[0])
                    .unwrap();
            } else {
                log.publish_gc_copy_group(&entries).unwrap();
            }
            let samples = run.finish();
            assert!(samples.iter().all(|sample| sample.valid));
            assert_eq!(samples[copy_measurement::Phase::Publish as usize].calls, 1);
            assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 2);
            assert_eq!(captured(&log), certificates);
            let last = *certificates.last().unwrap();
            let mut context = log
                .gc_page_reader()
                .unwrap()
                .capture_copy_context()
                .unwrap();
            let provenance = context.prepare_source(last.replacement, last.kind).unwrap();
            assert_eq!(provenance.origin, first.origin);
            assert_eq!(provenance.predecessor_serial, last.serial);
            for certificate in &certificates {
                assert!(
                    context
                        .prepare_source(certificate.expected, certificate.kind)
                        .is_err()
                );
            }
            drop(log);
            let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
            let view = region.view();
            assert_eq!(
                capture_copy_certificates(&view, 0, &discover_streams(&view).unwrap()).unwrap(),
                certificates
            );
            let mut context = GcPageReader::from_region_view(&view)
                .unwrap()
                .capture_copy_context()
                .unwrap();
            assert_eq!(
                context.prepare_source(last.replacement, last.kind).unwrap(),
                provenance
            );
        }
    }

    #[test]
    fn gc_copy_groups_validate_every_later_certificate_and_proof_before_append() {
        let dir = tempfile::tempdir().unwrap();
        for case in 0..13 {
            let (mut log, first) =
                fixture(&dir.path().join(format!("publisher-group-reject-{case}")));
            let certificates = copy_chain(&mut log, first, 2);
            let sources = certificates
                .iter()
                .map(|c| validated(&log, c.expected).unwrap())
                .collect::<Vec<_>>();
            let replacements = certificates
                .iter()
                .map(|c| validated(&log, c.replacement).unwrap())
                .collect::<Vec<_>>();
            let mut bad = certificates[1];
            let mut bad_source = sources[1].clone();
            let mut bad_replacement = replacements[1].clone();
            match case {
                1 => bad.serial = first.serial,
                2 => {
                    bad.serial = first.serial - 1;
                    bad.predecessor_serial = 0;
                    bad.origin.initial = bad.expected;
                }
                3 => bad.epoch += 1,
                4..=6 => {
                    for reference in [
                        &mut bad.origin.initial,
                        &mut bad.expected,
                        &mut bad.replacement,
                    ] {
                        match case {
                            4 => reference.region += 1,
                            5 => reference.incarnation_high ^= 1,
                            6 => reference.incarnation_low ^= 1,
                            _ => unreachable!(),
                        }
                    }
                }
                7 => bad.kind = PackedGranuleDomain::TArray as u32,
                8 => bad.replacement.version += 1,
                9 => bad_replacement.chunk_blocks += 1,
                10 => bad_source.unpublished = true,
                11 => bad_replacement.reference.generation += 1,
                12 => bad_source.chunk_blocks += 1,
                _ => {}
            }
            let good_first = GcCopyGroupEntry {
                certificate: first,
                source: &sources[0],
                replacement: &replacements[0],
            };
            let bad_later = GcCopyGroupEntry {
                certificate: bad,
                source: &bad_source,
                replacement: &bad_replacement,
            };
            let entries = [good_first, bad_later];
            let entries = if case == 0 {
                &entries[..0]
            } else {
                &entries[..]
            };
            assert!(log.publish_gc_copy_group(entries).is_err(), "case {case}");
            assert!(
                captured(&log).is_empty(),
                "case {case} appended a committed prefix"
            );
            assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 1);
            if SELECTED_IS_OFFSET {
                // Scope/framing invariants are shared even though this writer
                // refuses every GCIP1 group before inspecting its body proofs.
                if matches!(case, 0..=6 | 8) {
                    assert!(
                        GcCopyCertificate::validate_group(
                            entries.iter().map(|entry| &entry.certificate)
                        )
                        .is_err(),
                        "wire gate case {case}"
                    );
                }
                if matches!(case, 9 | 11 | 12) {
                    let reader = log.gc_page_reader().unwrap();
                    let bad_proof = if case == 12 {
                        &bad_source
                    } else {
                        &bad_replacement
                    };
                    assert!(
                        reader
                            .with_region_view(0, |view| bad_proof.check(view))
                            .is_err(),
                        "proof gate case {case}"
                    );
                }
                super::super::tests::assert_copy_refused_without_effects(&mut log, first.expected);
                continue;
            }
            // A rejected group consumes no LP identity or partial group state.
            log.publish_gc_copy_group(&[
                GcCopyGroupEntry {
                    certificate: first,
                    source: &sources[0],
                    replacement: &replacements[0],
                },
                GcCopyGroupEntry {
                    certificate: certificates[1],
                    source: &sources[1],
                    replacement: &replacements[1],
                },
            ])
            .unwrap();
            assert_eq!(captured(&log), certificates);
            assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 2);
        }
    }

    #[test]
    fn gc_copy_group_producer_rejects_more_than_64_kib_before_append() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, certificate) = fixture(&dir.path().join("group-producer-limit"));
        let source = validated(&log, certificate.expected).unwrap();
        let replacement = validated(&log, certificate.replacement).unwrap();
        let entries = (0..249)
            .map(|index| GcCopyGroupEntry {
                certificate: GcCopyCertificate {
                    serial: certificate.serial + index,
                    ..certificate
                },
                source: &source,
                replacement: &replacement,
            })
            .collect::<Vec<_>>();
        let error = log.publish_gc_copy_group(&entries).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(if SELECTED_IS_OFFSET {
                    "selected main control seal"
                } else {
                    "64 KiB producer limit"
                })
        );
        if SELECTED_IS_OFFSET {
            assert!(entries.len() * GcCopyCertificate::ENCODED_LEN > 64 * 1024);
            super::super::tests::assert_copy_refused_without_effects(
                &mut log,
                certificate.expected,
            );
        }
        assert!(captured(&log).is_empty());
        assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 1);
    }

    #[test]
    fn gc_copy_visible_count_before_failed_final_fence_requires_stabilization() {
        use crate::runtime::vm::block_region::{
            MappingIoFaultKind, MappingIoFaultTiming, inject_mapping_io_fault, io_measurement,
        };

        let _io = (!SELECTED_IS_OFFSET).then(io_measurement::begin);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("publisher-dirty-final-count");
        let (mut log, first) = fixture(&path);
        let certificates = copy_chain(&mut log, first, 2);
        let second = certificates[1];
        if SELECTED_IS_OFFSET {
            // A standalone GCIP1 attempt cannot reach a final fence. Actual
            // main-seal flush/fence failures are exercised by pipeline tests.
            super::super::tests::assert_copy_refused_without_effects(&mut log, first.expected);
            assert!(captured(&log).is_empty());
            drop(log);
            let reopened = TxDurableLog::open_file_backed(&path).unwrap();
            assert_eq!(
                validated(&reopened, first.expected).unwrap().reference(),
                first.expected
            );
            assert!(captured(&reopened).is_empty());
            return;
        }
        // Warm both relocation data and log allocations before counting fences.
        publish_copy(&mut log, first).unwrap();
        assert_eq!(captured(&log), vec![first]);
        let source = validated(&log, second.expected).unwrap();
        let replacement = validated(&log, second.replacement).unwrap();
        let mut old_context = log
            .gc_page_reader()
            .unwrap()
            .capture_copy_context()
            .unwrap();
        let old_binding = old_context
            .prepare_source(second.expected, second.kind)
            .unwrap();
        assert_eq!(old_binding.predecessor_serial, first.serial);
        let key = log
            .gc_page_reader()
            .unwrap()
            .with_region_view(0, |view| {
                view.mapped_region_source()
                    .context("dirty-count fixture lacks backing")?
                    .storage_coordination_key()
            })
            .unwrap();
        let before = io_measurement::snapshot();
        let error = {
            let _fault = inject_mapping_io_fault(
                key.clone(),
                MappingIoFaultKind::FenceData,
                3,
                MappingIoFaultTiming::Before,
            );
            log.publish_gc_copy_group(&[GcCopyGroupEntry {
                certificate: second,
                source: &source,
                replacement: &replacement,
            }])
            .unwrap_err()
        };
        let after = io_measurement::snapshot();
        assert!(format!("{error:#}").contains("FenceData fault Before"));
        assert_eq!(
            after.fence_data_attempted_calls - before.fence_data_attempted_calls,
            3
        );
        assert_eq!(
            after.fence_data_successful_calls - before.fence_data_successful_calls,
            2
        );
        assert_eq!(
            after.fence_all_attempted_calls,
            before.fence_all_attempted_calls
        );
        assert!(!before.counter_overflowed && !after.counter_overflowed);
        // This is a real mapped, CRC-valid final LP exposed through the written
        // count, despite publication failing BEFORE its final fence succeeds.
        assert_eq!(captured(&log), certificates);
        let visible_entries = log
            .gc_page_reader()
            .unwrap()
            .with_region_view(0, |view| {
                discover_streams(view)?
                    .iter()
                    .filter(|stream| stream.stream_id == GC_RELOCATION_STREAM)
                    .flat_map(|stream| stream.log_blocks.iter())
                    .try_fold(0u64, |total, &block| {
                        Ok(total + u64::from(view.log_block_header(block)?.entry_count))
                    })
            })
            .unwrap();
        assert_eq!(visible_entries, 2);
        let metadata = |log: &TxDurableLog| {
            log.gc_page_reader()
                .unwrap()
                .with_region_view(0, |view| {
                    (0..view.num_blocks())
                        .map(|block| view.block_meta(block as u32))
                        .collect::<Result<Vec<_>>>()
                })
                .unwrap()
        };
        let before_metadata = metadata(&log);
        let before = io_measurement::snapshot();
        let error = {
            let _fault = inject_mapping_io_fault(
                key,
                MappingIoFaultKind::Flush,
                1,
                MappingIoFaultTiming::Before,
            );
            log.stabilize_gc_log_history().unwrap_err()
        };
        let after = io_measurement::snapshot();
        assert!(format!("{error:#}").contains("Flush fault Before"));
        assert_eq!(
            after.flush_attempted_calls - before.flush_attempted_calls,
            1
        );
        assert_eq!(after.flush_successful_calls, before.flush_successful_calls);
        assert_eq!(
            after.fence_data_attempted_calls,
            before.fence_data_attempted_calls
        );
        assert_eq!(
            after.fence_all_attempted_calls,
            before.fence_all_attempted_calls
        );
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
        assert_eq!(metadata(&log), before_metadata);
        assert_eq!(
            old_context
                .prepare_source(second.expected, second.kind)
                .unwrap(),
            old_binding
        );
        for reference in [first.expected, second.expected, second.replacement] {
            assert_eq!(validated(&log, reference).unwrap().reference(), reference);
        }
        assert_eq!(captured(&log), certificates);
        assert!(!before.counter_overflowed && !after.counter_overflowed);

        // Publication drained pending-log bookkeeping before its final fence
        // failed; stabilization must rediscover physical history on this retry.
        let before = io_measurement::snapshot();
        log.stabilize_gc_log_history().unwrap();
        let after = io_measurement::snapshot();
        assert!(after.flush_successful_calls > before.flush_successful_calls);
        assert_eq!(
            after.flush_attempted_calls - before.flush_attempted_calls,
            after.flush_successful_calls - before.flush_successful_calls
        );
        assert_eq!(
            after.fence_data_attempted_calls - before.fence_data_attempted_calls,
            1
        );
        assert_eq!(
            after.fence_data_successful_calls - before.fence_data_successful_calls,
            1
        );
        assert_eq!(
            after.fence_all_attempted_calls,
            before.fence_all_attempted_calls
        );
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
        assert_eq!(after.write_attempted_bytes, before.write_attempted_bytes);
        assert_eq!(metadata(&log), before_metadata);
        assert_eq!(
            old_context
                .prepare_source(second.expected, second.kind)
                .unwrap(),
            old_binding
        );
        assert!(!before.counter_overflowed && !after.counter_overflowed);
        drop(log);
        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let view = region.view();
        assert_eq!(
            capture_copy_certificates(&view, 0, &discover_streams(&view).unwrap()).unwrap(),
            certificates
        );
        let mut recovered = GcPageReader::from_region_view(&view)
            .unwrap()
            .capture_copy_context()
            .unwrap();
        let current = recovered
            .prepare_source(second.replacement, second.kind)
            .unwrap();
        assert_eq!(current.origin, first.origin);
        assert_eq!(current.predecessor_serial, second.serial);
        assert!(
            recovered
                .prepare_source(first.expected, first.kind)
                .is_err()
        );
        assert!(
            recovered
                .prepare_source(second.expected, second.kind)
                .is_err()
        );
        let mut validation = GcObjectValidation::from_reference(second.replacement, false).unwrap();
        while !validation.step(&view, 4096, 1).unwrap().done {}
        assert_eq!(validation.finish().unwrap().reference(), second.replacement);
    }
}
