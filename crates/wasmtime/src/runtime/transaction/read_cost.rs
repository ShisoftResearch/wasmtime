//! Opt-in observational counts. These do not authorize or change any read.
#![allow(missing_docs)]

use crate::prelude::*;
use std::cell::RefCell;
use std::hint::black_box;
use std::time::Instant;

macro_rules! counters {
    ($($name:ident),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Counter { $($name),+ }
        const NAMES: &[&str] = &[$(stringify!($name)),+];
    };
}
counters!(
    StructGet,
    ArrayGet,
    ArrayLen,
    CastRead,
    CastWrite,
    PendingMemoryFlush,
    DirectRequest,
    DirectNonPersistent,
    BorrowedAttempt,
    BorrowedHit,
    BorrowedNoOwner,
    BorrowedNoReceiver,
    BorrowedNoView,
    BorrowedWrongKey,
    StagedRead,
    ManagedCold,
    FrameHit,
    FrameMiss,
    SelectedHit,
    SelectionMiss,
    StrictFallback,
    LongNavigationFallback,
    UserAdmission,
    CollectiveBegin,
    SegmentCreate,
    SegmentReuse,
    SegmentSuspend,
    SegmentResume,
    WorkspaceInvalidate,
    CacheClear,
    CacheClearWithOwner,
    MutatorEnable,
    MutatorDisable,
    SourceLease,
    MappingGeneration,
    ReceiverInsert,
    ReceiverEviction,
    FrameResolve,
    FrameMemoHit,
    FrameMemoMiss,
    FrameMemoReset,
    FrameMemoGeometry,
    GeometryRefresh,
    BlockProof,
    RangeBlockCheck,
    ForwardLoad,
    ForwardHop,
    PredecessorHop,
    OutcomeCheck,
    ShortcutAttempt,
    CertificateLookup,
    ImmutablePin,
    BorrowedAdoption,
    BorrowedProjection,
    EncodedBytes,
    DirectDecode,
    ReferenceDecode,
    ChildCacheHit,
    ChildResolve,
    ChildStaged,
    ReadPermissionCheck,
    ActiveCheck,
    LiveAdmissionCheck,
    WitnessCheck,
    WitnessValid,
    CanonicalCapture,
    CanonicalAccepted,
    CanonicalRefused,
    MutatorPoll,
    HostBoundary,
    TableRequest,
    TableHitCurrent,
    TableHitHistorical,
    TableMiss,
    TableDecode,
    IdentityCacheHit,
    IdentityCacheMiss,
    ScratchValue,
    RootReferenceCacheHit,
);

struct Counts {
    enabled: bool,
    values: Vec<u64>,
}
std::thread_local! {
    static COUNTS: RefCell<Counts> = RefCell::new(Counts {
        enabled: false, values: vec![0; NAMES.len()],
    });
}

#[inline]
pub(crate) fn event(counter: Counter, amount: u64) {
    COUNTS.with(|cell| {
        let mut counts = cell.borrow_mut();
        if counts.enabled {
            counts.values[counter as usize] += amount;
        }
    });
}

/// Reset and enable counters for the calling OS thread. No timers are installed.
pub fn start() {
    COUNTS.with(|cell| {
        let mut counts = cell.borrow_mut();
        counts.values.fill(0);
        counts.enabled = true;
    });
}

/// Disable and snapshot counts, including zeroes so absent mechanisms are clear.
pub fn finish() -> Vec<(&'static str, u64)> {
    COUNTS.with(|cell| {
        let mut counts = cell.borrow_mut();
        counts.enabled = false;
        NAMES
            .iter()
            .copied()
            .zip(counts.values.iter().copied())
            .collect()
    })
}

