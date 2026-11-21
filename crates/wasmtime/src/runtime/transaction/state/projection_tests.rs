use super::super::object_value::{
    object_read_counters_for_test, reset_object_read_counters_for_test,
};
use super::*;

fn no_payload_copy_or_decode() {
    let c = object_read_counters_for_test();
    assert_eq!(
        (
            c.payload_clone_calls,
            c.payload_cloned_values,
            c.payload_clone_capacity_bytes,
            c.payload_decode_allocations,
            c.payload_decoded_values,
            c.payload_decode_capacity_bytes
        ),
        (0, 0, 0, 0, 0, 0),
        "{c:?}"
    );
}

#[test]
fn object_read_projection_local_and_staged_read_after_write_without_vec_clone() {
    clear_current_thread_transaction_for_test();
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.begin().unwrap();
    let array = state
        .allocate_transaction_local_array(vec![ObjectValue::I32(7); 8192], None)
        .unwrap();
    let structure = state
        .allocate_transaction_local_struct(
            vec![ObjectValue::I32(11), ObjectValue::Ref(Some(array))],
            None,
        )
        .unwrap();
    reset_object_read_counters_for_test();
    assert_eq!(state.read_array_len(&mut objects, array).unwrap(), 8192);
    assert_eq!(
        state.read_array_element(&mut objects, array, 8191).unwrap(),
        ObjectValue::I32(7)
    );
    assert_eq!(
        state.read_struct_field(&mut objects, structure, 1).unwrap(),
        ObjectValue::Ref(Some(array))
    );
    no_payload_copy_or_decode();
    state
        .stage_array_element(&mut objects, array, 8191, ObjectValue::I32(99))
        .unwrap();
    state
        .stage_struct_field(&mut objects, structure, 0, ObjectValue::I32(88))
        .unwrap();
    // Mutation deliberately still takes an owned payload. Its actual copies
    // make this a positive control before isolating the scalar read path.
    assert!(object_read_counters_for_test().payload_cloned_values >= 8192);
    reset_object_read_counters_for_test();
    assert_eq!(
        state.read_array_element(&mut objects, array, 8191).unwrap(),
        ObjectValue::I32(99)
    );
    assert_eq!(state.read_array_len(&mut objects, array).unwrap(), 8192);
    assert_eq!(
        state.read_struct_field(&mut objects, structure, 0).unwrap(),
        ObjectValue::I32(88)
    );
    no_payload_copy_or_decode();
    state.abort().unwrap();
}

#[test]
fn object_read_projection_volatile_reads_and_full_payload_counter_positive_control() {
    clear_current_thread_transaction_for_test();
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let array = objects
        .allocate_array(vec![ObjectValue::I32(41); 4096])
        .unwrap();
    let structure = objects.allocate_struct(vec![ObjectValue::I64(77)]).unwrap();
    state.begin().unwrap();
    reset_object_read_counters_for_test();
    let _ = state.read_object_payload(&mut objects, array).unwrap();
    assert_eq!(object_read_counters_for_test().payload_cloned_values, 4096);
    assert!(
        object_read_counters_for_test().payload_clone_capacity_bytes
            >= 4096 * core::mem::size_of::<ObjectValue>()
    );
    reset_object_read_counters_for_test();
    for index in [0, 1023, 4095] {
        assert_eq!(
            state
                .read_array_element(&mut objects, array, index)
                .unwrap(),
            ObjectValue::I32(41)
        );
    }
    assert_eq!(state.read_array_len(&mut objects, array).unwrap(), 4096);
    assert_eq!(
        state.read_struct_field(&mut objects, structure, 0).unwrap(),
        ObjectValue::I64(77)
    );
    no_payload_copy_or_decode();
    assert!(
        state
            .read_array_element(&mut objects, array, usize::MAX)
            .unwrap_err()
            .to_string()
            .contains("out of bounds array")
    );
    assert!(
        state
            .read_struct_field(&mut objects, array, 0)
            .unwrap_err()
            .to_string()
            .contains("not a struct")
    );
    assert!(
        state
            .read_array_len(&mut objects, structure)
            .unwrap_err()
            .to_string()
            .contains("not an array")
    );
    state.abort().unwrap();
}

