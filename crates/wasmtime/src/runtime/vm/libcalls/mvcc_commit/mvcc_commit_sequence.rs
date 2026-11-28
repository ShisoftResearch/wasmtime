//! The in-place steps of the MVCC terminal commit (see
//! `transaction/state/mvcc_in_place.rs` for the whole sequence). Every step
//! is a no-op for a commit that registered no object in the home version
//! store, which is every commit of a build whose snapshots do not read the
//! store.
//!
//! The steps the schemes share follow each entry's progress flags: logging
//! the images, noting the versions, and the rollback (which restores only a
//! home whose write began). The two steps that differ are the hooks of
//! [`MvccCommitSequence`], implemented beside each scheme:
//!
//! | Step | Hook | Zero | Undo | Redo |
//! |---|---|---|---|---|
//! | images logged, before the commit point | `write_homes_before_commit` | - | write the homes | - (installed after) |
//! | commit record stamped | `publish_homes` | - | publish, drop pre-images no pin needs | install what the pins allow, retire the image chunks |
//!
//! Every impl is compiled in every MVCC build; `SelectedLoggingScheme`
//! picks the one used.
use super::*;
use crate::runtime::transaction::MvccInPlaceHomes;

mod redo;
mod undo;

/// The logging scheme's part of the MVCC terminal commit: the in-place steps
/// whose effect differs by scheme. The commit's in-place state
/// (`MvccInPlaceHomes`) is shared: registration, logging, relocation and
/// rollback act on it the same way for every scheme.
///
/// Implemented by `ZeroLogging` here (the defaults), `UndoLogging` in
/// `mvcc_commit_sequence/undo.rs` and `RedoLogging` in
/// `mvcc_commit_sequence/redo.rs`; the build calls
/// `<SelectedLoggingScheme as MvccCommitSequence>`. Compiled only in MVCC
/// builds (single-version builds use `CommitSequence`). Called only through
/// this module's step functions, which the MVCC terminal commit
/// (`vm/libcalls/mvcc_commit.rs`, M02 2.3.6) runs in order:
/// `install_mvcc_home_values` (ends with `write_homes_before_commit`) before
/// the commit point, `note_mvcc_home_versions` after it, and
/// `publish_mvcc_homes` (calls `publish_homes`) once the coordinator stamped
/// the commit record. Contract: both hooks are resumable, since an MVCC
/// terminal commit can be retried after a fault; they keep their progress
/// in the per-entry flags of `MvccInPlaceHomes` and never redo a finished
/// step. Abort is shared (`rollback_mvcc_home_values`), not a hook.
///
/// # Implementing
///
/// Every scheme implements it, in its own
/// `mvcc_commit/mvcc_commit_sequence/<name>.rs` (Zero in this file, with
/// the defaults: no in-place homes). A scheme with in-place homes overrides
/// `write_homes_before_commit` and `publish_homes`. Checklist: component
/// manual M02 2.7 step 4.
pub(super) trait MvccCommitSequence: LoggingScheme {
    /// Before the commit point, after every in-place image is logged: write
    /// the homes (Undo). Each undo image is durable before any home is
    /// touched, and the pre-images were registered at prepare, so a snapshot
    /// reader never reads a home this commit is writing. Resumable: progress
    /// is kept per entry (`write_started`, then `written`), and a fault after
    /// `write_started` makes the shared rollback restore that home from its
    /// pre-image. Default (Zero, Redo): nothing; Redo installs after the
    /// commit point in `publish_homes`. An error before the decision takes
    /// the pre-decision failure path (`finish_mvcc_pre_decision_failure`).
    fn write_homes_before_commit(
        _store: &mut dyn VMStore,
        _visibility: &Arc<MvccRuntime>,
        _stream_id: u32,
        _txid: u32,
        _homes: &mut MvccInPlaceHomes,
    ) -> Result<()> {
        Ok(())
    }

    /// After the coordinator stamped the commit record (which the store's
    /// entries share): publish the commit's objects in the store. `homes` is
    /// `None` when the commit registered no object; `durable` is whether it
    /// published a commit point. Called once the record is committed; a
    /// retry after `homes.published` is not repeated. Undo publishes each
    /// object, dropping the pre-images no snapshot or GC pin needs; Redo
    /// installs the images the pins allow through this Store's sink (an
    /// install that fails stays in the store and requests the install
    /// service), then, when `durable`, retires or defers the redo chunks.
    /// An implementation sets `homes.published`. Default (Zero): nothing.
    /// The chains stay resident: MVCC certification reads their newest stamp.
    fn publish_homes(
        _store: &mut dyn VMStore,
        _stream_id: u32,
        _durable: bool,
        _homes: Option<&mut MvccInPlaceHomes>,
    ) -> Result<()> {
        Ok(())
    }
}

