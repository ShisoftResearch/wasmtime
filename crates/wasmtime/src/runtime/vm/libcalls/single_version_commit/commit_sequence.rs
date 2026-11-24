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
/// the VM store and the commit's rollback journal: where the scheme's
/// in-place homes are registered, written, stamped and installed around the
/// shared commit point, and how a failed commit undoes them. The scheme types
/// implement it beside [`LoggingScheme`]: `ZeroLogging` here (every default),
/// `UndoLogging` in `commit_sequence/undo.rs`, `RedoLogging` in
/// `commit_sequence/redo.rs`; the build calls
/// `<SelectedLoggingScheme as CommitSequence>`. Compiled only in
/// single-version builds (MVCC builds use `MvccCommitSequence`).
///
/// The only caller is the single-version commit driver
/// (`vm/libcalls/single_version_commit.rs`, M02 2.3.3 steps 9-11), in this
/// order: `install_homes_before_commit` once every image is durable;
/// `before_commit_point` and, once the commit point is published,
/// `at_commit_point`; then `finish_after_commit`. The last three run only
/// when the commit logged something (a commit point exists); the driver
/// asserts that no image was logged without one. On any error the journal's
/// `finish_on_error` calls `abort_homes`. The version store takes its own
/// shard locks inside each hook.
///
/// # Implementing
///
/// Every scheme implements it, in its own
/// `single_version_commit/commit_sequence/<name>.rs` (Zero in this file).
/// Name `HomeCommit` (`()` for a scheme without in-place homes) and override
/// the hooks a scheme with in-place homes needs (`install_homes_before_commit`,
/// `before_commit_point`, `at_commit_point`, `finish_after_commit`,
/// `abort_homes`). Zero takes every default. A hook that writes durable state
/// the journal cannot restore before the commit point must call
/// `CommitRollback::mark_irreversible_install` first (M02 2.7 step 15).
/// Checklist: component manual M02 2.7 step 4.
pub(super) trait CommitSequence: LoggingScheme + Sized {
    /// The scheme's part of the commit's rollback state, kept in
    /// `CommitRollback::homes` from capture to the end of the commit: the
    /// in-place home entries the commit registered in the region's version
    /// store, and whether the commit point was attempted. Bound: `Default`
    /// (the journal starts empty). `()` for Zero, `PreImageCommit` for Undo,
    /// `DelayedInstallCommit` for Redo.
    type HomeCommit: Default;

    /// Before the commit point, after every object and linear-memory image
    /// is durable (M02 2.3.3 step 9). Undo registers every pre-image in the
    /// region's version store (all before any home is touched, so a refusal
    /// such as the held-bytes cap is a plain abort), marks the install
    /// irreversible, then writes each object home in place through
    /// `TransactionState::write_object_home`; Redo registers its after-images,
    /// pending and invisible, and touches no home. Default (Zero): nothing.
    /// Without a region version store the registration is skipped. An error
    /// aborts the commit, except that once Undo has marked the install
    /// irreversible (after its registrations, before its first home write)
    /// the journal quarantines the Store, so recovery rolls the homes back
    /// from the undo images.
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
    /// the homes. Undo and Redo record it (`lp_attempted`), which makes a
    /// later `abort_homes` leave the homes and the version store alone.
    /// Default (Zero): nothing. Infallible.
    fn before_commit_point(_homes: &mut Self::HomeCommit) {}

    /// Right after the commit point is published: stamp the commit's record
    /// in the version store (`next_stamp`), which makes the registered entries
    /// the committed ones. Undo also publishes each object and releases the
    /// collapsed chains, so with no pin the pre-images are dropped here; Redo's
    /// images become visible to the store's readers, installed or not.
    /// Default (Zero): nothing. An error comes after the commit point and
    /// takes the journal's error path, which quarantines a Store whose
    /// commit was acknowledged.
    fn at_commit_point(_homes: &mut Self::HomeCommit) -> Result<()> {
        Ok(())
    }

    /// After the commit point (M02 2.3.3 step 11): install what the scheme
    /// installs late. Redo installs the object homes through the version
    /// store as far as the pins allow (directly without a store), then the
    /// linear-memory granules in `redo_installs`, then retires the redo
    /// chunks or defers their retirement while a pin holds an image. Zero and
    /// Undo wrote every home before the commit point; the default asserts
    /// that `redo_installs` is empty. An error quarantines the Store
    /// ("transaction committed durably; redo installation requires
    /// recovery"): recovery replays the committed images.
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

    /// The commit failed: called by `CommitRollback::finish_on_error` on
    /// every error of the commit, before the journal restores RAM. If the
    /// commit point was not attempted (`before_commit_point` was not
    /// called), undo what `install_homes_before_commit` did: Undo restores
    /// every home whose write began, newest first, with the durable overwrite
    /// recovery would use, and only then aborts its pre-image entry; Redo
    /// drops its pending entries (no home was written). An entry that cannot
    /// be resolved stays pending and the commit record is left unaborted;
    /// under Undo the journal then quarantines the Store (the install was
    /// irreversible). Once the commit point was attempted it must do nothing.
    /// Infallible; default (Zero): nothing.
    fn abort_homes(_store: &mut dyn VMStore, _homes: &mut Self::HomeCommit) {}
}

/// Zero takes every default: it has no in-place home, so each hook is an
/// empty function (and `finish_after_commit` a debug assertion that no
/// linear memory was deferred), statically dispatched and inlined away. The
/// single-version commit pays nothing here for the home hooks.
impl CommitSequence for crate::runtime::transaction::logging::ZeroLogging {
    /// Nothing to roll back: the journal holds a unit value.
    type HomeCommit = ();
}
