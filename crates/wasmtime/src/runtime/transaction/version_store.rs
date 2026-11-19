//! The version store of in-place object homes, as the rest of the runtime
//! sees it.
//!
//! An in-place home is overwritten, so a reader that needs an older version
//! of the object (an MVCC snapshot, the GC marker at E) or a newer one that is
//! not installed yet (Redo) reads it from the version store. The data
//! structure is one `home_versions::HomeVersionStore` for both modes, which
//! the TLA+ model `inplace_version_store` checks. This module names which
//! store a build has and the facts other components read about it, so that
//! shared code branches on constants rather than on combinations of logging
//! and visibility features.
//!
//! The logging scheme selects the store (`LoggingScheme::VersionStore`):
//!
//! | Scheme | Store | `CURRENT_IN_STORE` | `SERVES_SNAPSHOTS` | `SERVES_GC_E_VIEW` |
//! |---|---|---|---|---|
//! | Zero | [`NoVersionStore`] | no | no | no |
//! | Undo | [`PreImageStore`] | no | yes | yes |
//! | Redo | [`DelayedInstallStore`] | yes | no (step 6b) | yes |
//!
//! The derived constants at the end combine these facts with the selected
//! visibility. Each is pinned, in every build, to the feature expression it
//! replaces.

use super::logging::{LoggingScheme, SelectedLoggingScheme};
use super::visibility::{SelectedTransactionVisibility, TransactionVisibility};

/// The store that keeps the versions an in-place home overwrites, so that a
/// reader can still see an older version of an object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VersionStoreKind {
    /// No store: the homes are not overwritten in place, or nothing reads
    /// older versions of them.
    None,
    /// Before-images: an overwritten home keeps its old bytes until no
    /// snapshot needs them (Undo).
    PreImage,
    /// Delayed install: committed after-images wait in the store until they
    /// are installed into the home (Redo).
    DelayedInstall,
}

/// Static facts of one version store.
pub(crate) trait VersionStore: 'static {
    /// The store this type stands for.
    const KIND: VersionStoreKind;
    /// The newest committed version of an object may be held only by the
    /// store, not yet installed into its home: a current read must ask the
    /// store before it reads the home (delayed install).
    const CURRENT_IN_STORE: bool;
    /// Versions older than the one in the home answer MVCC snapshot reads, so
    /// MVCC may be combined with these in-place homes. Pre-images do (step
    /// 6a). Delayed install does once its installs wait for the snapshot
    /// horizon (step 6b).
    const SERVES_SNAPSHOTS: bool;
    /// The store reproduces the E version of every in-place home for a GC
    /// marker that runs while transactions commit (`read_bytes(id, E)`).
    const SERVES_GC_E_VIEW: bool = !matches!(Self::KIND, VersionStoreKind::None);
}

/// Zero: objects are written out of place, nothing is overwritten.
pub(crate) struct NoVersionStore;
/// Undo: the home holds the newest version; the store keeps pre-images.
pub(crate) struct PreImageStore;
/// Redo: the home holds an installed base; the store keeps committed
/// after-images until they are installed.
pub(crate) struct DelayedInstallStore;

impl VersionStore for NoVersionStore {
    const KIND: VersionStoreKind = VersionStoreKind::None;
    const CURRENT_IN_STORE: bool = false;
    const SERVES_SNAPSHOTS: bool = false;
}

impl VersionStore for PreImageStore {
    const KIND: VersionStoreKind = VersionStoreKind::PreImage;
    const CURRENT_IN_STORE: bool = false;
    const SERVES_SNAPSHOTS: bool = true;
}

impl VersionStore for DelayedInstallStore {
    const KIND: VersionStoreKind = VersionStoreKind::DelayedInstall;
    const CURRENT_IN_STORE: bool = true;
    const SERVES_SNAPSHOTS: bool = false;
}

impl VersionStoreKind {
    /// [`VersionStore::CURRENT_IN_STORE`] of this store.
    pub(crate) const fn current_in_store(self) -> bool {
        match self {
            Self::None => NoVersionStore::CURRENT_IN_STORE,
            Self::PreImage => PreImageStore::CURRENT_IN_STORE,
            Self::DelayedInstall => DelayedInstallStore::CURRENT_IN_STORE,
        }
    }

