//! Durability logging schemes.
//!
//! One *primary* scheme is compiled into the library. Object storage defines
//! it, and transactional linear memory follows it:
//!
//! | Primary | Objects | Linear memory | Commit point |
//! |---|---|---|---|
//! | `Zero` (default) | out-of-place versions: the data is the log | undo, in place | commit bit on the transaction's last log entry |
//! | `Undo` | in-place homes, before-images logged | undo, in place | the Undo commit sequence |
//! | `Redo` | in-place homes, after-images logged | redo, installed after commit | the Redo commit sequence |
//!
//! Under `Zero`, linear memory keeps the undo path it has always used, so the
//! commit bit on the last entry commits objects and memory together. Under
//! `Undo` and `Redo` both domains use that scheme's own commit sequence, so a
//! transaction never mixes commit mechanisms.
//!
//! Each scheme owns its commit sequence through the same three steps:
//!
//! | Scheme | `prepare` (before the commit point) | `commit` | `finish` (after it) |
//! |---|---|---|---|
//! | Zero | write all data records, make them durable, write one log entry per record | set the commit bit on the last entry | update the object table |
//! | Undo | log before-images and make them durable, then write homes in place and make them durable | mark the transaction committed | retire the before-images |
//! | Redo | log after-images and make them durable | mark the transaction committed | install the homes, make them durable, retire the after-images |
//!
//! See `docs/shisoft/2026-11-14-logging-scheme-interface-design.md`.

use super::{
    ConcurrencyControl, TransactionAddressingMode, TransactionBuildComponents,
    TransactionPersistentCollector, TransactionVisibilityMode,
};
use crate::prelude::*;

#[cfg(all(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
))]
compile_error!(
    "select at most one primary logging scheme: transaction-logging-undo or transaction-logging-redo"
);

/// The primary durability logging scheme, selected when building Wasmtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TransactionLoggingScheme {
    /// Objects are written out of place as new versions, so the data records
    /// are the log; linear memory uses undo. One commit bit on the last log
    /// entry commits the transaction.
    Zero,
    /// Before-images are logged, homes are overwritten in place before the
    /// commit point, and recovery rolls back uncommitted transactions.
    Undo,
    /// After-images are logged, the transaction commits, then homes are
    /// installed; recovery replays committed transactions.
    Redo,
}

impl Default for TransactionLoggingScheme {
    fn default() -> Self {
        Self::compiled()
    }
}

impl TransactionLoggingScheme {
    /// The scheme compiled into this library.
    pub const fn compiled() -> Self {
        if cfg!(feature = "transaction-logging-undo") {
            Self::Undo
        } else if cfg!(feature = "transaction-logging-redo") {
            Self::Redo
        } else {
            Self::Zero
        }
    }

    /// Whether objects live in mutable in-place homes.
    pub(crate) const fn in_place_objects(self) -> bool {
        !matches!(self, Self::Zero)
    }

    /// Linear memory: whether homes are written after the commit point (Redo)
    /// rather than before it (Undo, and Zero, whose linear memory uses undo).
    pub(crate) const fn memory_homes_after_commit(self) -> bool {
        matches!(self, Self::Redo)
    }

    /// Code stored in bits 4-5 of the checked manifest's recovery-format byte.
    /// Zero is 0, so every manifest written before this scheme existed reads
    /// as Zero and new Zero manifests are byte-identical.
    pub(crate) const fn manifest_bits(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::Undo => 1 << 4,
            Self::Redo => 2 << 4,
        }
    }

    /// Mask of the manifest bits owned by the logging scheme.
    pub(crate) const MANIFEST_MASK: u8 = 0b0011_0000;

    pub(crate) fn from_manifest_bits(byte: u8) -> Result<Self> {
        match byte & Self::MANIFEST_MASK {
            0 => Ok(Self::Zero),
            0b0001_0000 => Ok(Self::Undo),
            0b0010_0000 => Ok(Self::Redo),
            _ => bail!("unknown persistent logging scheme code in manifest byte {byte:#04x}"),
        }
    }

    /// Reject build and collector choices this scheme does not support, with
    /// the reason. Zero supports everything it supported before.
    ///
    /// In-place homes (Undo, Redo) are restricted in this first version:
    /// - single-version visibility: MVCC readers need the old versions an
    ///   in-place write destroys (the undo log as a version store is future
    ///   work);
    /// - object-table addressing: direct offsets keep version chains;
    /// - lock-based concurrency control: optimistic and timestamp policies read
    ///   object bytes without excluding a committer, so they could observe a
    ///   home mid-commit;
    /// - the reference collector, which never overlaps a transaction.
    pub(crate) fn validate_components(
        self,
        build: TransactionBuildComponents,
        collector: Option<TransactionPersistentCollector>,
    ) -> Result<()> {
        if !self.in_place_objects() {
            return Ok(());
        }
        ensure!(
            build.visibility == TransactionVisibilityMode::SingleVersion,
            "{self:?} logging requires single-version visibility; MVCC is not supported with in-place object homes"
        );
        ensure!(
            build.addressing == TransactionAddressingMode::ObjectTable,
            "{self:?} logging requires object-table addressing"
        );
        ensure!(
            !matches!(
                build.concurrency_control,
                ConcurrencyControl::OptimisticValidation | ConcurrencyControl::TimestampOrdering
            ),
            "{self:?} logging requires a lock-based concurrency control policy, not {:?}",
            build.concurrency_control
        );
        if let Some(collector) = collector {
            ensure!(
                collector == TransactionPersistentCollector::Reference,
                "{self:?} logging requires the reference persistent collector, not {collector:?}"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
