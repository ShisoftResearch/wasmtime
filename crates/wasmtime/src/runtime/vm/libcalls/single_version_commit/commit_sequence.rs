//! The logging scheme's part of the single-version commit sequence.
//!
//! The commit itself (`transaction_commit_single_version_certified`) is shared
//! by every scheme. It calls these hooks at fixed points, so a scheme's
//! in-place homes are handled by its own type rather than by feature gates in
//! the shared sequence:
//!
//! | Step | Hook | Zero | Undo | Redo |
//! |---|---|---|---|---|
//! | images durable, before the commit point | `install_homes_before_commit` | - | register pre-images, write homes | register after-images (pending) |
//! | publishing the commit point | `before_commit_point` | - | LP attempted | LP attempted |
//! | right after the commit point | `at_commit_point` | - | stamp, publish entries | stamp (images visible) |
//! | after the commit point | `finish_after_commit` | - | - | install homes and linear memory |
//! | error before the commit point | `abort_homes` | - | restore homes, flip entries | drop pending entries |
//!
//! The per-commit state of the hooks is the scheme's `HomeCommit`, kept in the
//! commit's [`CommitRollback`]. Every impl is compiled in every single-version
//! build (the version store is); `SelectedLoggingScheme` picks the one used.

use super::CommitRollback;
use super::*;

// Undo's `PreImageCommit` and Redo's `DelayedInstallCommit`.
mod redo;
mod undo;

/// The steps of a logging scheme's single-version commit sequence that need
/// the VM store and the commit's rollback journal. The scheme types implement
/// it beside [`LoggingScheme`]; the commit point between these steps is
/// shared.
///
/// # Implementing
///
/// Every scheme implements it, in its own
/// `single_version_commit/commit_sequence/<name>.rs` (Zero in this file).
/// Name `HomeCommit` (`()` for a scheme without in-place homes) and provide
/// `abort_homes`; override the provided hooks a scheme with in-place homes
/// needs (`install_homes_before_commit`, `before_commit_point`,
/// `at_commit_point`, `finish_after_commit`). Zero takes every default.
/// Checklist: component manual M02 2.7 step 4.
pub(super) trait CommitSequence: LoggingScheme + Sized {
    /// The scheme's part of the commit's rollback state: the in-place home
    /// entries the commit registered in the region's version store, and
    /// whether the commit point was attempted. `()` for Zero.
    type HomeCommit: Default;

    /// Before the commit point, after every image is durable: Undo registers
    /// its pre-images and writes the object homes in place (the install can
    /// then no longer be rolled back in memory); Redo registers its
    /// after-images, pending. Zero does nothing here.
    fn install_homes_before_commit(
        _store: &mut dyn VMStore,
        _stream_id: u32,
        _txid: u32,
        _home_updates: &[crate::runtime::transaction::ObjectHomeUpdate],
        _rollback: &mut CommitRollback<Self>,
    ) -> Result<()> {
        Ok(())
    }

    /// Right before the commit point is published: from now on whether the
    /// commit is durable is unknown, so recovery, not this process, decides
    /// the homes (`abort_homes` leaves them alone).
    fn before_commit_point(_homes: &mut Self::HomeCommit) {}

    /// Right after the commit point is published: stamp the commit in the
    /// version store, which makes the registered entries the current ones.
    fn at_commit_point(_homes: &mut Self::HomeCommit) -> Result<()> {
        Ok(())
    }

    /// After the commit point: install what the scheme installs late (Redo:
    /// the object homes and linear memory). Zero and Undo wrote every home
    /// before the commit point, so nothing is left.
    fn finish_after_commit(
        _store: &mut dyn VMStore,
        _stream_id: u32,
        _txid: u32,
        redo_installs: RedoTMemoryInstalls,
        _home_updates: &[crate::runtime::transaction::ObjectHomeUpdate],
        _homes: &mut Self::HomeCommit,
    ) -> Result<()> {
        debug_assert!(
            redo_installs.0.is_empty(),
            "only a scheme whose homes install after the commit defers linear memory"
        );
        Ok(())
    }

    /// The commit failed before its commit point was attempted: undo what
    /// `install_homes_before_commit` did to the homes and the version store.
    fn abort_homes(_store: &mut dyn VMStore, _homes: &mut Self::HomeCommit) {}
}

impl CommitSequence for crate::runtime::transaction::logging::ZeroLogging {
    type HomeCommit = ();
}
