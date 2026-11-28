//! Redo under MVCC: no home is written before the commit point. The store
//! holds the committed after-images and installs them after the record is
//! stamped, as far as the snapshot horizon and the GC pins allow.

use super::super::*;
use super::MvccCommitSequence;
use crate::runtime::transaction::MvccInPlaceHomes;
use crate::runtime::transaction::logging::RedoLogging;

/// Redo keeps the default `write_homes_before_commit` (no home is written
/// before the commit point) and overrides `publish_homes`, where the
/// committed after-images are installed.
impl MvccCommitSequence for RedoLogging {
    /// Install the images the pins allow through this Store's sink (the
    /// committer's own snapshot is still registered, so its own images wait
    /// for a later advance) and retire the images an out-of-place publication
    /// made dead; then the commit's redo chunks retire, or wait for its last
    /// image (`finish_mvcc_redo_images`). A commit with linear-memory images
    /// only installed them before the record was stamped, so its chunks
    /// retire right away.
    fn publish_homes(
        store: &mut dyn VMStore,
        stream_id: u32,
        durable: bool,
        homes: Option<&mut MvccInPlaceHomes>,
    ) -> Result<()> {
        let Some(homes) = homes else {
            if durable {
                store
                    .store_opaque_mut()
                    .transaction_state_mut()
                    .finish_tmemory_redo_install(stream_id);
            }
            return Ok(());
        };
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
        if group.as_ref().is_some_and(|group| group.remaining() != 0) {
            // Held back by this transaction's own snapshot: this Store
            // installs them when the snapshot ends.
            state.note_own_deferred_installs(homes.entries.iter().map(|entry| entry.id));
        }
        if durable {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .finish_mvcc_redo_images(stream_id, group);
        }
        Ok(())
    }
}
