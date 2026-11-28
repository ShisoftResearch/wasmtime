//! Redo: after-images are logged before the commit point and installed into
//! the homes after it. The region's version store holds each committed image
//! until it is installed, so readers see it there meanwhile.

use super::super::CommitRollback;
use super::super::*;
use super::CommitSequence;
use crate::runtime::transaction::logging::RedoLogging;
use crate::runtime::transaction::{
    HomeLoc, SelectedHomeStore, InstallGroup, ObjectHomeUpdate, ObjectId,
};
use alloc::sync::Arc;

/// Redo's part of a commit's rollback state.
#[derive(Default)]
pub(in crate::runtime::vm::libcalls) struct DelayedInstallCommit {
    /// The after-image entries this commit registered: pending (invisible)
    /// until the commit point, then committed and installed into the homes
    /// once no pin needs the current versions. `None` without in-place homes
    /// or a version store.
    registered: Option<AfterImageEntries>,
}

/// The after-image entries one Redo commit registered in the region's home
/// version store.
struct AfterImageEntries {
    /// The region's home version store the entries were registered in.
    store: Arc<SelectedHomeStore>,
    /// The commit record every entry shares: pending (images invisible) until
    /// the commit point stamps it, or aborted.
    commit: Arc<crate::runtime::transaction::commit_record::CommitRecord>,
    /// One group for all the transaction's images: its redo chunks retire
    /// when the last one is installed or superseded.
    group: Arc<InstallGroup>,
    /// The objects whose after-images were registered, in update order.
    entries: Vec<ObjectId>,
}

impl DelayedInstallCommit {
    /// After every image is durable and before the commit point: register
    /// each object's after-image (pending, invisible) in the region's version
    /// store. A refusal (the held-bytes cap) is a plain abort: nothing was
    /// written to any home, so the entries registered so far just go.
    fn register(&mut self, store: &mut dyn VMStore, updates: &[ObjectHomeUpdate]) -> Result<()> {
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
        let group = InstallGroup::new(u32::try_from(updates.len())?);
        let mut entries: Vec<ObjectId> = Vec::with_capacity(updates.len());
        for update in updates {
            let home = HomeLoc {
                data_record_offset: update.data_record_offset,
                logical_id: update.logical_id,
                home_version: update.home_version,
                record_len: u32::try_from(update.after.len())?,
            };
            let after: Arc<[u8]> = Arc::from(update.after.as_slice());
            if let Err(error) = home_store.register_after_image(
                &commit,
                update.object_id,
                home,
                after,
                Some(group.clone()),
            ) {
                for id in entries.drain(..).rev() {
                    let dropped = home_store.abort_after_image(&commit, id).is_ok();
                    debug_assert!(
                        dropped,
                        "after-image registered by this commit did not abort"
                    );
                    home_store.release_collapsed_object(id);
                }
                let _ = commit.abort();
                return Err(crate::format_err!(
                    "in-place home after-image refused: {error}"
                ));
            }
            entries.push(update.object_id);
        }
        self.registered = Some(AfterImageEntries {
            store: home_store,
            commit,
            group,
            entries,
        });
        Ok(())
    }

    /// After the commit point: install every image the pins allow, each as
    /// one durable write plus flip under the store's shard lock, through this
    /// Store's own sink. With no pin every image installs right here and the
    /// chains are released; under a pin the images stay in the store, readers
    /// see them there, and a later drain installs them. Returns the commit's
    /// install group, or `None` when no object image was registered.
    fn install(&mut self, store: &mut dyn VMStore) -> Result<Option<Arc<InstallGroup>>> {
        let Some(registered) = self.registered.take() else {
            return Ok(None);
        };
        let state = store.store_opaque_mut().transaction_state_mut();
        // Each home is written and flushed; one fence after the last makes
        // them durable together, before the commit's image chunks retire.
        let mut writer =
            |home: &HomeLoc, record: &[u8]| state.install_home_image_unfenced(home, record);
        for id in &registered.entries {
            registered
                .store
                .publish_object_with(*id, &mut writer)
                .map_err(|error| crate::format_err!("redo home install failed: {error}"))?;
            registered.store.release_collapsed_object(*id);
        }
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .fence_installed_homes()?;
        Ok(Some(registered.group))
    }
}

impl CommitSequence for RedoLogging {
    /// The registered after-images (with their install group).
    type HomeCommit = DelayedInstallCommit;

