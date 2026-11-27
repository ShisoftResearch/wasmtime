//! A wounded transaction's cleanup must not take the granule back from its
//! wounder: the older transaction that wounded it reads and commits as if the
//! victim had never held the lock ("older wins"), and it never observes a
//! value the victim staged (no dirty read).
//!
//! Only `LockBased` and `WoundWait` wound; under every other policy these
//! tests have nothing to set up and return at once.
use super::*;
use crate::runtime::transaction::TransactionConcurrencyPolicy;
use crate::runtime::transaction::concurrency::{ConcurrencyControl, SelectedConcurrencyControl};

const KIND: TransactionConcurrencyPolicy = <SelectedConcurrencyControl as ConcurrencyControl>::KIND;

fn policy_wounds() -> bool {
    matches!(
        KIND,
        TransactionConcurrencyPolicy::LockBased | TransactionConcurrencyPolicy::WoundWait
    )
}

/// A granule whose version the shared runtime keeps and every visibility
/// validates (a data segment is unversioned under MVCC too).
fn granule(index: u32) -> GranuleId {
    GranuleId::TData {
        instance: Some(1),
        data_index: index,
    }
}

/// How the victim learns of the wound and cleans up.
#[derive(Clone, Copy, Debug)]
enum VictimCleanup {
    /// Its commit is refused at `begin_terminal_commit`.
    TerminalCommit,
    /// It aborts as the active transaction of its state.
    ActiveAbort,
    /// Its state aborts it while it is suspended.
    SuspendedAbort,
}

fn clean_up_victim(
    victim: &mut TransactionState,
    transaction: TransactionId,
    cleanup: VictimCleanup,
) -> Result<()> {
    match cleanup {
        VictimCleanup::TerminalCommit => {
            victim.restore_transaction(Some(transaction))?;
            let error = victim.begin_terminal_commit().unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("transaction was conflict-aborted by another transaction"),
                "{error:?}"
            );
        }
        VictimCleanup::ActiveAbort => {
            victim.restore_transaction(Some(transaction))?;
            victim.abort()?;
        }
        VictimCleanup::SuspendedAbort => {
            assert!(victim.abort_transaction(transaction)?);
        }
    }
    assert!(!victim.transaction_is_open(transaction));
    assert_eq!(current_thread_transaction_for_test(), None);
    Ok(())
}

fn shared_state(runtime: &TransactionRegionRuntime) -> TransactionState {
    let mut state = TransactionState::default();
    state.shared_region_runtime = Some(runtime.clone());
    state
}

/// N2 (2026-11-26): the older transaction wounds a younger writer, the victim
/// cleans up afterwards, and the wounder then commits. Before the fix the
/// victim's cleanup advanced the granule's version and the wounder's commit
/// failed its own read validation with "transaction read conflict: optimistic
/// read version changed".
#[test]
fn older_wounder_commits_after_the_victims_cleanup() -> Result<()> {
    if !policy_wounds() {
        return Ok(());
    }
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    for cleanup in [
        VictimCleanup::TerminalCommit,
        VictimCleanup::ActiveAbort,
        VictimCleanup::SuspendedAbort,
    ] {
        for wound_by_write in [true, false] {
            let case = format!("{cleanup:?}, wound_by_write={wound_by_write}");
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let runtime = TransactionRegionRuntime::new_for_test();
            let (contended, other) = (granule(1), granule(2));

            let mut victim = shared_state(&runtime);
            victim.enter_transaction(younger)?;
            victim.acquire_granule_write(contended, 0)?;
            victim.acquire_granule_write(other, 0)?;
            victim.restore_transaction(None)?;

            let mut wounder = shared_state(&runtime);
            wounder.enter_transaction(older)?;
            if wound_by_write {
                wounder.acquire_granule_write(contended, 0)?;
                assert!(wounder.owns_granule_write(contended), "{case}");
            } else {
                wounder.acquire_granule_read(contended, 0)?;
                assert!(wounder.owns_granule_read(contended), "{case}");
            }
            wounder.restore_transaction(None)?;

            let before = runtime.versioned_granule_version(contended)?;
            clean_up_victim(&mut victim, younger, cleanup)?;
            let after_cleanup = (
                runtime.versioned_granule_version(contended)?,
                runtime.versioned_granule_version(other)?,
            );

            wounder.restore_transaction(Some(older))?;
            // What every later read and the commit do.
            wounder
                .validate_active_read(contended, 0)
                .unwrap_or_else(|error| panic!("{case}: the wounder's read must hold: {error:#}"));
            wounder
                .commit()
                .unwrap_or_else(|error| panic!("{case}: the older wounder must commit: {error:#}"));
            assert_eq!(
                after_cleanup,
                (before, 0),
                "{case}: a wounded transaction changed nothing, so its cleanup keeps the versions"
            );
            assert_eq!(current_thread_transaction_for_test(), None);
            assert_eq!(
                runtime.versioned_granule_version(contended)?,
                before + u64::from(wound_by_write),
                "{case}: only the wounder's committed write advances the version"
            );
        }
    }
    Ok(())
}

