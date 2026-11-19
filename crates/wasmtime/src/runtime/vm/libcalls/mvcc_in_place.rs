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
    for entry in homes.entries.iter_mut().filter(|entry| !entry.logged) {
        let marker = store
            .store_opaque_mut()
            .transaction_state_mut()
            .publish_object_image_before_commit(stream_id, txid, &entry.update)?;
        terminal.final_marker = Some(marker);
        entry.logged = true;
    }
    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterHomeImageLogged)?;
    for entry in homes.entries.iter_mut().filter(|entry| !entry.written) {
        entry.write_started = true;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .write_object_home(stream_id, txid, &entry.update)?;
        entry.written = true;
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterHomeInstall)?;
    }
    Ok(())
}

/// After the commit point: bump each written object's local slot version, the
/// way the single-version commit does after its in-place install.
pub(super) fn note_mvcc_home_versions(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    if homes.versions_noted {
        return Ok(());
    }
    for entry in &homes.entries {
        store
            .store_opaque_mut()
            .transaction_object_table_mut()
            .note_home_updated(entry.update.object_id)?;
    }
    homes.versions_noted = true;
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
        let published = homes.store.publish_object(entry.update.object_id);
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
            .abort_pre_image(&commit, entry.update.object_id)
            .map_err(|error| crate::format_err!("in-place home rollback failed: {error}"))?;
        entry.flipped = true;
    }
    Ok(())
}
