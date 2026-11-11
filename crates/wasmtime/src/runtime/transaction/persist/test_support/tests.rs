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

#[test]
#[cfg(feature = "transaction-address-offset")]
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
#[cfg(feature = "transaction-address-offset")]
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
