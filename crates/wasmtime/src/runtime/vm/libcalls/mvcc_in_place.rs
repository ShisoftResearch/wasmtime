//! In-place homes under MVCC (Undo and Redo): the in-place steps of the
//! MVCC terminal commit (see `transaction/state/mvcc_in_place.rs` for the
//! whole sequence). Every step is a no-op for a commit that registered no
//! object in the home version store, which is every commit of a build whose
//! snapshots do not read the store.
use super::*;

/// Homes are written after the commit point (Redo): the in-place steps log
/// after-images, write no home before the commit point and install through
/// the store afterwards.
const HOMES_AFTER_COMMIT: bool = <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT;

/// Before the commit point, after the linear-memory images and the object
/// publications: log the image of every object written in place (the
/// scheme's image: Undo's before-image, Redo's after-image), then, Undo
/// only, overwrite the homes. Each undo image is durable before any home is
/// touched, and the pre-images were registered at prepare, so a snapshot
/// reader never reads a home this commit is writing. Redo writes no home
/// here: its images are installed after the commit point, as the snapshot
/// horizon allows. Resumable: progress is kept per entry.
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
    if HOMES_AFTER_COMMIT {
        return Ok(());
    }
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
/// share): publish every written object in the store. Undo drops the
/// pre-images no snapshot or GC pin needs. Redo installs the images the pins
/// allow through this Store's sink (the committer's own snapshot is still
/// registered, so its own images wait for a later advance) and retires the
/// images an out-of-place publication made dead; then the commit's redo
/// chunks retire, or wait for its last image (`finish_mvcc_redo_images`).
/// The chains stay resident: MVCC certification reads their newest stamp
/// (they go at a rebase or when nothing can need them,
/// `release_collapsed_in_place_chains`).
pub(super) fn publish_mvcc_homes(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    let stream_id = terminal.stream_id;
    let durable = terminal.lp_published;
    let Some(homes) = terminal.homes.homes.as_mut() else {
        // A Redo commit with linear-memory images only: they were installed
        // before the record was stamped.
        if HOMES_AFTER_COMMIT && durable {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .finish_tmemory_redo_install(stream_id);
        }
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
    if !HOMES_AFTER_COMMIT {
        for entry in &homes.entries {
            // Undo publication only prunes RAM entries; it cannot fail in a
            // way that changes the committed outcome.
            let published = homes.store.publish_object(entry.id);
            debug_assert!(published.is_ok(), "Undo publish cannot fail");
        }
        homes.published = true;
        return Ok(());
    }
    let state = store.store_opaque_mut().transaction_state_mut();
    // The commit is durable and stamped: an install that fails here leaves
    // its image in the store (readers see it there) and the next service
    // point retries; it never changes the outcome.
    let mut install_failed = false;
    for entry in &homes.entries {
        install_failed |= !state.publish_in_home_store_installing(&homes.store, entry.id);
    }
    if install_failed {
        homes.store.request_install_service();
    }
    homes.published = true;
    let group = homes.group.clone();
    if durable {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .finish_mvcc_redo_images(stream_id, group);
    }
    Ok(())
}

/// Abort before the commit point, after the commit record was aborted: for
/// each object, newest first, restore the home from its pre-image if its
/// write began (Undo; the same durable overwrite recovery would do from the
/// undo image), then remove the pending entry and flip what it covered back
/// (Undo: the pre-image; out of place: the frozen entry; Redo in place:
/// nothing, no home was written). The order keeps every reader on the
/// pre-image until the home holds it again. The caller removes the domains'
/// pending versions after. A failure keeps the progress for an explicit
/// retry.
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
                .restore_object_home(stream_id, txid, &entry.home, &entry.image)?;
            entry.restored = true;
            #[cfg(test)]
            visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
        }
        crate::runtime::transaction::MvccInPlaceHomes::abort_entry(
            &homes.store,
            &commit,
            entry,
        )?;
        entry.flipped = true;
    }
    Ok(())
}