#[test]
fn object_read_projection_persistent_permissions_and_staged_precedence_share_full_read_guard() {
    clear_current_thread_transaction_for_test();
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let array = objects
        .allocate_payload_with_persistence(
            ObjectPayload::Array(vec![ObjectValue::I32(17); 32]),
            true,
        )
        .unwrap();
    state.begin().unwrap();
    for request in [
        ObjectRead::Payload,
        ObjectRead::ArrayLen,
        ObjectRead::ArrayElement(0),
    ] {
        assert!(
            state
                .read_object_request(&mut objects, array, request)
                .unwrap_err()
                .to_string()
                .contains("read permission was not acquired")
        );
    }
    state.acquire_object_write(&mut objects, array).unwrap();
    state
        .stage_array_element(&mut objects, array, 0, ObjectValue::I32(88))
        .unwrap();
    reset_object_read_counters_for_test();
    assert_eq!(
        state.read_array_element(&mut objects, array, 0).unwrap(),
        ObjectValue::I32(88)
    );
    assert_eq!(
        state.read_array_element(&mut objects, array, 1).unwrap(),
        ObjectValue::I32(17)
    );
    assert_eq!(state.read_array_len(&mut objects, array).unwrap(), 32);
    no_payload_copy_or_decode();
    state.abort().unwrap();
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn object_read_projection_shared_refresh_materializes_and_replaces_mapped_source() -> Result<()> {
    use super::super::type_layout::TypeLayoutId;
    use crate::runtime::vm::block_region::{
        FileBackedMemoryBlockRegion, publish_committed_global_object_root,
        publish_committed_struct_object, reopen_and_recover_file_backed_region_for_runtime,
    };
    fn entry(
        path: &std::path::Path,
        object: ObjectId,
        version: u32,
        value: u8,
    ) -> Result<PersistentObjectDirectoryEntry> {
        let mut region = FileBackedMemoryBlockRegion::create_for_test(path, 8)?;
        publish_committed_struct_object(
            path,
            7,
            object.object_index,
            version,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &[value],
        )?;
        // Runtime recovery materializes only live objects. This shared-entry
        // fixture is intended to represent a live committed publication.
        publish_committed_global_object_root(path, 8, object.object_index)?;
        region.refresh_from_image()?;
        let recovered = reopen_and_recover_file_backed_region_for_runtime(path)?;
        let winner = recovered
            .committed_object_winners()?
            .into_iter()
            .find(|w| w.object_id == object.object_index)
            .context("missing test publication")?;
        Ok(PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: winner.version,
            type_layout_id: winner.type_layout_id,
            runtime_type_index: None,
            record_source: Some(PersistentObjectRecordSource {
                mapped_source: recovered
                    .cloned_mapped_region_source()
                    .context("no mapped source")?,
                location: PersistentObjectRecordLocation {
                    data_block: winner.data_block,
                    data_offset: winner.data_offset,
                    data_record_offset: u64::try_from(winner.data_record_offset)?,
                    record_len: winner.record_len,
                },
            }),
        })
    }
    clear_current_thread_transaction_for_test();
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let temp = tempfile::tempdir()?;
    let object = ObjectId { object_index: 41 };
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut state = TransactionState::default();
    for (version, value) in [(1, 7), (2, 22)] {
        runtime.install_persistent_object_directory_entries([entry(
            &temp.path().join(format!("{version}.bin")),
            object,
            version,
            value,
        )?])?;
        state.begin_with_region_runtime(&runtime)?;
        // Acquire against shared metadata without first materializing a local
        // table slot: scalar reads must still perform the shared refresh.
        state.acquire_granule_read(
            GranuleId::Object { object_id: object },
            runtime.persistent_object_directory_version(object)?,
        )?;
        assert_eq!(
            state.read_struct_field(&mut objects, object, 0)?,
            ObjectValue::I32(i32::from(value))
        );
        assert_eq!(objects.live_count(), 1);
        assert!(objects.current_record_is_persistent_mapped_for_test(object)?);
        reset_object_read_counters_for_test();
        for _ in 0..8 {
            assert_eq!(
                state.read_struct_field(&mut objects, object, 0)?,
                ObjectValue::I32(i32::from(value))
            );
        }
        no_payload_copy_or_decode();
        assert_eq!(
            object_read_counters_for_test().projected_mapped_bytes,
            8 * 20
        );
        state.abort()?;
    }
    Ok(())
}

#[cfg(feature = "transaction-mvcc")]
mod mvcc_cases {
    use super::*;

