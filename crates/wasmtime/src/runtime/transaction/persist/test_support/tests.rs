use super::*;
use crate::runtime::transaction::type_layout::TypeLayoutId;
use crate::runtime::transaction::{ObjectPayload, ObjectValue, encode_object_record_for_test};

fn scalar() -> PendingPublication {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    PendingPublication::persistent_object(
        PackedGranuleDomain::TStruct,
        41,
        7,
        layout,
        encode_object_record_for_test(
            41,
            7,
            layout,
            &ObjectPayload::Struct(vec![ObjectValue::I32(99)]),
        )
        .unwrap(),
    )
    .unwrap()
}

#[cfg(feature = "transaction-address-offset")]
mod offset {
    use super::*;

    #[test]
    fn fixture_never_admits_an_unbound_native_publisher() -> Result<()> {
        use crate::runtime::vm::block_region::io_measurement;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("unbound");
        let mut log = TxDurableLog::create_file_backed(&path, 32)?;
        let before = std::fs::read(&path)?;
        {
            let _run = io_measurement::begin();
            let mut sink = log.stream_sink(7);
            let error = StreamPublisher::new(&mut sink, 7, 11)
                // Satisfy the independent format precondition so this still tests
                // rejection of an unbound native sink before any storage I/O.
                .with_direct_chain(DirectPublicationPlan {
                    timestamp: 1,
                    ..Default::default()
                })
                .publish_object_publication_before_commit(&scalar())
                .unwrap_err();
            assert!(error.to_string().contains("bound publication"), "{error:#}");
            let io = io_measurement::snapshot();
            assert_eq!(io.write_attempted_calls, 0);
            assert_eq!(io.flush_attempted_calls, 0);
            assert_eq!(io.fence_data_attempted_calls, 0);
            assert_eq!(io.fence_all_attempted_calls, 0);
        }
        assert_eq!(std::fs::read(&path)?, before);
        assert!(log.log_entries_for_test(7).is_empty());
        Ok(())
    }

    #[test]
    fn exact_encoder_rejects_mismatched_identity_and_missing_root_target() {
        let pointer = DurableDataRecordPointer {
            chunk_start_block: 1,
            data_block: 1,
            data_offset: 128,
            data_block_generation: 1,
            durable_region_index: 0,
        };
        let mut corrupted = scalar();
        corrupted.logical_id += 1;
        let error = encode_persisted_publications_for_test(&[corrupted], &[pointer], |_| {
            bail!("unexpected resolver")
        })
        .unwrap_err();
        assert!(
            error.to_string().contains("draft header mismatch"),
            "{error:#}"
        );
        let root = PendingPublication::persistent_global_root(0, 1, [Some(41)]).unwrap();
        let error = encode_persisted_publications_for_test(&[root], &[], |_| {
            bail!("missing exact fixture target")
        })
        .unwrap_err();
        assert!(
            error.to_string().contains("missing exact fixture target"),
            "{error:#}"
        );
    }

    fn stored_chain_metadata(
        log: &TxDurableLog,
        at: PendingCommitLogEntry,
    ) -> Result<direct_chain_format::VersionMetadata> {
        log.gc_page_reader()?
            .with_region_view(at.durable_region_index, |view| {
                use crate::runtime::transaction::TxObjectHeader;
                use crate::runtime::vm::TxDataRecordHeader;
                use core::mem::size_of;
                let offset = at.data_block as usize * view.block_size() + at.data_offset as usize;
                let outer = TxDataRecordHeader::from_bytes(
                    view.read(offset, size_of::<TxDataRecordHeader>())?,
                )?;
                let inner = TxObjectHeader::read_from_prefix(&view.read(
                    offset + size_of::<TxDataRecordHeader>(),
                    size_of::<TxObjectHeader>(),
                )?)?;
                let immutable_len = direct_chain_format::immutable_record_len(outer, inner)?;
                let allocation = view.read(
                    offset,
                    immutable_len + direct_chain_format::AUX_ALLOCATION_BYTES
                        - direct_chain_format::AUX_IMMUTABLE_BYTES,
                )?;
                let metadata = direct_chain_format::metadata(&allocation)?
                    .context("fixture omitted native chain metadata")?;
                assert_eq!(
                    &allocation[immutable_len..],
                    &[0; direct_chain_format::AUX_ALLOCATION_BYTES
                        - direct_chain_format::AUX_IMMUTABLE_BYTES]
                );
                Ok(metadata)
            })
    }

    #[test]
    fn raw_fixture_writes_complete_native_chain_records_and_actual_selected_predecessors()
    -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut log = TxDurableLog::create_file_backed(&directory.path().join("raw-chain"), 32)?;
        let first = publish_raw_publications_for_test(&mut log, 7, 11, &[scalar()])?[0];
        let before = stored_chain_metadata(&log, first)?;
        assert!(before.timestamp > 0);
        assert_eq!(before.predecessor, 0);
        assert_eq!(
            before.publication,
            crate::runtime::transaction::direct_chain::DirectPublicationKey {
                stream: 7,
                transaction: 11
            }
        );
        let layout = TypeLayoutId::DEFAULT_STRUCT.get();
        let changed = PendingPublication::persistent_object(
            PackedGranuleDomain::TStruct,
            41,
            8,
            layout,
            encode_object_record_for_test(
                41,
                8,
                layout,
                &ObjectPayload::Struct(vec![ObjectValue::I32(100)]),
            )?,
        )?;
        let second = publish_raw_publications_for_test(&mut log, 7, 12, &[changed])?[0];
        let after = stored_chain_metadata(&log, second)?;
        assert!(after.timestamp > before.timestamp);
        let predecessor = crate::runtime::transaction::direct_address::PersistentDirectRef::new(
            u64::from(first.data_block) * crate::runtime::vm::block_region::BLOCK_SIZE as u64
                + u64::from(first.data_offset),
            first.data_block_generation,
        )?
        .as_raw();
        assert_eq!(after.predecessor, predecessor);
        assert_eq!(
            after.publication,
            crate::runtime::transaction::direct_chain::DirectPublicationKey {
                stream: 7,
                transaction: 12
            }
        );
        Ok(())
    }

    #[test]
    fn bound_fixture_supplies_explicit_nonzero_native_plan_for_the_issued_scope() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut fixture = PublicationFixture::default();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &directory.path().join("bound-chain"),
            32,
            None,
            fixture.runtime().storage_execution_owner()?,
        )?;
        let member =
            publish_bound_publications_for_test(&mut log, &mut fixture, 19, &[scalar()])?[0];
        let metadata = stored_chain_metadata(&log, member)?;
        assert!(metadata.timestamp > 0);
        assert_eq!(
            metadata.publication,
            crate::runtime::transaction::direct_chain::DirectPublicationKey {
                stream: fixture.stream_id(0),
                transaction: 19,
            }
        );
        Ok(())
    }
}
