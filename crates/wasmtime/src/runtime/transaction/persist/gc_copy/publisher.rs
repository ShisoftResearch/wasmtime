//! GCRL2 publication through the existing selected-region durability protocol.

use super::*;

impl TxDurableLog {
    /// The caller holds quiescent admission, has joined canonical provenance,
    /// and has checked the expected resident source immediately before this call.
    /// Success commits the certificate, not a resident mapping update. Any append
    /// error requires committed replay before retrying or retiring source bytes.
    /// Source, destination and selected publication region must currently agree;
    /// this method does not route publication to another mapped region.
    pub(crate) fn publish_gc_copy_certificate(
        &mut self,
        certificate: GcCopyCertificate,
    ) -> Result<()> {
        certificate.validate()?;
        self.storage
            .ensure_gc_relocation_region(certificate.expected.region)
            .context("GC certificate requires source, destination and selected publication in the same region")?;
        let incarnation = self
            .storage
            .gc_storage_incarnation(certificate.expected.region)?;
        ensure!(
            certificate.expected.incarnation_high == incarnation.high
                && certificate.expected.incarnation_low == incarnation.low,
            "GC certificate storage incarnation mismatch"
        );
        self.storage.validate_gc_object_ref(certificate.expected)?;
        self.storage
            .validate_gc_object_ref(certificate.replacement)?;
        // The raw reference does not include kind. Bind the certificate's kind
        // to both validated publication headers rather than trusting its enum.
        let reader = self.gc_page_reader()?;
        for reference in [certificate.expected, certificate.replacement] {
            reader.with_region_view(reference.region, |view| {
                let offset = (reference.block as usize)
                    .checked_mul(view.block_size())
                    .and_then(|base| base.checked_add(reference.offset as usize))
                    .context("GC certificate body address overflow")?;
                let header = DataHeader::from_bytes(view.read(offset, 24)?)?;
                ensure!(
                    u32::from(header.kind) == certificate.kind,
                    "GC certificate kind does not match current body"
                );
                Ok(())
            })?;
        }
        // LP transaction identity is independent of the certificate serial.
        let txid = self
            .storage
            .gc_next_relocation_txid(certificate.expected.region)?;
        self.append_gc_record(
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
        let mut copy = log.begin_gc_object_copy(source).unwrap();
        while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
        let (replacement, _) = log.finish_gc_object_copy(&copy).unwrap();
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
        log.publish_gc_copy_certificate(first).unwrap();
        assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 2);
        let mut copy = log.begin_gc_object_copy(first.replacement).unwrap();
        while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
        let (replacement, _) = log.finish_gc_object_copy(&copy).unwrap();
        let second = GcCopyCertificate {
            serial: first.serial + 1,
            predecessor_serial: first.serial,
            expected: first.replacement,
            replacement,
            ..first
        };
        log.publish_gc_copy_certificate(second).unwrap();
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
            assert!(log.publish_gc_copy_certificate(bad).is_err(), "case {case}");
            assert!(captured(&log).is_empty());
            assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 1);
        }
        log.publish_gc_copy_certificate(good).unwrap();
        assert_eq!(captured(&log), vec![good]);
    }
}