/// Complete-batch timing of current codec/projection helpers on hot RAM inputs.
/// These are standalone throughput experiments, not additive endpoint costs.
/// Every operation contributes to a checked checksum and gets opaque inputs.
pub fn component_kernel(name: &str, iterations: u64) -> Result<(u64, u64)> {
    use super::object_value::{ObjectPayload, ObjectRead, ObjectValue, ObjectValueAbi};
    ensure!(
        iterations > 0 && iterations <= 1_000_000_000,
        "invalid kernel iterations"
    );
    let values: Vec<_> = (0..64).map(|i| ObjectValue::I64(7 + i)).collect();
    let payload = ObjectPayload::Struct(values.clone());
    let encoded: Vec<[u8; 20]> = values
        .iter()
        .map(|v| {
            let (tag, low, high) = ObjectValueAbi::from_object_value(v).unwrap().as_parts();
            let mut bytes = [0; 20];
            bytes[..4].copy_from_slice(&tag.to_le_bytes());
            bytes[4..12].copy_from_slice(&low.to_le_bytes());
            bytes[12..].copy_from_slice(&high.to_le_bytes());
            bytes
        })
        .collect();
    let mut sum = 0u64;
    let started = Instant::now();
    match name {
        "raw_i64" => {
            for i in 0..iterations {
                let bytes = black_box(&encoded[(i & 63) as usize]);
                sum = sum.wrapping_add(black_box(u64::from_le_bytes(
                    bytes[4..12].try_into().unwrap(),
                )));
            }
        }
        "abi_decode" => {
            for i in 0..iterations {
                let bytes = black_box(&encoded[(i & 63) as usize]);
                let abi = ObjectValueAbi::from_parts(
                    u32::from_le_bytes(bytes[..4].try_into().unwrap()),
                    u64::from_le_bytes(bytes[4..12].try_into().unwrap()),
                    u64::from_le_bytes(bytes[12..20].try_into().unwrap()),
                )?;
                let ObjectValue::I64(value) = abi.to_object_value()? else {
                    unreachable!()
                };
                sum = sum.wrapping_add(black_box(value as u64));
            }
        }
        "table_decode" => {
            for i in 0..iterations {
                let value =
                    super::object_heap::read_cost_decode(black_box(&encoded[(i & 63) as usize]))?;
                sum = sum.wrapping_add(black_box(value));
            }
        }
        "decoded_projection" => {
            for i in 0..iterations {
                let value = black_box(ObjectRead::StructField((i & 63) as usize))
                    .project(black_box(&payload))?
                    .into_value()?;
                let ObjectValue::I64(value) = value else {
                    unreachable!()
                };
                sum = sum.wrapping_add(black_box(value as u64));
            }
        }
        "direct_decode" => {
            #[cfg(feature = "transaction-address-offset")]
            for i in 0..iterations {
                let value = super::persist::direct_address::read_cost_decode(black_box(
                    &encoded[(i & 63) as usize],
                ))?;
                sum = sum.wrapping_add(black_box(value));
            }
            #[cfg(not(feature = "transaction-address-offset"))]
            bail!("direct_decode requires offset addressing");
        }
        _ => bail!("unknown component kernel {name}"),
    }
    let elapsed = started.elapsed().as_nanos().try_into()?;
    let blocks = iterations / 64;
    let tail = iterations % 64;
    let expected = blocks * (64 * 7 + 63 * 64 / 2) + tail * 7 + tail * tail.saturating_sub(1) / 2;
    ensure!(sum == expected, "component kernel checksum mismatch");
    Ok((elapsed, sum))
}

// Standalone diagnostic supplement; absent from non-MVCC/non-offset builds.
#[cfg(all(feature = "transaction-mvcc", feature = "transaction-address-offset"))]
#[path = "read_cost_snapshot.rs"]
mod snapshot;
#[cfg(all(feature = "transaction-mvcc", feature = "transaction-address-offset"))]
pub use snapshot::{
    SnapshotReadBatch, SnapshotReadInfo, SnapshotReadProbe, SnapshotReadSelection,
    SnapshotReadSession,
};
