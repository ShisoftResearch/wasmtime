//! UNLINKED regressions for selected retirement. Parent wires this child only
//! after the current full-suite source checkpoint. No raw descriptor authorizes
//! the retirement calls: each fixture installs actual selected native policies.
use super::*;
use crate::runtime::vm::block_region::ProtectedUncoveredLps;

fn seal(
    region: &mut FileBackedMemoryBlockRegion,
    mut streams: Vec<CapturedStream>,
    dependencies: CaptureDependencyPolicy,
    application_commits: u64,
) -> Result<()> {
    let scope = ControlPhysicalInventory::scan(&region.view(), 0)?.scope;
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
    let values = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams,
            dependencies,
        }),
        ControlPayload::Floors(ControlFloors {
            scope,
            next_object_id: 100,
            next_stream_id: 8,
            next_copy_serial: 1,
            next_control_serial: 2,
            next_attempt_nonce: 12,
            next_gc_epoch: 5,
            application_commits,
            forgotten_application_commits: 0,
        }),
    ];
    let mut batch = ControlBatchAccumulator::new(id)?;
    for (ordinal, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: ordinal as u64 + 1,
            payload,
        };
        append_control_record(
            region,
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
        region,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode()?,
    )
}

#[test]
fn protected_uncovered_lps_ignore_covered_crc_and_impossible_pointer_but_keep_pending_undo()
-> Result<()> {
    let mut f = Fixture::new()?;
    // A real final LP for an obsolete dead publication. Its impossible body is
    // never read under the later selected boundary; no root makes it live.
    let mut old = TxLogEntry::new(
        crate::runtime::vm::pack_object_granule_id(PackedGranuleDomain::TStruct, 42)?,
        1,
        3,
        u32::MAX,
        0,
    );
    old.seal_crc32();
    let stream = f.native_alias.stream_cursor(7);
    let log_block = f.native_alias.append_log_entry(stream, old)?;
    f.native_alias.flush_log_block(log_block)?;
    f.native_alias.fence()?;
    let replacement = vec![99; TMEMORY_GRANULE_SIZE];
    let undo = f
        .memory
        .prepare_tmemory_undo_record(None, 0, 0, &replacement)?;
    {
        let mut sink = f.log.stream_sink(7);
        let mut publisher = StreamPublisher::new(&mut sink, 7, 2);
        publisher.publish_tmemory_undo_before_in_place_write(&undo)?;
    }
    f.memory.commit_staged_tmemory_granule(0, &replacement)?;
    f.native_alias.refresh_from_image()?;
    let inventory = ControlPhysicalInventory::scan(&f.native_alias.view(), 0)?;
    let scope = inventory.scope;
    let physical = &inventory.streams[&7];
    let header = f.native_alias.view().log_block_header(log_block)?;
    assert_eq!(header.entry_count, 2);
    let closed = ControlLogPosition {
        block: log_block,
        generation: f.native_alias.view().block_meta(log_block)?.generation,
        sequence: header.block_seq,
        entry: 1,
    };
    let &(undo_chunk, undo_generation) = physical.undo_chunks.values().next().unwrap();
    let undo_span = f.native_alias.view().block_meta(undo_chunk)?.chunk_blocks;
    let captured = CapturedStream {
        scope,
        stream: 7,
        state: CapturedStreamState::Closed(ControlCut {
            scope,
            stream: 7,
            closed,
            final_txid: 1,
            application_commits: 1,
            next_object_data_sequence: physical.next_object_sequence,
            next_undo_data_sequence: physical.next_undo_sequence,
            resume: ControlResume::RetainedBoundary(closed),
        }),
    };
    seal(
        &mut f.native_alias,
        vec![captured],
        CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        1,
    )?;
    // The selected boundary makes these covered bytes irrelevant. A retained
    // whole-block CRC/pointer loop would reject this legitimate selected read.
    let entry_at = log_block as usize * BLOCK_SIZE + core::mem::size_of_val(&header);
    f.native_alias
        .write(entry_at + 24, &(old.crc32 ^ 1).to_le_bytes())?;
    f.native_alias.flush(entry_at + 24, 4)?;
    f.native_alias.fence()?;
    f.log
        .restore_control_writer_authority()
        .context("restore selected policies after alias publication")?;
    let reader = f.log.gc_page_reader()?;
    let selected = ValidatedControlBundle::read_selected(&reader, 0)?.unwrap();
    let protected = ProtectedUncoveredLps::read(&reader, &selected)?;
    assert!(protected.protects_extent(scope, log_block, 1, closed.generation, true)?);
    assert!(protected.protects_extent(scope, undo_chunk, undo_span, undo_generation, false)?);
    let before = std::fs::read(&f.log_path)?;
    let admission = f.runtime.begin_durable_gc_with_policy()?;
    f.runtime.set_durable_gc_pending(true)?;
    let mut cursor = f
        .log
        .prepare_control_retirement(&f.runtime, admission.permit())?;
    let report =
        f.log
            .retire_control_history_step(&mut cursor, &f.runtime, admission.permit(), 64)?;
    assert!(report.done);
    assert_eq!(report.retired_bytes, 0);
    assert_eq!(std::fs::read(&f.log_path)?, before);
    let recovered = f.log.recover_region_snapshot()?.unwrap();
    assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
    assert_eq!(
        recovered.tmemory_undo_rollbacks[0].old_granule_bytes,
        vec![10; TMEMORY_GRANULE_SIZE]
    );
    Ok(())
}

