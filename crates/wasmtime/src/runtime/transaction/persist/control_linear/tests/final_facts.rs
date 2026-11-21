//! Real rollback precedes the moving-only physical projection refusal.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::vm::block_region::{
    ControlPhysicalInventory, FinalCaptureObservationCursor, GC_CARRIER_STREAM, GC_CONTROL_STREAM,
};

// Explicit control image fixture using actual committed carrier/seal LPs.
// This does not claim to exercise producer completeness or admission ordering.
fn append_control(
    native: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) -> Result<()> {
    let bytes = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence,
        payload,
    }
    .encode()?;
    let data = native.stream_cursor(0x4000_0000 | stream);
    let at = native.append_data_record(data, &bytes)?;
    let mut entry = TxLogEntry::new(epoch, txid, (txid << 1) | 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry.set_data_block_generation(native.view().block_meta(at.data_block)?.generation)?;
    entry.seal_crc32();
    native.flush_data_chunk(at.chunk_start_block)?;
    native.fence()?;
    let log = native.stream_cursor(stream);
    let block = native.append_log_entry(log, entry)?;
    native.flush_log_block(block)?;
    native.fence()
}

fn install_logical_only_root(f: &mut Fixture) -> Result<ControlBatchId> {
    super::super::super::test_support::publish_raw_publications_for_test(
        &mut f.log,
        7,
        1,
        &[PendingPublication::persistent_global_root(3, 1, [None])?],
    )?;
    f.native_alias.refresh_from_image()?;
    let inventory = ControlPhysicalInventory::scan(&f.native_alias.view(), 0)?;
    let scope = inventory.scope;
    let (last, commits) = inventory.untrimmed_boundary(&f.native_alias.view(), 7)?;
    let last = last.context("root LP missing")?;
    let closed = ControlLogPosition {
        block: last.log_block,
        generation: last.log_generation,
        sequence: last.block_sequence,
        entry: last.next_entry,
    };
    let genesis = |stream| CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    };
    let id = ControlBatchId {
        scope,
        serial: 1,
        nonce: 11,
    };
    let payloads = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![
                CapturedStream {
                    scope,
                    stream: 7,
                    state: CapturedStreamState::Closed(ControlCut {
                        scope,
                        stream: 7,
                        closed,
                        final_txid: last.final_txid,
                        application_commits: commits,
                        next_object_data_sequence: inventory.streams[&7].next_object_sequence,
                        next_undo_data_sequence: 0,
                        resume: ControlResume::RetainedBoundary(closed),
                    }),
                },
                genesis(GC_CARRIER_STREAM),
                genesis(GC_CONTROL_STREAM),
            ],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            scope,
            next_object_id: 0,
            next_stream_id: 8,
            next_copy_serial: 1,
            next_control_serial: 2,
            next_attempt_nonce: 12,
            next_gc_epoch: 1,
            application_commits: commits,
            forgotten_application_commits: 0,
        }),
        ControlPayload::Global {
            instance: None,
            index: 3,
            version: 1,
            roots: vec![],
        },
    ];
    let mut batch = ControlBatchAccumulator::new(id)?;
    for (index, payload) in payloads.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: index as u64 + 1,
            payload,
        };
        append_control(
            &mut f.native_alias,
            GC_CARRIER_STREAM,
            index as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode()?,
        )?;
        batch.push(carrier)?;
    }
    let (envelope, _) = batch.finish()?;
    append_control(
        &mut f.native_alias,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode()?,
    )?;
    let reader = GcPageReader::from_region_view(&f.native_alias.view())?;
    let selected = Arc::new(
        ValidatedControlBundle::read_selected(&reader, 0)?
            .context("fixture control seal missing")?,
    );
    let policy = f.native_alias.prepare_append_policy(selected, 0)?;
    f.native_alias.install_append_policy(policy)?;
    f.native_alias.refresh_from_image()?;
    f.log = TxDurableLog::open_file_backed_for_execution(
        &f.log_path,
        f.runtime.storage_execution_owner()?,
    )?;
    Ok(id)
}