/// `LockBased` keeps no read locks, so a younger transaction can take the
/// write lock of a granule the older one has read. When the older one later
/// wounds it over another granule, the victim's cleanup must not invalidate
/// that earlier read either. (Under wound-wait the younger writer would wait
/// for the older reader instead.)
#[test]
fn older_wounder_keeps_earlier_reads_of_the_victims_write_set() -> Result<()> {
    if !matches!(KIND, TransactionConcurrencyPolicy::LockBased) {
        return Ok(());
    }
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let (read_first, contended) = (granule(3), granule(4));

    let mut wounder = shared_state(&runtime);
    wounder.enter_transaction(older)?;
    wounder.acquire_granule_read(read_first, 0)?;
    wounder.restore_transaction(None)?;

    let mut victim = shared_state(&runtime);
    victim.enter_transaction(younger)?;
    victim.acquire_granule_write(read_first, 0)?;
    victim.acquire_granule_write(contended, 0)?;
    victim.restore_transaction(None)?;

    wounder.restore_transaction(Some(older))?;
    wounder.acquire_granule_write(contended, 0)?;
    wounder.restore_transaction(None)?;

    clean_up_victim(&mut victim, younger, VictimCleanup::TerminalCommit)?;

    wounder.restore_transaction(Some(older))?;
    wounder.commit()?;
    assert_eq!(runtime.versioned_granule_version(read_first)?, 0);
    assert_eq!(runtime.versioned_granule_version(contended)?, 1);
    Ok(())
}

/// A lost update the post-wound refresh allowed until 2026-11-26 (`LockBased`;
/// seen as "counter value 199 does not equal expected value 200" in the
/// file-backed hot-key benchmark at 16 workers). The older transaction has
/// read the granule. Its write acquisition samples the version; before the
/// policy runs, another transaction's commit of the granule finishes and a
/// younger transaction takes the write lock. The acquisition then wounds that
/// younger owner, and the refresh that followed every wound overwrote the
/// older transaction's read record with the new version, although it had read
/// the old value: its commit validated and overwrote the other commit. The
/// record of an earlier read must survive the wound, so that the commit is
/// refused.
#[test]
fn wound_does_not_refresh_the_record_of_an_earlier_read() -> Result<()> {
    if !matches!(KIND, TransactionConcurrencyPolicy::LockBased) {
        return Ok(());
    }
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let counter = granule(6);

    // The older transaction reads the counter at version 0.
    let mut reader = shared_state(&runtime);
    reader.enter_transaction(older)?;
    reader.acquire_granule_read(counter, 0)?;
    reader.restore_transaction(None)?;

    // A younger transaction holds the write lock when the policy runs.
    let mut owner = shared_state(&runtime);
    owner.enter_transaction(younger)?;
    owner.acquire_granule_write(counter, 0)?;
    owner.restore_transaction(None)?;

    // The reader's write acquisition: a commit of the counter lands after it
    // sampled version 0. It still wounds the younger owner and gets the lock.
    reader.restore_transaction(Some(older))?;
    reader.commit_granule_after_version_sample_for_test(counter);
    reader.acquire_granule_write(counter, 0)?;
    assert!(reader.owns_granule_write(counter));
    assert_eq!(runtime.versioned_granule_version(counter)?, 1);

    // It read version 0, so it must not commit over version 1.
    let error = reader.validate_active_read(counter, 0).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("transaction read conflict: optimistic read version changed"),
        "{error:?}"
    );
    let error = reader.commit().unwrap_err();
    assert!(
        format!("{error:#}").contains("optimistic read version changed"),
        "{error:#}"
    );
    if reader.active_transaction().is_some() {
        reader.abort()?;
    }
    assert_eq!(current_thread_transaction_for_test(), None);

    clean_up_victim(&mut owner, younger, VictimCleanup::TerminalCommit)?;
    Ok(())
}

