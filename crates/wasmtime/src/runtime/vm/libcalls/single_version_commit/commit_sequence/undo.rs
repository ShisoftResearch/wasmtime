//! Undo: pre-images are logged and the object homes written in place before
//! the commit point. The region's version store keeps each overwritten home's
//! pre-image, pending until the commit point stamps it.

use super::super::CommitRollback;
use super::super::*;
use super::CommitSequence;
use crate::runtime::transaction::logging::UndoLogging;
use crate::runtime::transaction::{HomeLoc, SelectedHomeStore, ObjectHomeUpdate, ObjectId};
use alloc::sync::Arc;

/// Undo's part of a commit's rollback state.
#[derive(Default)]
pub(in crate::runtime::vm::libcalls) struct PreImageCommit {
    /// The pre-image entries this commit registered, resolved exactly once:
    /// published after the commit point or aborted (home restored, entry
    /// flipped) before it. `None` without in-place homes or a version store.
    registered: Option<PreImageEntries>,
    /// The commit point publication was attempted: whether it is durable is
    /// unknown, so recovery (not this process) must decide the homes.
    lp_attempted: bool,
}

/// The pre-image entries one Undo commit registered in the region's home
/// version store.
struct PreImageEntries {
    /// The region's home version store the entries were registered in.
    store: Arc<SelectedHomeStore>,
    /// The commit record every entry shares: pending at registration, then
    /// committed with the store's next stamp at the commit point, or aborted.
    commit: Arc<crate::runtime::transaction::commit_record::CommitRecord>,
    /// The commit's log stream, used by an abort to restore a home durably.
    stream_id: u32,
    /// The commit's transaction id on that stream, for the same restore.
    txid: u32,
    /// One entry per home update, in registration (and write) order.
    entries: Vec<PreImageEntry>,
}

/// One registered pre-image of one Undo commit.
struct PreImageEntry {
    /// The object whose home is overwritten.
    id: ObjectId,
    /// The home record: offset, logical id, home version and record length
    /// (the before-image's length).
    home: HomeLoc,
    /// The home's committed bytes before this commit (the before-image),
    /// shared with the store entry.
    before: Arc<[u8]>,
    /// The home write was started (it may be partial), so an abort must
    /// restore the home before flipping the entry.
    write_started: bool,
}

impl PreImageCommit {
    /// Before the first home write: register every pre-image in the region's
    /// version store. All registrations come first, so a refusal (the
    /// held-bytes cap) happens before any home was touched and is a plain
    /// abort: the entries registered so far are removed again.
    fn register(
        &mut self,
        store: &mut dyn VMStore,
        stream_id: u32,
        txid: u32,
        updates: &[ObjectHomeUpdate],
    ) -> Result<()> {
        use crate::runtime::transaction::commit_record::CommitRecord;
        let state = store.store_opaque_mut().transaction_state_mut();
        let Some(home_store) = state
            .shared_region_runtime_for_publication()
            .and_then(|runtime| runtime.home_versions())
            .cloned()
        else {
            return Ok(());
        };
        state.attach_home_store_source();
        let commit = Arc::new(CommitRecord::pending());
        let mut entries: Vec<PreImageEntry> = Vec::with_capacity(updates.len());
        for update in updates {
            let home = HomeLoc {
                data_record_offset: update.data_record_offset,
                logical_id: update.logical_id,
                home_version: update.home_version,
                record_len: u32::try_from(update.before.len())?,
            };
            // The one copy: the staged `Vec` stays with the undo image.
            let before: Arc<[u8]> = Arc::from(update.before.as_slice());
            if let Err(error) =
                home_store.register_pre_image(&commit, update.object_id, home, before.clone())
            {
                for entry in entries.drain(..).rev() {
                    let flipped = home_store.abort_pre_image(&commit, entry.id).is_ok();
                    debug_assert!(flipped, "pre-image registered by this commit did not abort");
                    home_store.release_collapsed_object(entry.id);
                }
                let _ = commit.abort();
                return Err(crate::format_err!(
                    "in-place home pre-image refused: {error}"
                ));
            }
            entries.push(PreImageEntry {
                id: update.object_id,
                home,
                before,
                write_started: false,
            });
        }
        self.registered = Some(PreImageEntries {
            store: home_store,
            commit,
            stream_id,
            txid,
            entries,
        });
        Ok(())
    }