    /// Registers each after-image as a pending, invisible entry sharing one
    /// `InstallGroup`, and writes no home, so the install is never marked
    /// irreversible and any error here is a plain abort. A no-op for a
    /// commit with no home update or without a region version store.
    fn install_homes_before_commit(
        store: &mut dyn VMStore,
        _stream_id: u32,
        _txid: u32,
        home_updates: &[ObjectHomeUpdate],
        rollback: &mut CommitRollback<Self>,
    ) -> Result<()> {
        if home_updates.is_empty() {
            return Ok(());
        }
        // After-images are durable. Register them (pending, invisible) before
        // the commit point; no home is touched until after it.
        rollback.homes.register(store, home_updates)
    }

    /// Stamp the commit, which makes the registered images visible to the
    /// store's readers (current readers see them through the store whether or
    /// not they are installed yet).
    fn at_commit_point(homes: &mut DelayedInstallCommit) -> Result<()> {
        let Some(registered) = homes.registered.as_ref() else {
            return Ok(());
        };
        let stamp = registered.store.next_stamp();
        registered.commit.commit(stamp)?;
        Ok(())
    }

    /// Install the committed after-images in their homes, then let their
    /// chunks retire. A crash before this completes is repaired by recovery
    /// replay.
    ///
    /// Linear-memory granules install immediately (each is flushed and fenced
    /// by `commit_range`). Object homes install through the region's home
    /// version store, as soon as no pin needs the home's current version: with
    /// no pin that is right here, as the commit point's immediate install
    /// always was; under a GC pin the committed image stays in the store
    /// (readers see it there) and a later drain installs it. The
    /// transaction's redo chunks retire when its last object image is
    /// installed or superseded, here or at a later poll of this Store
    /// (`TransactionState::defer_redo_retirement`).
    fn finish_after_commit(
        store: &mut dyn VMStore,
        stream_id: u32,
        txid: u32,
        installs: RedoTMemoryInstalls,
        object_homes: &[ObjectHomeUpdate],
        homes: &mut DelayedInstallCommit,
    ) -> Result<()> {
        if installs.0.is_empty() && object_homes.is_empty() {
            return Ok(());
        }
        // Objects and memory share one set of redo chunks: retire it only
        // after every home of the transaction is installed.
        let group = homes.install(store)?;
        if group.is_none() {
            // No version store: write the homes directly, durable together.
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .write_object_homes(stream_id, txid, object_homes)?;
        }
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("redo.install_object_homes");
        for (owner, memory_index, staged) in installs.0 {
            let mut instance_ref = store.instance_mut(owner);
            let Some(tmemory) = instance_ref.as_mut().get_tmemory_mut(memory_index) else {
                bail!("transactional memory operation targeted non-transactional memory");
            };
            tmemory.commit_staged_tmemory_granules_direct(&staged)?;
        }
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("redo.install_tmemory_homes");
        let state = store.store_opaque_mut().transaction_state_mut();
        if let Some(group) = group {
            if group.remaining() == 0 {
                // Every image installed right here (no pin): retire as always.
                state.finish_tmemory_redo_install(stream_id);
            } else {
                state.defer_redo_retirement(stream_id, group);
            }
            // Retires the chunks of any earlier commit whose images a drain
            // installed meanwhile, and installs what an ended GC pin
            // released. A drain failure here is not this commit's: the
            // request stays for the next service point.
            let _ = state.service_home_installs();
            #[cfg(test)]
            crate::runtime::transaction::cost_probe::mark("redo.service_home_installs");
            return Ok(());
        }
        state.finish_tmemory_redo_install(stream_id);
        Ok(())
    }

    /// The commit is certainly not durable and nothing was written to any
    /// home, so dropping the pending entries is the whole abort.
    fn abort_homes(_store: &mut dyn VMStore, homes: &mut DelayedInstallCommit) {
        let Some(registered) = homes.registered.take() else {
            return;
        };
        let mut unresolved = false;
        for id in registered.entries.iter().rev() {
            if registered
                .store
                .abort_after_image(&registered.commit, *id)
                .is_err()
            {
                unresolved = true;
                continue;
            }
            registered.store.release_collapsed_object(*id);
        }
        if !unresolved {
            let _ = registered.commit.abort();
        }
    }
}
