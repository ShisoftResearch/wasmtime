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
/// # Implementing
///
/// Every scheme implements it in this file, beside its `LoggingScheme` impl
/// (component manual M02 2.7): build the same image as
/// `LoggingScheme::prepare_tmemory_image`, for a granule the commit's
/// reserved capacity covers.
pub(crate) trait MvccLoggingScheme: LoggingScheme {
    /// [`LoggingScheme::prepare_tmemory_image`] for a granule beyond the
    /// current size, within the capacity an MVCC commit reserved for its
    /// growth.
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