    fn mark_write_started(&mut self, index: usize) {
        if let Some(registered) = self.registered.as_mut() {
            registered.entries[index].write_started = true;
        }
    }
}

impl CommitSequence for UndoLogging {
    /// The registered pre-images and whether the commit point was attempted.
    type HomeCommit = PreImageCommit;

    /// Registers every pre-image first (a refusal removes those registered
    /// so far and is a plain abort), then marks the install irreversible and
    /// writes each home in place in update order, setting `write_started`
    /// before each write. A no-op for a commit with no home update. Without
    /// a region version store nothing is registered but the homes are still
    /// written; an error after the mark quarantines the Store and recovery
    /// rolls the homes back from the undo images.
    fn install_homes_before_commit(
        store: &mut dyn VMStore,
        stream_id: u32,
        txid: u32,
        home_updates: &[ObjectHomeUpdate],
        rollback: &mut CommitRollback<Self>,
    ) -> Result<()> {
        if home_updates.is_empty() {
            return Ok(());
        }
        // Pre-images first: an entry must exist before its home is touched.
        rollback
            .homes
            .register(store, stream_id, txid, home_updates)?;
        rollback.mark_irreversible_install();
        for (index, update) in home_updates.iter().enumerate() {
            rollback.homes.mark_write_started(index);
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .write_object_home(stream_id, txid, update)?;
        }
        Ok(())
    }

    /// Sets `lp_attempted`, after which `abort_homes` leaves every home and
    /// entry to recovery.
    fn before_commit_point(homes: &mut PreImageCommit) {
        homes.lp_attempted = true;
    }

    /// Stamp the commit, then publish and advance the objects it wrote. With
    /// no pin the pre-images are dropped right here and the chains released,
    /// so the store holds nothing.
    fn at_commit_point(homes: &mut PreImageCommit) -> Result<()> {
        let Some(registered) = homes.registered.take() else {
            return Ok(());
        };
        let stamp = registered.store.next_stamp();
        registered.commit.commit(stamp)?;
        for entry in &registered.entries {
            let published = registered.store.publish_object(entry.id);
            debug_assert!(published.is_ok(), "Undo publish cannot fail");
            registered.store.release_collapsed_object(entry.id);
        }
        Ok(())
    }

    /// The commit is certainly not durable, so restore every home that may
    /// have been written with the durable overwrite recovery would use, and
    /// only then flip its entry. A home that cannot be restored keeps its
    /// pending entry: the Store is quarantined next and recovery rolls it back
    /// from the undo image.
    fn abort_homes(store: &mut dyn VMStore, homes: &mut PreImageCommit) {
        if homes.lp_attempted {
            return;
        }
        let Some(registered) = homes.registered.take() else {
            return;
        };
        let mut unresolved = false;
        for entry in registered.entries.iter().rev() {
            if entry.write_started {
                let restored = store
                    .store_opaque_mut()
                    .transaction_state_mut()
                    .restore_object_home(
                        registered.stream_id,
                        registered.txid,
                        &entry.home,
                        &entry.before,
                    );
                if restored.is_err() {
                    unresolved = true;
                    continue;
                }
            }
            if registered
                .store
                .abort_pre_image(&registered.commit, entry.id)
                .is_err()
            {
                unresolved = true;
                continue;
            }
            registered.store.release_collapsed_object(entry.id);
        }
        if !unresolved {
            let _ = registered.commit.abort();
        }
    }
}
