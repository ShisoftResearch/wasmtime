//! Cleanup of work abandoned by one host-to-Wasm Rust unwind boundary.
//!
//! The checkpoint protects preexisting workspace identities, not just the
//! transaction that happened to be active. It grants no authority to roll back
//! accepted publications, resume terminals, or repair durable storage.
use super::*;

#[derive(Debug)]
pub(crate) struct TransactionUnwindCheckpoint {
    entry_active: Option<TransactionId>,
    preexisting_open: BTreeSet<TransactionId>,
    entry_thread_transaction: Option<TransactionId>,
}

fn protected_publication(publication: Option<&ActivePublication>) -> bool {
    publication.is_some_and(|publication| {
        matches!(
            publication.phase,
            PublicationPhase::CommitAttempted
                | PublicationPhase::CommitAcknowledged
                | PublicationPhase::RecoveryRequired
        )
    })
}

impl TransactionState {
    pub(crate) fn capture_unwind_checkpoint(&self) -> TransactionUnwindCheckpoint {
        TransactionUnwindCheckpoint {
            entry_active: self.active,
            preexisting_open: self.suspended.keys().copied().chain(self.active).collect(),
            entry_thread_transaction: current_thread_transaction(),
        }
    }

    fn unwind_workspace_is_protected(&self, transaction: TransactionId) -> bool {
        if self.active == Some(transaction) {
            #[cfg(feature = "transaction-mvcc")]
            if self.mvcc_terminal_commit.is_some() {
                return true;
            }
            #[cfg(all(test, feature = "transaction-mvcc"))]
            if self.benchmark_mvcc_terminal_commit.is_some() {
                return true;
            }
            return protected_publication(self.active_publication.as_ref());
        }
        let Some(workspace) = self.suspended.get(&transaction) else {
            return false;
        };
        #[cfg(feature = "transaction-mvcc")]
        if workspace.mvcc_terminal_commit.is_some() {
            return true;
        }
        #[cfg(all(test, feature = "transaction-mvcc"))]
        if workspace.benchmark_mvcc_terminal_commit.is_some() {
            return true;
        }
        protected_publication(workspace.active_publication.as_ref())
    }

    pub(crate) fn cleanup_new_workspaces_after_unwind(
        &mut self,
        checkpoint: &TransactionUnwindCheckpoint,
        objects: &mut ObjectTable,
    ) -> Result<()> {
        // The global terminal flag also protects a terminal temporarily taken
        // out of its Option by the commit driver. A shared cleanup ledger has
        // no boundary ownership information, so do not drain it speculatively.
        if self.terminal_commit_active
            || self.publication_requires_recovery()
            || !self.pending_conflict_aborted_allocated_objects.is_empty()
        {
            return Ok(());
        }
        #[cfg(feature = "transaction-address-offset")]
        if self.direct_commit_quarantine_admission.is_some() {
            return Ok(());
        }

        let result = (|| -> Result<()> {
            // Abort an owned active workspace first. The remaining targets
            // are suspended; object-aware cleanup finishes their snapshots
            // without selecting or destroying a protected caller workspace.
            let targets = self
                .active
                .into_iter()
                .chain(self.suspended.keys().copied())
                .filter(|id| !checkpoint.preexisting_open.contains(id))
                .collect::<Vec<_>>();
            for transaction in targets {
                if !self.unwind_workspace_is_protected(transaction) {
                    self.abort_transaction_allocated_objects(objects, transaction)?;
                }
            }

            // Restoring a caller must not suspend an accepted/uncertain
            // current terminal. It must not recreate an entry transaction
            // that committed or was explicitly closed during the call.
            if self
                .active
                .is_some_and(|id| self.unwind_workspace_is_protected(id))
            {
                return Ok(());
            }
            let restore = checkpoint
                .entry_active
                .filter(|id| self.transaction_is_open(*id));
            if self.active != restore {
                self.restore_transaction(restore)?;
            }
            let entry_completed = checkpoint.entry_active.is_some()
                && restore.is_none()
                && checkpoint.entry_thread_transaction == checkpoint.entry_active;
            replace_current_thread_transaction(if entry_completed {
                None
            } else {
                checkpoint.entry_thread_transaction
            });
            Ok(())
        })();
        if result.is_err() {
            // Unwind cleanup cannot replace the panic with a Result or undo
            // a partially failed cleanup. Poison this Store using the existing
            // next-entry/GC gate. This creates no LP and does not promise that
            // volatile work can be recovered: the Store must be discarded.
            self.publication_recovery_required = true;
        }
        result
    }
}

#[cfg(test)]
mod tests;
