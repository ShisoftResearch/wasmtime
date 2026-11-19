//! Undo + MVCC: the in-place steps of the MVCC terminal commit (see
//! `transaction/state/mvcc_in_place.rs` for the whole sequence).
use super::*;

/// Before the commit point, after the linear-memory undo images and the
/// object publications: log the undo image of every object written in place,
/// then overwrite the homes. Each undo image is durable before any home is
/// touched, and the pre-images were registered at prepare, so a snapshot
/// reader never reads a home this commit is writing. Resumable: progress is
/// kept per entry.
pub(super) fn install_mvcc_home_values(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    #[cfg(not(test))]
    let _ = visibility;
    let (stream_id, txid) = (terminal.stream_id, terminal.txid);
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    ensure!(
        homes.registered,
        "in-place homes must be registered before they are written"
    );
    // Out-of-place entries have no home write: their new record is a
    // publication, installed after the commit point.
    for entry in homes.entries.iter_mut().filter(|entry| !entry.logged) {
        let Some(update) = entry.update.as_ref() else {
            continue;
        };
        let marker = store
            .store_opaque_mut()
            .transaction_state_mut()
            .publish_object_image_before_commit(stream_id, txid, update)?;
        terminal.final_marker = Some(marker);
        entry.logged = true;
    }
    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterHomeImageLogged)?;
    for entry in homes.entries.iter_mut().filter(|entry| !entry.written) {
        let Some(update) = entry.update.as_ref() else {
            continue;
        };
        entry.write_started = true;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .write_object_home(stream_id, txid, update)?;
        entry.written = true;
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterHomeInstall)?;
    }
    Ok(())
}

/// After the commit point, once the publications are installed and before
/// the commit record is stamped: move each out-of-place entry to its new
/// record (`relocate_mvcc_out_of_place_homes`), then bump each in-place
/// object's local slot version, the way the single-version commit does after
/// its in-place install.
pub(super) fn note_mvcc_home_versions(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    relocate_mvcc_out_of_place_homes(store, terminal)?;
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    if homes.versions_noted {
        return Ok(());
    }
    for entry in homes.entries.iter().filter(|entry| entry.update.is_some()) {
        store
            .store_opaque_mut()
            .transaction_object_table_mut()
            .note_home_updated(entry.id)?;
    }
    homes.versions_noted = true;
    Ok(())
}

/// After the commit point, once the out-of-place publications are installed
/// and before the commit record is stamped: point each out-of-place entry
/// (still pending, so no reader sees it) at the object's new record, which
/// its `InHome` now stands for. The GC marker's E read follows that location.
fn relocate_mvcc_out_of_place_homes(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    let commit = terminal.commit.clone();
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    for entry in homes
        .entries
        .iter_mut()
        .filter(|entry| entry.update.is_none() && !entry.relocated)
    {
        let (home, _) = store
            .store_opaque_mut()
            .transaction_object_table_mut()
            .current_home_record(entry.id)?
            .context("an out-of-place publication left the object without a mapped record")?;
        homes
            .store
            .relocate_home(&commit, entry.id, home)
            .map_err(|error| crate::format_err!("in-place home relocation failed: {error}"))?;
        entry.home = home;
        entry.relocated = true;
    }
    Ok(())
}

/// After the coordinator stamped the commit record (which the store's entries
/// share): publish every written object in the store, which drops the
/// pre-images no snapshot or GC pin needs. The chains stay resident: MVCC
/// certification reads their newest stamp (they go at a rebase or when
/// nothing can need them, `release_collapsed_in_place_chains`).
pub(super) fn publish_mvcc_homes(terminal: &mut SelectedMvccTerminalCommitState) -> Result<()> {
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    if homes.published || homes.entries.is_empty() {
        return Ok(());
    }
    ensure!(
        matches!(
            terminal.commit.state(),
            crate::runtime::transaction::commit_record::CommitState::Committed(_)
        ),
        "in-place homes are published only after their commit record"
    );
    for entry in &homes.entries {
        // Undo publication only prunes RAM entries; it cannot fail in a way
        // that changes the committed outcome.
        let published = homes.store.publish_object(entry.id);
        debug_assert!(published.is_ok(), "Undo publish cannot fail");
    }
    homes.published = true;
    Ok(())
}

/// Abort before the commit point, after the commit record was aborted: for
/// each object, newest first, restore the home from its pre-image if its
/// write began (the same durable overwrite recovery would do from the undo
/// image), then remove the pending entry and flip the pre-image back to
/// `InHome`. The order keeps every reader on the pre-image until the home
/// holds it again. The caller removes the domains' pending versions after.
/// A failure keeps the progress for an explicit retry.
pub(super) fn rollback_mvcc_home_values(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    #[cfg(not(test))]
    let _ = visibility;
    let (stream_id, txid) = (terminal.stream_id, terminal.txid);
    let commit = terminal.commit.clone();
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    if !homes.registered {
        return Ok(());
    }
    for entry in homes.entries.iter_mut().rev() {
        if entry.flipped {
            continue;
        }
        if entry.write_started && !entry.restored {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .restore_object_home(stream_id, txid, &entry.home, &entry.before)?;
            entry.restored = true;
            #[cfg(test)]
            visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
        }
        homes
            .store
            .abort_pre_image(&commit, entry.id)
            .map_err(|error| crate::format_err!("in-place home rollback failed: {error}"))?;
        entry.flipped = true;
    }
    Ok(())
}
