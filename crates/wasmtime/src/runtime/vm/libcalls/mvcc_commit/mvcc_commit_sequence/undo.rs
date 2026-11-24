//! Undo under MVCC: the homes are written before the commit point, after
//! their undo images; the store's pre-images (registered at prepare) answer
//! the snapshots that need the overwritten versions.

use super::super::*;
use super::MvccCommitSequence;
use crate::runtime::transaction::MvccInPlaceHomes;
use crate::runtime::transaction::logging::UndoLogging;

/// Undo overrides both hooks: the homes are written before the commit point,
/// and publishing prunes the pre-images.
impl MvccCommitSequence for UndoLogging {
    /// Writes each in-place entry's home (`write_object_home`, a durable
    /// overwrite) that is not yet `written`, setting `write_started` before
    /// and `written` after each write, so a retry skips finished homes and the
    /// shared rollback restores a started one. Out-of-place entries (no
    /// `update`) are skipped.
    fn write_homes_before_commit(
        store: &mut dyn VMStore,
        visibility: &Arc<MvccRuntime>,
        stream_id: u32,
        txid: u32,
        homes: &mut MvccInPlaceHomes,
    ) -> Result<()> {
        #[cfg(not(test))]
        let _ = visibility;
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

    /// Drop the pre-images no snapshot or GC pin needs.
    fn publish_homes(
        _store: &mut dyn VMStore,
        _stream_id: u32,
        _durable: bool,
        homes: Option<&mut MvccInPlaceHomes>,
    ) -> Result<()> {
        let Some(homes) = homes else {
            return Ok(());
        };
        for entry in &homes.entries {
            // Undo publication only prunes RAM entries; it cannot fail in a
            // way that changes the committed outcome.
            let published = homes.store.publish_object(entry.id);
            debug_assert!(published.is_ok(), "Undo publish cannot fail");
        }
        homes.published = true;
        Ok(())
    }
}