#[test]
fn closed_pgc_observation_does_not_grant_log_or_data_retirement_permission() -> Result<()> {
    let mut f = Fixture::new()?;
    let mut collector = PagedDurableGc::new(
        4,
        GcView::default(),
        0,
        b"retained-pgc",
        PagedGcConfig::default(),
    )?;
    {
        let mut store = f.log.gc_page_store(PAGED_GC_STREAM, 4, 0, 1)?;
        while !collector.flush_step(&mut store, MIN_FLUSH_BYTES)?.done {}
    }
    let manifest = collector.manifest_ref().unwrap();
    f.native_alias.refresh_from_image()?;
    let inventory = ControlPhysicalInventory::scan(&f.native_alias.view(), 0)?;
    let scope = inventory.scope;
    let physical = &inventory.streams[&PAGED_GC_STREAM];
    let observed =
        inventory.observe_capture_endpoint(&f.native_alias.view(), PAGED_GC_STREAM, None)?;
    // Application-only endpoint accounting intentionally supplies no
    // last_committed value for PGC. Bind this retained observation to the
    // actual singleton PGC final LP instead of inventing an application LP.
    let actual_log = physical
        .logs
        .last()
        .context("real PGC checkpoint has no log")?;
    let actual_header = f.native_alias.view().log_block_header(actual_log.block)?;
    let last = actual_header
        .entry_count
        .checked_sub(1)
        .context("real PGC log is empty")?;
    let actual_lp = f
        .native_alias
        .view()
        .log_block_entry(actual_log.block, last)?;
    assert!(actual_lp.validate_crc32());
    assert_eq!(actual_lp.role()?, TxLogEntryRole::Gc);
    assert_ne!(actual_lp.tx_meta & 1, 0);
    assert_eq!(actual_lp.logical_id, 4);
    let boundary = ControlLogPosition {
        block: actual_log.block,
        generation: actual_log.generation,
        sequence: actual_log.sequence,
        entry: actual_header.entry_count,
    };
    let captured = CapturedStream {
        scope,
        stream: PAGED_GC_STREAM,
        state: CapturedStreamState::Closed(ControlCut {
            scope,
            stream: PAGED_GC_STREAM,
            closed: boundary,
            final_txid: actual_lp.tx_meta >> 1,
            application_commits: 0,
            next_object_data_sequence: physical.next_object_sequence,
            next_undo_data_sequence: physical.next_undo_sequence,
            // Structurally valid observation; maintenance policy must not turn it
            // into the distinct SupersededPrefix authority this image lacks.
            resume: ControlResume::FullyRetiredEmpty {
                next_log_sequence: observed.endpoint.next_log_sequence,
            },
        }),
    };
    let old_logs = physical.logs.clone();
    seal(
        &mut f.native_alias,
        vec![captured],
        CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        0,
    )?;
    f.log
        .restore_control_writer_authority()
        .context("restore selected policies after alias publication")?;
    let before = std::fs::read(&f.log_path)?;
    let admission = f.runtime.begin_durable_gc_with_policy()?;
    f.runtime.set_durable_gc_pending(true)?;
    let mut cursor = f
        .log
        .prepare_control_retirement(&f.runtime, admission.permit())?;
    let report =
        f.log
            .retire_control_history_step(&mut cursor, &f.runtime, admission.permit(), 64)?;
    assert!(report.done);
    assert_eq!(report.retired_bytes, 0);
    assert_eq!(std::fs::read(&f.log_path)?, before);
    let mut reader = f.log.gc_page_reader()?;
    for old in old_logs {
        reader.with_region_view(0, |view| {
            assert!(view.block_meta(old.block)?.is_active_or_sealed()?);
            Ok(())
        })?;
    }
    assert_eq!(
        PagedDurableGc::recover_ref(&mut reader, manifest, PagedGcConfig::default())?.epoch(),
        4
    );
    assert_eq!(
        f.log.recover_region_snapshot()?.unwrap().gc_manifest,
        Some(manifest)
    );
    Ok(())
}