    #[test]
    fn object_read_projection_mvcc_old_snapshot_staged_and_new_object_invisibility() {
        clear_current_thread_transaction_for_test();
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let runtime = TransactionRegionRuntime::new_for_test();
        let visibility = runtime.visibility_for_test();
        let mut state = TransactionState::default();
        let mut objects = ObjectTable::default();
        let before = ObjectPayload::Array(vec![ObjectValue::I32(11); 4096]);
        let after = ObjectPayload::Array(vec![ObjectValue::I32(22); 8192]);
        let array = objects
            .allocate_payload_with_persistence(before.clone(), true)
            .unwrap();
        let new = objects
            .allocate_payload_with_persistence(
                ObjectPayload::Array(vec![ObjectValue::I32(99)]),
                true,
            )
            .unwrap();
        state.begin_with_region_runtime(&runtime).unwrap();
        state.acquire_object_write(&mut objects, array).unwrap();
        let commit = Arc::new(mvcc::CommitRecord::pending());
        let mut prepare = visibility.runtime().begin_prepare(commit.clone()).unwrap();
        prepare
            .prepare_object(array, || Ok(Some(before)), after.clone())
            .unwrap();
        prepare
            .prepare_object(
                new,
                || Ok(None),
                ObjectPayload::Array(vec![ObjectValue::I32(99)]),
            )
            .unwrap();
        drop(prepare);
        commit.commit(1).unwrap();
        objects
            .install_current_payload_snapshot(array, &after)
            .unwrap();
        state.acquire_object_read(&mut objects, new).unwrap();
        reset_object_read_counters_for_test();
        assert_eq!(state.read_array_len(&mut objects, array).unwrap(), 4096);
        assert_eq!(
            state.read_array_element(&mut objects, array, 4095).unwrap(),
            ObjectValue::I32(11)
        );
        for request in [ObjectRead::ArrayLen, ObjectRead::ArrayElement(0)] {
            assert!(
                state
                    .read_object_request(&mut objects, new, request)
                    .unwrap_err()
                    .to_string()
                    .contains("not visible at transaction snapshot")
            );
        }
        no_payload_copy_or_decode();
        state
            .stage_array_element(&mut objects, array, 0, ObjectValue::I32(77))
            .unwrap();
        reset_object_read_counters_for_test();
        assert_eq!(state.read_array_len(&mut objects, array).unwrap(), 4096);
        assert_eq!(
            state.read_array_element(&mut objects, array, 0).unwrap(),
            ObjectValue::I32(77)
        );
        no_payload_copy_or_decode();
        state.abort().unwrap();
    }

    #[test]
    fn object_read_projection_mvcc_pending_aborted_and_fallback_selection() {
        let runtime = mvcc::MvccRuntime::default();
        let object = ObjectId { object_index: 73 };
        let commit = Arc::new(mvcc::CommitRecord::pending());
        let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
        prepare
            .prepare_object(
                object,
                || Ok(Some(ObjectPayload::Array(vec![ObjectValue::I32(11)]))),
                ObjectPayload::Array(vec![ObjectValue::I32(22)]),
            )
            .unwrap();
        drop(prepare);
        reset_object_read_counters_for_test();
        for aborted in [false, true] {
            if aborted {
                commit.abort().unwrap();
            }
            assert_eq!(
                runtime
                    .read_object_request(
                        u64::MAX - 1,
                        object,
                        ObjectRead::ArrayElement(0),
                        || panic!("present chain must not fall through")
                    )
                    .unwrap(),
                Some(ObjectReadResult::Value(ObjectValue::I32(11)))
            );
        }
        assert_eq!(
            runtime
                .read_object_request(
                    0,
                    ObjectId { object_index: 74 },
                    ObjectRead::ArrayLen,
                    || Ok(Some(ObjectReadResult::Len(9)))
                )
                .unwrap(),
            Some(ObjectReadResult::Len(9))
        );
        no_payload_copy_or_decode();
    }

    #[test]
    fn object_read_projection_volatile_id_reuse_ignores_old_mvcc_history() {
        clear_current_thread_transaction_for_test();
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let runtime = TransactionRegionRuntime::new_for_test();
        let visibility = runtime.visibility_for_test();
        let mut objects = ObjectTable::default();
        let array = objects.allocate_array(vec![ObjectValue::I32(1)]).unwrap();
        let commit = Arc::new(mvcc::CommitRecord::pending());
        let mut prepare = visibility.runtime().begin_prepare(commit.clone()).unwrap();
        prepare
            .prepare_object(
                array,
                || Ok(Some(ObjectPayload::Array(vec![ObjectValue::I32(1)]))),
                ObjectPayload::Array(vec![ObjectValue::I32(2)]),
            )
            .unwrap();
        drop(prepare);
        commit.commit(1).unwrap();
        assert!(objects.free(array).unwrap());
        let replacement = objects
            .allocate_array(vec![ObjectValue::I32(77), ObjectValue::I32(78)])
            .unwrap();
        assert_eq!(array, replacement);
        let mut state = TransactionState::default();
        state.begin_with_region_runtime(&runtime).unwrap();
        state
            .acquire_object_read(&mut objects, replacement)
            .unwrap();
        reset_object_read_counters_for_test();
        assert_eq!(state.read_array_len(&mut objects, replacement).unwrap(), 2);
        assert_eq!(
            state
                .read_array_element(&mut objects, replacement, 1)
                .unwrap(),
            ObjectValue::I32(78)
        );
        no_payload_copy_or_decode();
        state.abort().unwrap();
    }
}
