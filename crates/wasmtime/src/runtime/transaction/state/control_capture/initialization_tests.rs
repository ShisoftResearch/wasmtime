//! Real initialization observes the whole provenance set before enabling copy
//! preparation. These tests reuse the parent's committed native fixtures.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, io_measurement};

fn assert_no_writes(io: &io_measurement::Snapshot) {
    assert_eq!(io.write_attempted_calls, 0);
    assert_eq!(io.flush_attempted_calls, 0);
    assert_eq!(
        io.fence_all_attempted_calls + io.fence_data_attempted_calls,
        0
    );
}

#[test]
fn initialization_tiny_budgets_match_legacy_context_before_real_preparation_handoff() -> Result<()>
{
    for budget in [
        ReadBudget { bytes: 1, work: 1 },
        ReadBudget { bytes: 56, work: 3 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("initialize-handoff");
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &path,
            128,
            None,
            runtime.storage_execution_owner()?,
        )?;
        seed(&mut log)?;
        let mut objects = install(&mut log, &runtime)?;
        let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
            &path,
            Some(runtime.storage_execution_owner()?),
        )?;
        runtime.set_durable_gc_pending(true)?;
        let permit = runtime.begin_durable_gc_for_test()?;
        let mut legacy = log.gc_page_reader()?.capture_copy_context()?;
        // Source binding requires genuine complete body validation. A raw
        // extent/address is deliberately not substituted for this proof.
        let mut sources = Vec::new();
        for object_index in [1, 2] {
            let entry = runtime
                .persistent_object_directory_entry(ObjectId { object_index })?
                .context("fixture resident source missing")?;
            let mut validation =
                GcObjectValidation::from_extent(log.describe_gc_resident_object_extent(&entry)?)?;
            while !log.validate_gc_object_step(&mut validation, 56, 1)?.done {}
            sources.push(validation.finish()?);
        }
        let image = std::fs::read(&path)?;
        let measurement = io_measurement::begin();
        let mut initializing = ControlInitializationCursor::begin(&mut log, &runtime, &permit)?;
        assert!(runtime.begin_user_transaction_region().is_err());
        assert!(log.prepare_publication_target(&runtime).is_err());
        assert!(alias.alloc_log_block(0x2000_0040, 0).is_err());
        let mut done = false;
        for _ in 0..1_000_000 {
            let progress = initializing.step(&permit, budget)?;
            assert!(progress.bytes <= budget.bytes && progress.work <= budget.work);
            let (synchronous_calls, _) = initializing.take_unbounded_selection_progress();
            assert!(
                progress.done || progress.work > 0 || progress.bytes > 0 || synchronous_calls > 0
            );
            if progress.done {
                done = true;
                break;
            }
        }
        assert!(done, "finite initialization did not complete");
        let mut initialized = initializing.finish(&mut log, &permit)?;
        initialized.preparation.validate()?;
        assert_eq!(initialized.owners.selection.inventories().len(), 1);
        for source in &sources {
            let expected = source.reference();
            assert_eq!(
                initialized
                    .context
                    .prepare_source(expected, source.kind())?,
                legacy.prepare_source(expected, source.kind())?,
            );
            assert_eq!(
                initialized.context.max_serial(GcCopyScope::of(expected)),
                legacy.max_serial(GcCopyScope::of(expected))
            );
        }
        assert!(runtime.durable_stream_allocator_floor()? >= 8);
        assert!(runtime.begin_user_transaction_region().is_err());
        assert!(alias.alloc_log_block(0x2000_0040, 0).is_err());
        let io = io_measurement::snapshot();
        drop(measurement);
        assert_no_writes(&io);
        assert_eq!(std::fs::read(&path)?, image);

        // Only the completed handoff enables the real preparation writer.
        // Complete its ordinary native path without fabricating certificates.
        let mut prepared = PreparedControlCapture::from_initialized(initialized, 1);
        let mut ready = false;
        for _ in 0..10_000 {
            if prepared.step(&mut log, &runtime, &mut objects, 56)?.ready {
                ready = true;
                break;
            }
        }
        assert!(ready, "native preparation did not finish after handoff");
        let (barrier, certificates) = prepared.into_captured_objects(&permit)?;
        barrier.validate_reader(&log.gc_page_reader()?)?;
        assert_eq!(certificates.len(), 2);
        for object_index in [1, 2] {
            assert_eq!(
                objects.payload(ObjectId { object_index })?,
                ObjectPayload::Struct(vec![ObjectValue::I32(70 + object_index as i32)])
            );
        }
        assert!(runtime.begin_user_transaction_region().is_err());
    }
    Ok(())
}

