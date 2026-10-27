use super::*;

fn publication() -> PendingPublication {
    PendingPublication::tmemory_for_test(0x1000_0000_0000_002a, 7, &[5; 8])
}
fn provisional(log: &mut TxDurableLog, txid: u32) -> PendingCommitLogEntry {
    let mut sink = log.stream_sink(7);
    StreamPublisher::new(&mut sink, 7, txid)
        .publish_object_publication_before_commit(&publication())
        .unwrap()
}
fn commit(log: &mut TxDurableLog, txid: u32, marker: PendingCommitLogEntry) -> Result<()> {
    let mut sink = log.stream_sink(7);
    StreamPublisher::new(&mut sink, 7, txid).publish_commit_lp_deferred_retirement(marker)
}

#[test]
fn commit_receipt_publisher_rejects_wrong_txid_and_data_region_before_mutation() {
    let mut log = TxDurableLog::default();
    let marker = provisional(&mut log, 11);
    assert!(commit(&mut log, 12, marker).is_err());
    assert_eq!(log.log_entries_for_test(7)[0].tx_meta & 1, 0);
    let mut wrong = marker;
    wrong.durable_region_index = 1;
    assert!(commit(&mut log, 11, wrong).is_err());
    assert_eq!(log.log_entries_for_test(7)[0].tx_meta & 1, 0);
    commit(&mut log, 11, marker).unwrap();
    commit(&mut log, 11, marker).unwrap(); // lost acknowledgement, exact same LP
}

#[test]
fn commit_receipt_memory_actor_and_monotonic_append_ordinal_are_distinct() {
    let mut first = TxDurableLog::default();
    let mut second = TxDurableLog::default();
    let old = provisional(&mut first, 11);
    let other = provisional(&mut second, 11);
    assert!(matches!(
        old.receipt.identity,
        AppendIdentity::Volatile { .. }
    ));
    assert_eq!(old.receipt.preimage(), other.receipt.preimage());
    assert!(commit(&mut second, 11, old).is_err());
    commit(&mut second, 11, other).unwrap();
    let entry = old.receipt.preimage();
    let later = first.storage.append_log_entry(7, entry).unwrap();
    assert_ne!(old.receipt, later);
    assert!(commit(&mut first, 11, old).is_err());
    let replacement = PendingCommitLogEntry {
        receipt: later,
        ..old
    };
    commit(&mut first, 11, replacement).unwrap();
}

#[test]
fn commit_receipt_actual_file_marker_rejects_reused_refreshed_log_then_new_marker_commits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("backend-aba");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let old = provisional(&mut log, 11);
    let native = old.receipt.native_receipt().unwrap();
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    use crate::runtime::vm::block_region::PersistentGcRegion;
    let kind = image
        .view()
        .block_meta(native.block())
        .unwrap()
        .kind()
        .unwrap();
    image.retire_chunk_for_gc(native.block(), kind).unwrap();
    image.fence().unwrap();
    drop(image);
    drop(log);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    // The original data pointer and full provisional payload remain identical.
    // Actual backend append returns the replacement generation's receipt.
    let fresh = log.storage.append_log_entry(7, native.preimage()).unwrap();
    let current = fresh.native_receipt().unwrap();
    assert_eq!(
        (
            current.block(),
            current.sequence(),
            current.entry(),
            current.preimage()
        ),
        (
            native.block(),
            native.sequence(),
            native.entry(),
            native.preimage()
        )
    );
    assert!(current.generation() > native.generation());
    assert!(commit(&mut log, 11, old).is_err());
    let marker = PendingCommitLogEntry {
        receipt: fresh,
        ..old
    };
    commit(&mut log, 11, marker).unwrap();
    commit(&mut log, 11, marker).unwrap();
    drop(log);
    let image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert_eq!(
        image
            .view()
            .log_block_entry(current.block(), current.entry())
            .unwrap()
            .tx_meta
            & 1,
        1
    );
}

#[test]
fn commit_receipt_file_backend_lost_ack_across_reopen_is_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("backend-retry");
    let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
    let marker = provisional(&mut log, 11);
    commit(&mut log, 11, marker).unwrap();
    drop(log);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    commit(&mut log, 11, marker).unwrap();
    assert_eq!(
        log.log_entries_for_test(7)
            .iter()
            .filter(|entry| entry.tx_meta & 1 != 0)
            .count(),
        1
    );
}

#[test]
fn commit_receipt_sink_rejects_publisher_stream_instead_of_deriving_it_from_txid() {
    let mut log = TxDurableLog::default();
    let mut sink = log.stream_sink(7);
    let result = StreamPublisher::new(&mut sink, 8, 11)
        .publish_object_publication_before_commit(&publication());
    assert!(result.is_err());
    assert!(log.log_entries_for_test(7).is_empty());
}
