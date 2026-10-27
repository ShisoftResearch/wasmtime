//! Actual PGC1 checkpoints and native physical history removal. The explicit
//! fixture publisher builds real carrier/seal LPs; it is not producer admission.
use super::*;
use crate::runtime::transaction::PAGED_GC_STREAM;
use crate::runtime::transaction::durable_gc::page_store::GcPageStore;
use crate::runtime::transaction::durable_gc::{
    GcView,
    paged::{MIN_FLUSH_BYTES, PagedDurableGc, PagedGcConfig},
};
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::vm::block_region::{
    BLOCK_SIZE, ControlPhysicalInventory, GC_CARRIER_STREAM, GC_CONTROL_STREAM, PersistentGcRegion,
    ValidatedControlBundle,
};

fn checkpoint(path: &Path, epoch: u64, txid: u32) -> Result<GcPageRef> {
    let mut log = TxDurableLog::open_file_backed(path)?;
    let mut collector = PagedDurableGc::new(
        epoch,
        GcView::default(),
        0,
        b"actual-pgc-checkpoint",
        PagedGcConfig::default(),
    )?;
    let mut store = log.gc_page_store(PAGED_GC_STREAM, epoch, 0, txid)?;
    loop {
        if collector.flush_step(&mut store, MIN_FLUSH_BYTES)?.done {
            break;
        }
    }
    collector
        .manifest_ref()
        .context("real PGC checkpoint was not published")
}
fn append_control_record(
    region: &mut FileBackedMemoryBlockRegion,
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
    let data = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(data, &bytes)?;
    let mut entry = TxLogEntry::new(epoch, txid, (txid << 1) | 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry.set_data_block_generation(region.view().block_meta(at.data_block)?.generation)?;
    entry.seal_crc32();
    region.flush_data_chunk(at.chunk_start_block)?;
    region.fence()?;
    let log = region.stream_cursor(stream);
    let block = region.append_log_entry(log, entry)?;
    region.flush_log_block(block)?;
    region.fence()
}

#[test]
fn selected_recovery_real_newer_pgc_manifest_after_superseded_history_is_deleted() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pgc");
    drop(TxDurableLog::create_file_backed(&path, 64)?);
    let old_manifest = checkpoint(&path, 4, 1)?;
    let mut native = FileBackedMemoryBlockRegion::open_for_test(&path)?;
    let inventory = ControlPhysicalInventory::scan(&native.view(), 0)?;
    let scope = inventory.scope;
    let observed = inventory.observe_capture_endpoint(&native.view(), PAGED_GC_STREAM, None)?;
    let old_logs = inventory.streams[&PAGED_GC_STREAM].logs.clone();
    let old_data = inventory.streams[&PAGED_GC_STREAM]
        .object_chunks
        .values()
        .copied()
        .collect::<Vec<_>>();
    let mut streams = vec![CapturedStream {
        scope,
        stream: PAGED_GC_STREAM,
        state: CapturedStreamState::SupersededPrefix(MaintenancePrefix {
            endpoint: observed.endpoint.clone(),
            resume: MaintenanceResume::EmptyFrontier,
            replacement: MaintenanceReplacement::Pgc { through_epoch: 4 },
        }),
    }];
    for stream in [GC_CARRIER_STREAM, GC_CONTROL_STREAM] {
        streams.push(CapturedStream {
            scope,
            stream,
            state: CapturedStreamState::GenesisRetained {
                first_log: None,
                next_log_sequence: 0,
                next_object_data_sequence: 0,
                next_undo_data_sequence: 0,
            },
        });
    }
    streams.sort_by_key(|s| (s.scope, s.stream));
    let id = ControlBatchId {
        scope,
        serial: 1,
        nonce: 11,
    };
    let payloads = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams,
            dependencies: CaptureDependencyPolicy::RetainImmutableLayouts,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 0,
            next_stream_id: 1,
            next_copy_serial: 1,
            next_control_serial: 2,
            next_attempt_nonce: 12,
            next_gc_epoch: 5,
            application_commits: 0,
        }),
    ];
    let mut batch = ControlBatchAccumulator::new(id)?;
    for (ordinal, payload) in payloads.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: ordinal as u64 + 1,
            payload,
        };
        append_control_record(
            &mut native,
            GC_CARRIER_STREAM,
            ordinal as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode()?,
        )?;
        batch.push(carrier)?;
    }
    let (envelope, _) = batch.finish()?;
    append_control_record(
        &mut native,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode()?,
    )?;
    let selected = {
        let reader = GcPageReader::from_region_view(&native.view())?;
        Arc::new(ValidatedControlBundle::read_selected(&reader, 0)?.unwrap())
    };
    let policy = native.prepare_append_policy(selected, 0)?;
    native.install_append_policy(policy)?;
    native.refresh_from_image()?;
    // Actual authorized superseded extents are retired before deliberate wipe.
    // No terminal PGC manifest is fabricated for the old epoch.
    for old in &old_logs {
        assert!(PersistentGcRegion::gc_retire_generation(
            &mut native,
            old.block,
            old.generation,
            true
        )?);
    }
    for &(block, generation) in &old_data {
        assert!(PersistentGcRegion::gc_retire_generation(
            &mut native,
            block,
            generation,
            false
        )?);
    }
    for block in old_logs
        .iter()
        .map(|log| log.block)
        .chain(old_data.iter().map(|&(block, _)| block))
    {
        native.write(block as usize * BLOCK_SIZE, &vec![0; BLOCK_SIZE])?;
        native.flush(block as usize * BLOCK_SIZE, BLOCK_SIZE)?;
    }
    native.fence()?;
    {
        let mut reader = GcPageReader::from_region_view(&native.view())?;
        assert!(reader.read_page(old_manifest).is_err());
    }
    let empty_log = TxDurableLog::open_file_backed(&path)?;
    let reset = empty_log.recover_region_snapshot()?.unwrap();
    assert!(reset.selected_control().is_some());
    assert!(reset.gc_manifest.is_none());
    drop(reset);
    drop(empty_log);
    let newest = checkpoint(&path, 5, observed.endpoint.next_txid)?;
    drop(native);
    let log = TxDurableLog::open_file_backed(&path)?;
    let recovered = log.recover_region_snapshot()?.unwrap();
    assert_eq!(recovered.gc_manifest, Some(newest));
    assert!(recovered.application_frontier.is_empty());
    let mut reader = log.gc_page_reader()?;
    let collector = PagedDurableGc::recover_ref(&mut reader, newest, PagedGcConfig::default())?;
    assert_eq!(collector.epoch(), 5);
    assert_eq!(collector.context(), b"actual-pgc-checkpoint");
    Ok(())
}

mod retirement_tests;