#[test]
fn initialization_cannot_finish_or_publish_allocator_floor_from_partial_input() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("initialize-partial");
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &path,
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let floor = runtime.durable_stream_allocator_floor()?;
    let image = std::fs::read(&path)?;
    let measurement = io_measurement::begin();
    let initializing = ControlInitializationCursor::begin(&mut log, &runtime, &permit)?;
    let mut cycle = ControlCaptureCycle::Initializing(initializing);
    assert!(
        cycle.preparing_mut().is_err(),
        "partial initialization exposed the copy writer"
    );
    let ControlCaptureCycle::Initializing(mut initializing) = cycle else {
        bail!("initialization unexpectedly advanced without a step")
    };
    let zero = initializing.step(&permit, ReadBudget { bytes: 0, work: 0 })?;
    assert_eq!((zero.bytes, zero.work, zero.done), (0, 0, false));
    let first = initializing.step(&permit, ReadBudget { bytes: 1, work: 1 })?;
    assert!(!first.done);
    assert!(initializing.finish(&mut log, &permit).is_err());
    assert_eq!(runtime.durable_stream_allocator_floor()?, floor);
    let io = io_measurement::snapshot();
    drop(measurement);
    assert_no_writes(&io);
    assert_eq!(std::fs::read(&path)?, image);
    Ok(())
}

#[test]
fn initialization_rejects_conflicting_dead_old_origin_before_copy_or_retirement() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("initialize-dead-conflict");
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &path,
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    // Object 9 is absent from both durable roots and the resident table.
    // Distinct committed LPs intentionally conflict at v1 even below v2.
    #[cfg(feature = "transaction-address-offset")]
    {
        use crate::runtime::transaction::direct_chain::DirectPublicationKey;
        use crate::runtime::transaction::persist::direct_chain_format::{self, VersionMetadata};
        use crate::runtime::vm::{TxDataRecordHeader, TxLogEntry, pack_object_granule_id};
        // This intentionally corrupt image must be assembled without calling a
        // recovery-backed publication planner between conflicting LPs. Every
        // record still uses the exact native chain framing and real allocator.
        let mut writer = FileBackedMemoryBlockRegion::open_with_execution_owner(
            &path,
            Some(runtime.storage_execution_owner()?),
        )?;
        for (version, txid) in [(1, 4), (1, 5), (2, 6)] {
            let payload = encode_object_record_for_test(
                9,
                version,
                101,
                &ObjectPayload::Struct(vec![ObjectValue::I32(txid as i32)]),
            )?;
            let outer = TxDataRecordHeader {
                logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, 9)?,
                version,
                kind: PackedGranuleDomain::TStruct as u16,
                role: 0,
                payload_len: u32::try_from(payload.len())?,
                type_info: 101,
            };
            let mut object = outer.as_bytes().to_vec();
            object.extend_from_slice(&payload);
            let allocation = direct_chain_format::encode_version_record(
                object,
                VersionMetadata {
                    predecessor: 0,
                    timestamp: u64::from(txid),
                    publication: DirectPublicationKey {
                        stream: 7,
                        transaction: txid,
                    },
                },
            )?;
            let stream = writer.stream_cursor(0x4000_0007);
            let at = writer.append_data_record(stream, &allocation)?;
            writer.flush_data_chunk(at.chunk_start_block)?;
            let mut entry = TxLogEntry::new(
                outer.logical_id,
                version,
                (txid << 1) | 1,
                at.data_block,
                at.data_offset,
            );
            entry.set_data_block_generation(writer.block_generation(at.data_block)?)?;
            entry.seal_crc32();
            let stream = writer.stream_cursor(7);
            let block = writer.append_log_entry(stream, entry)?;
            writer.flush_log_block(block)?;
        }
        writer.fence()?;
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    for (version, txid) in [(1, 4), (1, 5), (2, 6)] {
        let bytes = encode_object_record_for_test(
            9,
            version,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(txid as i32)]),
        )?;
        publish(
            &mut log,
            PendingPublication::persistent_object(
                PackedGranuleDomain::TStruct,
                9,
                version,
                101,
                bytes,
            )?,
            txid,
        )?;
    }
    let legacy_error = log.gc_page_reader()?.capture_copy_context().unwrap_err();
    assert!(
        format!("{legacy_error:#}").contains("distinct committed ordinary origins"),
        "{legacy_error:#}"
    );
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let floor = runtime.durable_stream_allocator_floor()?;
    let image = std::fs::read(&path)?;
    let measurement = io_measurement::begin();
    let mut initializing = ControlInitializationCursor::begin(&mut log, &runtime, &permit)?;
    let mut refused = None;
    for _ in 0..1_000_000 {
        match initializing.step(&permit, ReadBudget { bytes: 1, work: 1 }) {
            Ok(progress) => assert!(
                !progress.done,
                "dead old conflict was hidden by newer input"
            ),
            Err(error) => {
                refused = Some(error);
                break;
            }
        }
    }
    let error = refused.context("conflicting old provenance was not rejected")?;
    assert!(
        format!("{error:#}").contains("distinct committed ordinary origins"),
        "{error:#}"
    );
    assert!(
        initializing
            .step(&permit, ReadBudget { bytes: 56, work: 3 })
            .is_err()
    );
    assert!(initializing.finish(&mut log, &permit).is_err());
    assert_eq!(runtime.durable_stream_allocator_floor()?, floor);
    let io = io_measurement::snapshot();
    drop(measurement);
    assert_no_writes(&io);
    assert_eq!(std::fs::read(&path)?, image);
    Ok(())
}
