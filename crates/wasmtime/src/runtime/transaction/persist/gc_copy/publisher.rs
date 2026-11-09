//! GCRL2 publication routed to the verified source/replacement storage region.

use super::*;

impl TxDurableLog {
    /// The caller holds quiescent admission, has joined canonical provenance,
    /// and has checked the expected resident source immediately before this call.
    /// Success commits the certificate, not a resident mapping update. Any append
    /// error requires committed replay before retrying or retiring source bytes.
    /// Source and destination must share a region. The full publication is
    /// routed there, independently of application thread/NUMA selection.
    pub(crate) fn publish_gc_copy_certificate(
        &mut self,
        certificate: GcCopyCertificate,
        source: &GcValidatedObject,
        replacement: &GcValidatedObject,
    ) -> Result<()> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Publish);
        certificate.validate()?;
        self.storage
            .ensure_gc_relocation_region(certificate.expected.region)
            .context("GC certificate requires a mapped source/replacement region")?;
        let incarnation = self
            .storage
            .gc_storage_incarnation(certificate.expected.region)?;
        ensure!(
            certificate.expected.incarnation_high == incarnation.high
                && certificate.expected.incarnation_low == incarnation.low,
            "GC certificate storage incarnation mismatch"
        );
        ensure!(
            source.reference() == certificate.expected
                && replacement.reference() == certificate.replacement
                && source.kind() == certificate.kind
                && replacement.kind() == certificate.kind
                && !source.unpublished
                && !replacement.unpublished,
            "GC certificate differs from verified source/destination proofs"
        );
        // Caller retains quiescent admission from ranged CRC through this LP.
        // Recheck fixed identity/generation/extent metadata, never rehash bodies.
        let reader = self.gc_page_reader()?;
        for proof in [source, replacement] {
            reader.with_region_view(proof.reference().region, |view| proof.check(view))?;
        }
        // LP transaction identity is independent of the certificate serial.
        let txid = self
            .storage
            .gc_next_relocation_txid(certificate.expected.region)?;
        self.storage.append_gc_record_in_region(
            certificate.expected.region,
            GC_RELOCATION_STREAM,
            txid,
            certificate.epoch,
            certificate.serial,
            &certificate.encode()?,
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
        let marker = {
            let mut sink = log.stream_sink(7);
            let mut publisher = StreamPublisher::new(&mut sink, 7, 8);
            let marker = publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap();
            publisher.publish_commit_lp(marker).unwrap();
            marker
        };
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
        let mut copy = begin_copy(&mut log, source);
        while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
        let (replacement, _) = finish_copy(&mut log, &mut copy);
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
        publish_copy(&mut log, good).unwrap();
        assert_eq!(captured(&log), vec![good]);
    }
}
