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
pub(super) trait MvccCommitSequence: LoggingScheme {
    /// Before the commit point, after every in-place image is logged: write
    /// the homes (Undo). Each undo image is durable before any home is
    /// touched, and the pre-images were registered at prepare, so a snapshot
    /// reader never reads a home this commit is writing. Resumable: progress
    /// is kept per entry.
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
    /// retry after `homes.published` is not repeated.
    fn publish_homes(
        _store: &mut dyn VMStore,
        _stream_id: u32,
        _durable: bool,
        _homes: Option<&mut MvccInPlaceHomes>,
    ) -> Result<()> {
        Ok(())
    }
}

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
    <SelectedLoggingScheme as MvccCommitSequence>::write_homes_before_commit(
        store, visibility, stream_id, txid, homes,
    )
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
