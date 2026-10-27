//! Real LP publications in two physical regions. These parser fixtures use the
//! explicit raw test sink; no caller boolean sets commit eligibility in recovery.
use super::*;
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;

fn publish(
    path: &Path,
    stream: u32,
    txid: u32,
    logical: u64,
    version: u32,
    bytes: u8,
    committed: bool,
) -> Result<TxLogEntry> {
    let mut log = TxDurableLog::create_file_backed(path, 32)?;
    let undo = PendingGranuleUndo::tmemory(logical, version, vec![bytes; TMEMORY_GRANULE_SIZE]);
    {
        let mut sink = log.stream_sink(stream);
        let mut publisher = StreamPublisher::new(&mut sink, stream, txid);
        let marker = publisher.publish_tmemory_undo_before_in_place_write(&undo)?;
        if committed {
            publisher.publish_commit_lp(marker)?;
        }
    }
    Ok(log.log_entries_for_test(stream)[0])
}
fn cohort(paths: &[std::path::PathBuf]) -> Result<TxDurableLog> {
    let regions = paths
        .iter()
        .map(|path| FileBackedMemoryBlockRegion::open_for_test(path))
        .collect::<Result<Vec<_>>>()?;
    Ok(TxDurableLog::with_backend(
        MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?,
    ))
}

#[test]
fn unsealed_undo_global_region_join_suppresses_obsolete_abort_before_body_read() -> Result<()> {
    let _measurement = io_measurement::begin();
    let directory = tempfile::tempdir()?;
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    let logical = 0x1000_0000_0000_0000;
    let old = publish(&paths[0], 7, 11, logical, 1, 10, false)?;
    publish(&paths[1], 8, 12, logical, 2, 99, true)?;
    // Corrupt only the old aborted body; retain its real valid LP metadata.
    // A per-region eager body read demonstrably fails before the global join.
    {
        let mut native = FileBackedMemoryBlockRegion::open_for_test(&paths[0])?;
        native.write(
            old.data_block as usize * crate::runtime::vm::block_region::BLOCK_SIZE
                + old.data_offset as usize,
            &[0; 24],
        )?;
        native.fence()?;
    }
    let isolated = TxDurableLog::open_file_backed(&paths[0])?;
    assert!(isolated.recover_region_snapshot().is_err());
    drop(isolated);
    let log = cohort(&paths)?;
    let before = io_measurement::snapshot();
    let recovered = log.recover_region_snapshot()?.unwrap();
    let after = io_measurement::snapshot();
    assert!(recovered.selected_control().is_none());
    assert!(recovered.tmemory_undo_rollbacks.is_empty());
    assert_eq!(recovered.application_frontier, BTreeMap::from([(8, 1)]));
    assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
    assert_eq!(after.flush_attempted_calls, before.flush_attempted_calls);
    Ok(())
}

#[test]
fn unsealed_undo_global_region_join_routes_both_required_bodies_and_rebases_locations() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let paths = vec![directory.path().join("zero"), directory.path().join("one")];
    let zero = publish(&paths[0], 7, 11, 0x1000_0000_0000_0000, 1, 10, false)?;
    let one = publish(&paths[1], 8, 12, 0x1000_0000_0000_0001, 1, 20, false)?;
    let log = cohort(&paths)?;
    let recovered = log.recover_region_snapshot()?.unwrap();
    assert!(recovered.application_frontier.is_empty());
    assert_eq!(recovered.tmemory_undo_rollbacks.len(), 2);
    let by_id = recovered
        .tmemory_undo_rollbacks
        .iter()
        .map(|r| (r.logical_id, r))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        by_id[&zero.logical_id].old_granule_bytes,
        vec![10; TMEMORY_GRANULE_SIZE]
    );
    assert_eq!(
        by_id[&one.logical_id].old_granule_bytes,
        vec![20; TMEMORY_GRANULE_SIZE]
    );
    assert_eq!(by_id[&zero.logical_id].data_block, zero.data_block);
    assert_eq!(by_id[&one.logical_id].data_block, 32 + one.data_block);
    Ok(())
}
