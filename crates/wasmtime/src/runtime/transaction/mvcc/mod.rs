#[cfg(test)]
use super::GranuleId;
use super::{ObjectId, ObjectPayload};

mod coordinator;
mod domains;
mod gc;
#[cfg(test)]
mod model;

pub(super) mod visibility;
pub(crate) use visibility::MvccVisibility;

#[allow(
    unused_imports,
    reason = "reserved for the next MVCC implementation stages"
)]
pub(crate) use super::version_chain::{CommitRecord, CommitState, Version, VersionChain};

#[allow(
    unused_imports,
    reason = "reserved for the next MVCC implementation stages"
)]
pub(crate) use coordinator::{
    MvccCoordinator, MvccGcAdmission, MvccGcBarrierPermit, MvccGcMetadata,
    MvccGcSnapshotCounters, MvccGcTracePermit, PendingCommitRegistration, SnapshotRegistration,
};
#[allow(
    unused_imports,
    reason = "reserved for the next MVCC implementation stages"
)]
pub(crate) use domains::{
    InPlaceRegistration, InstalledDomainKeys, MvccPrepareGuard, MvccRuntime, PreparedDomainValues,
    PreparedObjectValue, PreparedValue, TableObjectSelection,
};
#[cfg(test)]
pub(crate) use domains::{MvccCommitFaultPoint, MvccCommitTestHook};
#[allow(
    unused_imports,
    reason = "MVCC pruning and rebase values are consumed by the persistent-GC adapter"
)]
pub(crate) use gc::{MvccPruneBudget, MvccPruneReport, MvccRebasePlan, ValidatedMvccRebasePlan};
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "the exhaustive MVCC model suite is compiled only for configurations that exercise it"
)]
pub(crate) use model::{
    ModelCommitOutcome, ModelOperation, ModelTransaction, SerializableMvccModel,
    generate_model_schedules,
};