/// Zero takes both defaults: the region keeps no home version store, so no
/// commit registers an object and its in-place state is `None`;
/// `install_mvcc_home_values` returns before its hook, `publish_homes` is
/// called with `None` and does nothing.
impl MvccCommitSequence for crate::runtime::transaction::logging::ZeroLogging {}

/// Before the commit point, after the linear-memory images and the object
/// publications: log the image of every object written in place (the
/// scheme's image: Undo's before-image, Redo's after-image), then let the
/// scheme write the homes it writes before the commit point
/// (`MvccCommitSequence::write_homes_before_commit`). Resumable: progress is
/// kept per entry.
pub(super) fn install_mvcc_home_values(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    let (stream_id, txid) = (terminal.stream_id, terminal.txid);
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    ensure!(
        homes.registered,
        "in-place homes must be registered before they are written"
    );
    if !homes.finalized {
        finalize_mvcc_home_images(store, terminal)?;
    }
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    // Out-of-place entries have no home write: their new record is a
    // publication, installed after the commit point.
    // Every image together: one fence for the bodies, one for the entries.
    let updates = homes
        .entries
        .iter()
        .filter(|entry| !entry.logged)
        .filter_map(|entry| entry.update.as_ref())
        .collect::<Vec<_>>();
    if !updates.is_empty() {
        let markers = store
            .store_opaque_mut()
            .transaction_state_mut()
            .publish_object_images_before_commit(stream_id, txid, &updates)?;
        terminal.final_marker = markers.last().copied().or(terminal.final_marker);
        for entry in homes.entries.iter_mut().filter(|entry| !entry.logged) {
            if entry.update.is_some() {
                entry.logged = true;
            }
        }
    }
    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterHomeImageLogged)?;
    <SelectedLoggingScheme as MvccCommitSequence>::write_homes_before_commit(
        store, visibility, stream_id, txid, homes,
    )
}

/// Before any image is logged, once the publications are durable: turn the
/// in-place updates into the addressing's durable home images
/// (`HomeAddressing::finalize_home_updates`; offsets name the records this
/// commit published, which have words only now). A delayed-install entry
/// registered its draft after-image at prepare; it is replaced by the final
/// one while still pending, so no reader saw the draft. The object table's
/// images need nothing.
fn finalize_mvcc_home_images(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    use crate::runtime::transaction::addressing::HomeAddressing;
    let commit = &terminal.commit;
    let publications = &terminal.durable_publications;
    let markers = &terminal.durable_publication_markers;
    let Some(homes) = terminal.homes.homes.as_mut() else {
        return Ok(());
    };
    let in_place: Vec<usize> = homes
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.update.is_some().then_some(index))
        .collect();
    let mut updates: Vec<_> = in_place
        .iter()
        .map(|&index| homes.entries[index].update.take().expect("an in-place entry"))
        .collect();
    let finalized = {
        let (state, objects) = store
            .store_opaque_mut()
            .transaction_state_and_object_table_mut();
        <SelectedAddressing as HomeAddressing>::finalize_home_updates(
            state,
            objects,
            publications,
            markers,
            &mut updates,
        )
    };
    for (&index, update) in in_place.iter().zip(updates) {
        homes.entries[index].update = Some(update);
    }
    finalized?;
    if <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT {
        for entry in &mut homes.entries {
            let Some(update) = entry.update.as_ref() else {
                continue;
            };
            if *entry.image != *update.after {
                let image: Arc<[u8]> = Arc::from(update.after.as_slice());
                homes
                    .store
                    .replace_pending_after_image(commit, entry.id, image.clone())
                    .map_err(|error| {
                        crate::format_err!("in-place after-image replacement failed: {error}")
                    })?;
                entry.image = image;
            }
        }
    }
    homes.finalized = true;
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
/// share): let the scheme publish the commit's objects in the store
/// (`MvccCommitSequence::publish_homes`), once. The chains stay resident:
/// MVCC certification reads their newest stamp (they go at a rebase or when
/// nothing can need them, `release_collapsed_in_place_chains`).
pub(super) fn publish_mvcc_homes(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    let stream_id = terminal.stream_id;
    let durable = terminal.lp_published;
    let homes = match terminal.homes.homes.as_mut() {
        Some(homes) if homes.published || homes.entries.is_empty() => return Ok(()),
        Some(homes) => {
            ensure!(
                matches!(
                    terminal.commit.state(),
                    crate::runtime::transaction::commit_record::CommitState::Committed(_)
                ),
                "in-place homes are published only after their commit record"
            );
            Some(homes)
        }
        None => None,
    };
    <SelectedLoggingScheme as MvccCommitSequence>::publish_homes(store, stream_id, durable, homes)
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
        MvccInPlaceHomes::abort_entry(&homes.store, &commit, entry)?;
        entry.flipped = true;
    }
    Ok(())
}
