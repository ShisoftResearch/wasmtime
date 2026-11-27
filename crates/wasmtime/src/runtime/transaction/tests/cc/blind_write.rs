//! A write grant is not a read: the blind-write contract of
//! `ConcurrencyControl::acquire_granule_write` (M01 1.2), checked for the
//! policy of every build.
//!
//! A policy may record a read version at a write grant (strict 2PL and the
//! lock-table policies, whose tables count a writer as a reader) or not
//! (`LockBased`, `NoWaitAbort`; the ownerless policies record a write
//! version). Either way a blind write validates while its version is
//! unchanged, and a refresh never creates a record. The two differ only for a
//! commit that lands between the caller's version sample and the grant: a
//! policy that records the sampled version refuses the blind writer's commit
//! (conservative), one that does not admits it (the writer read nothing, and
//! its lock excludes every commit after the grant).
use super::*;
use crate::runtime::transaction::TransactionConcurrencyPolicy;
use crate::runtime::transaction::concurrency::{
    ConcurrencyControl, ConcurrencyControlState, SelectedConcurrencyControl,
    TransactionConflictAction,
};

const KIND: TransactionConcurrencyPolicy = <SelectedConcurrencyControl as ConcurrencyControl>::KIND;

/// The policy records the sampled version at a write grant.
fn write_grant_records_read() -> bool {
    matches!(
        KIND,
        TransactionConcurrencyPolicy::StrictTwoPhaseLocking
            | TransactionConcurrencyPolicy::WaitDie
            | TransactionConcurrencyPolicy::WoundWait
    )
}

/// A granule whose version the shared runtime keeps and every visibility
/// validates (a data segment is unversioned under MVCC too).
fn granule(index: u32) -> GranuleId {
    GranuleId::TData {
        instance: Some(2),
        data_index: index,
    }
}

/// Policy level: a blind write is granted, validates as a write and as a
/// read at its version, and a refresh adds no read record.
#[test]
fn a_blind_write_validates_and_a_refresh_creates_no_read_record() -> Result<()> {
    let mut domain = ConcurrencyControlState::default();
    let transaction = TransactionId::from_raw(1);
    let written = granule(1);
    assert!(matches!(
        domain.acquire_granule_write(transaction, written, 5)?,
        TransactionConflictAction::Continue
    ));
    domain.validate_write(transaction, written, 5)?;
    domain.validate_read(transaction, written, 5)?;
    let recorded = domain.read_granules_for_transaction(transaction);
    assert_eq!(
        recorded.contains(&written),
        write_grant_records_read(),
        "{KIND:?}: {recorded:?}"
    );

    // A refresh changes an existing record only.
    let untouched = granule(2);
    domain.refresh_read_version(transaction, untouched, 9);
    assert!(
        !domain
            .read_granules_for_transaction(transaction)
            .contains(&untouched),
        "{KIND:?}: a refresh created a read record"
    );
    domain.release_transaction(transaction);
    assert!(domain.read_granules_for_transaction(transaction).is_empty());
    Ok(())
}

fn shared_state(runtime: &TransactionRegionRuntime) -> TransactionState {
    let mut state = TransactionState::default();
    state.shared_region_runtime = Some(runtime.clone());
    state
}

/// State level, shared runtime: a blind writer commits while nothing else
/// commits the granule; when a commit lands between its version sample and
/// the grant, the policy's choice above decides (owner-based policies only:
/// the ownerless ones validate the write version instead, M01 1.2).
#[test]
fn a_blind_writer_commits_and_an_overtaken_sample_follows_the_policy() -> Result<()> {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();

    let plain = granule(3);
    let mut writer = shared_state(&runtime);
    writer.enter_transaction(TransactionId::from_raw(1))?;
    writer.acquire_granule_write(plain, 0)?;
    writer.commit()?;
    assert_eq!(runtime.versioned_granule_version(plain)?, 1);

    if !<SelectedConcurrencyControl as ConcurrencyControl>::READS_EXCLUDE_COMMITTER {
        return Ok(());
    }
    let overtaken = granule(4);
    let mut writer = shared_state(&runtime);
    writer.enter_transaction(TransactionId::from_raw(2))?;
    writer.commit_granule_after_version_sample_for_test(overtaken);
    writer.acquire_granule_write(overtaken, 0)?;
    assert!(writer.owns_granule_write(overtaken));
    assert_eq!(runtime.versioned_granule_version(overtaken)?, 1);
    let result = writer.commit();
    if write_grant_records_read() {
        let error = format!("{:#}", result.expect_err("the sampled version changed"));
        assert!(
            error.contains("transaction read conflict"),
            "{KIND:?}: {error}"
        );
        if writer.active_transaction().is_some() {
            writer.abort()?;
        }
        // The refused writer installed nothing, but it aborted by itself (it
        // was not wounded), so its abort advances its write set's versions as
        // every such abort does (`bump_aborted_write_granules`; pinned by
        // `wound_cleanup::unwounded_aborts_still_advance_their_write_versions`).
        assert_eq!(runtime.versioned_granule_version(overtaken)?, 2);
    } else {
        result.with_context(|| format!("{KIND:?}: the blind writer read nothing"))?;
        assert_eq!(runtime.versioned_granule_version(overtaken)?, 2);
    }
    assert_eq!(current_thread_transaction_for_test(), None);
    Ok(())
}