    /// [`VersionStore::SERVES_SNAPSHOTS`] of this store.
    pub(crate) const fn serves_snapshots(self) -> bool {
        match self {
            Self::None => NoVersionStore::SERVES_SNAPSHOTS,
            Self::PreImage => PreImageStore::SERVES_SNAPSHOTS,
            Self::DelayedInstall => DelayedInstallStore::SERVES_SNAPSHOTS,
        }
    }

    /// [`VersionStore::SERVES_GC_E_VIEW`] of this store.
    pub(crate) const fn serves_gc_e_view(self) -> bool {
        match self {
            Self::None => NoVersionStore::SERVES_GC_E_VIEW,
            Self::PreImage => PreImageStore::SERVES_GC_E_VIEW,
            Self::DelayedInstall => DelayedInstallStore::SERVES_GC_E_VIEW,
        }
    }
}

/// The version store compiled into this library.
pub(crate) type SelectedVersionStore = <SelectedLoggingScheme as LoggingScheme>::VersionStore;

const MULTIVERSION: bool =
    <SelectedTransactionVisibility as TransactionVisibility>::MULTIVERSION;

// ---- Derived facts of this build: version store x visibility ---------------

/// MVCC snapshots read old versions of in-place objects from the version
/// store, so the store's retention is pinned by the snapshot horizon, and
/// snapshot selection, certification (`latest_committed_timestamp`) and the
/// full rebase consult it. It also means MVCC readers take no lock on a home,
/// so a mapped record may not be borrowed across a later in-place write.
pub(crate) const SNAPSHOT_PINS_VERSION_STORE: bool =
    MULTIVERSION && <SelectedVersionStore as VersionStore>::SERVES_SNAPSHOTS;

/// The object heap reads an in-place object through the version store before
/// its mapped home (`object_heap::HomeOverlay`): either the home may lag the
/// newest committed version (delayed install), or a snapshot may need a
/// version the home no longer holds.
pub(crate) const HOME_OVERLAY: bool =
    <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE || SNAPSHOT_PINS_VERSION_STORE;

/// Committed images are installed into their homes after the commit point,
/// possibly later than the commit (behind a GC pin or, with MVCC, the snapshot
/// horizon). The install needs a Store's sink, so a site without one requests
/// the install service and the next Store call that owns a sink performs it
/// (`service_home_installs`); the image log chunks stay retained until then
/// (`DeferredRedoRetirement`). The second term is compatibility rule 1: a
/// delayed-install store under MVCC is admitted only once it serves
/// snapshots, so a Redo + MVCC build has no install service until step 6b.
pub(crate) const DEFERRED_INSTALLS: bool = <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE
    && (!MULTIVERSION || <SelectedVersionStore as VersionStore>::SERVES_SNAPSHOTS);

// Each constant equals the feature expression it replaces, in every build.
// Step 6b sets `DelayedInstallStore::SERVES_SNAPSHOTS`, which turns the Redo +
// MVCC row of `SNAPSHOT_PINS_VERSION_STORE` and `DEFERRED_INSTALLS` on; their
// pins then name the widened expressions.
const _: () = assert!(
    <SelectedVersionStore as VersionStore>::SERVES_GC_E_VIEW
        == cfg!(any(
            feature = "transaction-logging-undo",
            feature = "transaction-logging-redo"
        ))
);
const _: () = assert!(
    <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE
        == cfg!(feature = "transaction-logging-redo")
);
const _: () = assert!(
    SNAPSHOT_PINS_VERSION_STORE
        == cfg!(all(
            feature = "transaction-mvcc",
            feature = "transaction-logging-undo"
        ))
);
const _: () = assert!(
    HOME_OVERLAY
        == cfg!(any(
            feature = "transaction-logging-redo",
            all(
                feature = "transaction-logging-undo",
                feature = "transaction-mvcc"
            )
        ))
);
const _: () = assert!(
    DEFERRED_INSTALLS
        == cfg!(all(
            feature = "transaction-logging-redo",
            not(feature = "transaction-mvcc")
        ))
);
// The selection agrees with the logging scheme's identity.
const _: () = assert!(matches!(
    (
        <SelectedVersionStore as VersionStore>::KIND,
        <SelectedLoggingScheme as LoggingScheme>::KIND,
    ),
    (VersionStoreKind::None, super::TransactionLoggingScheme::Zero)
        | (VersionStoreKind::PreImage, super::TransactionLoggingScheme::Undo)
        | (
            VersionStoreKind::DelayedInstall,
            super::TransactionLoggingScheme::Redo
        )
));