/// No dirty read: the wounder reads the committed value of the object it
/// took from the victim, never the value the victim staged, both before and
/// after the victim's cleanup; and its read set validates.
#[test]
fn wounder_never_reads_the_victims_staged_value() -> Result<()> {
    if !policy_wounds() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let durable_log = TxDurableLog::create_file_backed(&dir.path().join("wound-cleanup.bin"), 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let object = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x7154, vec![ObjectValue::I32(1)])?;
    let mut publisher = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x719),
        durable_log,
    );
    publisher.shared_region_runtime = Some(runtime.clone());
    publisher.acquire_object_write(&mut publisher_objects, object)?;
    publisher.stage_struct_field(&mut publisher_objects, object, 0, ObjectValue::I32(11))?;
    commit_active_file_backed_publications_for_test(0x719, &mut publisher_objects, &mut publisher)?;

    let mut victim_objects = ObjectTable::default();
    victim_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(victim_objects.refresh_persistent_object_from_shared_directory(object)?);
    let mut wounder_objects = ObjectTable::default();
    wounder_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(wounder_objects.refresh_persistent_object_from_shared_directory(object)?);

    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let mut victim = shared_state(&runtime);
    victim.enter_transaction(younger)?;
    victim.acquire_object_write(&mut victim_objects, object)?;
    victim.stage_struct_field(&mut victim_objects, object, 0, ObjectValue::I32(100))?;
    assert_eq!(
        victim.read_struct_field(&mut victim_objects, object, 0)?,
        ObjectValue::I32(100),
        "the victim reads its own staged write"
    );
    victim.restore_transaction(None)?;

    let mut wounder = shared_state(&runtime);
    wounder.enter_transaction(older)?;
    wounder.acquire_object_write(&mut wounder_objects, object)?;
    assert!(wounder.owns_object_write(object));
    assert_eq!(
        wounder.read_struct_field(&mut wounder_objects, object, 0)?,
        ObjectValue::I32(11),
        "the wounder reads the committed value while the victim is still open"
    );
    wounder.restore_transaction(None)?;

    clean_up_victim(&mut victim, younger, VictimCleanup::TerminalCommit)?;

    wounder.restore_transaction(Some(older))?;
    assert_eq!(
        wounder.read_struct_field(&mut wounder_objects, object, 0)?,
        ObjectValue::I32(11),
        "and after the victim's cleanup"
    );
    for granule in wounder.active_read_granules()? {
        let version = wounder.current_object_version_for_granule(granule, &wounder_objects)?;
        wounder.validate_active_read(granule, version)?;
    }
    for granule in wounder.active_write_granules()? {
        let version = wounder.current_object_version_for_granule(granule, &wounder_objects)?;
        wounder.validate_active_write(granule, version)?;
    }
    wounder.abort()?;
    assert_eq!(current_thread_transaction_for_test(), None);

    // The victim's Store keeps nothing of the discarded write either: its
    // restart reads the committed value under the unchanged version.
    let restart = TransactionId::from_raw(3);
    victim.enter_transaction(restart)?;
    victim.acquire_object_read(&mut victim_objects, object)?;
    assert_eq!(
        victim.read_struct_field(&mut victim_objects, object, 0)?,
        ObjectValue::I32(11),
        "the victim's restart reads the committed value"
    );
    victim.abort()?;
    assert_eq!(current_thread_transaction_for_test(), None);
    Ok(())
}

/// The skipped bump is specific to a wound. A transaction that aborts on its
/// own still advances its write set's versions, also after it began its
/// terminal commit (the only phase that installs anything), so a reader that
/// recorded the earlier version is refused.
#[test]
fn unwounded_aborts_still_advance_their_write_versions() -> Result<()> {
    let transaction = TransactionId::from_raw(7);
    for terminal in [false, true] {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let runtime = TransactionRegionRuntime::new_for_test();
        let written = granule(5);
        let mut state = shared_state(&runtime);
        state.enter_transaction(transaction)?;
        state.acquire_granule_write(written, 0)?;
        if terminal {
            state.begin_terminal_commit()?;
        }
        state.abort()?;
        assert_eq!(
            runtime.versioned_granule_version(written)?,
            1,
            "terminal={terminal}"
        );
    }
    Ok(())
}
