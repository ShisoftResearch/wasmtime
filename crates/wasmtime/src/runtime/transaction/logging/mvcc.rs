//! The MVCC-only hooks of a logging scheme. Compiled only with
//! `transaction-mvcc` (gated once, on the `mod` line in `logging/mod.rs`), as
//! a trait beside `LoggingScheme`, so the shape of the scheme interface does
//! not depend on the visibility feature (the pattern of `addressing/mvcc.rs`).

use super::{LoggingScheme, RedoLogging, UndoLogging, ZeroLogging};
use crate::prelude::*;
use crate::runtime::transaction::persist::{PendingGranuleRedo, PendingGranuleUndo};
use crate::runtime::vm::TMemory;

/// The image hooks a scheme needs only under MVCC: an MVCC terminal commit
/// may stage linear-memory granules beyond the memory's current size, within
/// the capacity it reserved for the commit's growth (`vm/libcalls/mvcc_commit.rs`).
///
/// Implemented by every scheme type in this file (`ZeroLogging` and
/// `UndoLogging` through `undo_image_mvcc_hooks!`, `RedoLogging` directly);
/// the build calls `<SelectedLoggingScheme as MvccLoggingScheme>`. Its only
/// caller is the MVCC terminal commit's linear-memory image step, which picks
/// this hook instead of [`LoggingScheme::prepare_tmemory_image`] when the
/// granule lies beyond the current size and then logs the result with
/// [`LoggingScheme::publish_tmemory_image`]. Contract: the image is the same
/// kind (`Self::TMemoryImage`) and version rule as the in-size hook, so the
/// logged record has the same format.
///
/// # Implementing
///
/// Every scheme implements it in this file, beside its `LoggingScheme` impl
/// (component manual M02 2.7 step 1): build the same image as
/// `LoggingScheme::prepare_tmemory_image`, for a granule the commit's
/// reserved capacity covers.
pub(crate) trait MvccLoggingScheme: LoggingScheme {
    /// [`LoggingScheme::prepare_tmemory_image`] for a granule beyond the
    /// current size, within the capacity an MVCC commit reserved for its
    /// growth: the granule range is checked against the memory's capacity
    /// rather than its length, Undo reads the (not yet exposed) bytes there
    /// as the before-image, and the version is one above the granule's
    /// current version, as in the in-size hook. Errors abort the commit
    /// before its commit point.
    fn prepare_tmemory_image_within_capacity(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<Self::TMemoryImage>;
}

/// The MVCC image hook of a scheme that logs undo before-images (Zero's
/// linear memory, Undo).
macro_rules! undo_image_mvcc_hooks {
    ($scheme:ty) => {
        impl MvccLoggingScheme for $scheme {
            /// Delegates to
            /// `TMemory::prepare_tmemory_undo_record_within_capacity_for_mvcc`:
            /// the granule is checked against `byte_capacity`, the before-image
            /// is the bytes the reserved backing holds there now
            /// (`read_within_capacity`), and the version is one above the
            /// granule's recorded version within capacity. Zero and Undo share
            /// it, since both log undo images of linear memory.
            fn prepare_tmemory_image_within_capacity(
                tmemory: &TMemory,
                owner_instance: Option<u32>,
                memory_index: u32,
                granule_index: u64,
                bytes: &[u8],
            ) -> Result<PendingGranuleUndo> {
                tmemory.prepare_tmemory_undo_record_within_capacity_for_mvcc(
                    owner_instance,
                    memory_index,
                    granule_index,
                    bytes,
                )
            }
        }
    };
}

undo_image_mvcc_hooks!(ZeroLogging);
undo_image_mvcc_hooks!(UndoLogging);

impl MvccLoggingScheme for RedoLogging {
    /// Delegates to
    /// `TMemory::prepare_tmemory_redo_record_within_capacity_for_mvcc`: the
    /// granule is checked against `byte_capacity`, the image is a copy of
    /// `bytes`, and the version follows the same rule as the undo variant.
    /// The granule is installed after the commit point, once the memory has
    /// grown.
    fn prepare_tmemory_image_within_capacity(
        tmemory: &TMemory,
        owner_instance: Option<u32>,
        memory_index: u32,
        granule_index: u64,
        bytes: &[u8],
    ) -> Result<PendingGranuleRedo> {
        tmemory.prepare_tmemory_redo_record_within_capacity_for_mvcc(
            owner_instance,
            memory_index,
            granule_index,
            bytes,
        )
    }
}