#[test]
fn typed_final_facts_apply_and_fence_pending_undo_before_logical_root_projection_refusal()
-> Result<()> {
    // A pending undo image under a selected append policy: a build whose
    // image log is the Redo image stream (`LoggingScheme::IMAGE_LOG`) never
    // writes one, and its append policy refuses the undo role.
    if crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG
        != crate::runtime::transaction::persist::DurableDataStream::TMemoryUndo.stream_tag()
    {
        return Ok(());
    }
    let mut f = Fixture::new()?;
    let selected = install_logical_only_root(&mut f)?;
    f.publish_write(11, 99, false, 0)?;
    assert_eq!(f.granule()?, vec![99; TMEMORY_GRANULE_SIZE]);
    let (admission, barrier) = f.capture()?;
    let reader = f.log.gc_page_reader()?;
    let image = std::fs::read(&f.log_path)?;
    let observation = barrier.read_observation(&reader)?;
    let mut cursor = FinalCaptureObservationCursor::new(reader.clone(), &barrier)?;
    let measurement = io_measurement::begin();
    let budget = ReadBudget { bytes: 7, work: 3 };
    let mut done = false;
    for _ in 0..100_000 {
        let p = cursor.step(&barrier, budget)?;
        assert!(p.bytes <= budget.bytes && p.work <= budget.work);
        assert!(p.done || p.bytes > 0 || p.work > 0);
        if p.done {
            done = true;
            break;
        }
    }
    assert!(done);
    let facts = cursor.finish()?;
    assert_eq!(facts.selection().selected().unwrap().id(), selected);
    assert_eq!(facts.nonobjects().facts().roots.len(), 1);
    assert_eq!(facts.rollbacks().len(), 1);
    assert_eq!(f.granule()?, vec![99; TMEMORY_GRANULE_SIZE]);
    let before = io_measurement::snapshot();
    assert_eq!(before.write_attempted_calls, 0);
    let proof = f.log.reconcile_linear_from_observation(
        &f.runtime,
        admission.permit(),
        &barrier,
        &f.config,
        observation,
        facts,
    )?;
    let reconciled = io_measurement::snapshot();
    assert_eq!(proof.rollback_bytes(), TMEMORY_GRANULE_SIZE as u64);
    assert_eq!(
        reconciled.write_successful_bytes - before.write_successful_bytes,
        TMEMORY_GRANULE_SIZE as u64
    );
    assert_eq!(
        reconciled.flush_successful_requested_bytes - before.flush_successful_requested_bytes,
        TMEMORY_GRANULE_SIZE as u64
    );
    assert!(
        reconciled.fence_all_successful_calls + reconciled.fence_data_successful_calls
            > before.fence_all_successful_calls + before.fence_data_successful_calls
    );
    assert_eq!(f.granule()?, vec![10; TMEMORY_GRANULE_SIZE]);
    assert_eq!(
        &std::fs::read(&f.linear_path)?[..TMEMORY_GRANULE_SIZE],
        &vec![10; TMEMORY_GRANULE_SIZE]
    );
    let error = CapturedNonobjects::read_reconciled(&barrier, &reader, 0, &proof).unwrap_err();
    assert!(
        format!("{error:#}").contains("moving control requires exact physical root evidence"),
        "{error:#}"
    );
    let after = io_measurement::snapshot();
    drop(measurement);
    assert_eq!(
        after.write_attempted_calls,
        reconciled.write_attempted_calls
    );
    assert_eq!(
        after.flush_attempted_calls,
        reconciled.flush_attempted_calls
    );
    assert_eq!(
        after.fence_all_attempted_calls + after.fence_data_attempted_calls,
        reconciled.fence_all_attempted_calls + reconciled.fence_data_attempted_calls
    );
    assert_eq!(std::fs::read(&f.log_path)?, image);
    assert_eq!(
        ValidatedControlBundle::read_selected(&reader, 0)?
            .unwrap()
            .id(),
        selected
    );
    f.assert_excluded(&barrier, &reader)?;
    Ok(())
}
