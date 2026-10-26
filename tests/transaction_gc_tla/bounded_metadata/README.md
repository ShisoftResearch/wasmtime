# Bounded metadata protocol models

This sidecar owns only this directory. M2 models/configurations and the parent
runner are unchanged. The [bounded-directory contract](../../../docs/shisoft/2026-10-26-bounded-object-directory-contract.md)
defines separate gates A and B. These are finite protocol checks, not a Rust
refinement proof, resource measurements, or an M3 completion claim.

## Gate A: existing cache/lease semantics

Gate A imports **no durable reservation journal or floor checkpoint**. All
process-local burned reservations remain burned through eviction, abort and
rebase within an epoch. A crash invalidates the process's tokens, aliases,
cache cells, permits, workspaces and snapshots. Only existing recorded durable
maxima and the recorded allocation frontier seed the new epoch. An unrecorded
aborted version may therefore be reused in a later process epoch; it must not
be silently resurrected as a durable floor. `RecoverUnrecordedVolatileFloor`
is a negative control for importing such unrecorded state.

The three modules are checked independently. They are **fixed trajectories with
bounded interleavings**, not every cache graph, update history or store schedule.
Their state spaces are not composed into a joint product.

| Module | Exact workload / bounds |
| --- | --- |
| DemandCache | Two stores A/B, IDs 1 and 17, sources 1/2/3, one reusable cache cell with generations 1/2, one uncached temporary view, one optional charged payload clone, four initial pin owners, one source-slot reuse, at most one crash |
| AuthorityViews | One object, one committed update from source/version 1 to 2, one held old guard, one MVCC predecessor and one prepared workspace; source persistence precedes commit LP; one uncertain publication, at most one crash |
| EpochFloors | Two per-key floor cells, versions 0..3, absent ID 17 burned then aborted, hot ID 1 reserved/aborted then committed, durable allocation frontier 17, one optional cache eviction/rebase, at most one crash |

`DemandCache` starts with the current directory fixed at sources `{2,3}` and
snapshot predecessor source 1. Store A owns an active holding of source 2 and
MVCC predecessor 1; store B owns a host **read guard** of source 3 and a suspended
workspace holding source 2. Idle host aliases bind only identity/type and carry
no backing pin. An uncached read of ID 17 acquires its own source-3 lease while
source 2 occupies the cache, without inserting into the cache. An attempted
replacement reports backpressure until active/workspace pins release. Eviction
and reload reuse the internal cell only after advancing its generation; stable
VM aliases/types remain independent of residency. The snapshot read selects
source 1. A final check-then-pin interleaving races source-1 retirement/reuse:
acquisition revalidates atomically or returns no view. A cache-cell release
cannot erase the separate uncached view's lease.

The `pc = 0..8` fixture sequences those operations; releases interleave after
admission and the MVCC predecessor cannot release before its read. Crash ends
that process trajectory, discards every volatile view/binding and permits a new
current-authority cache load. The model does not resurrect an abandoned
workspace or old VM reference in the new process. Physical pin metadata is
bounded by four owners; cache/view/clone charges fit seven abstract units.
These units are a toy reservation model, not Rust byte accounting.

`AuthorityViews` closes a different obligation that constant `Current={2,3}`
cannot establish: ordinary committed authority **changes while old guard and
MVCC predecessor remain held**. It stages source 2 privately, persists it, commits
it, and resolves the exact durable current head. Current reads return version 2;
the held guard and snapshot retain version 1 until release, blocking old-source
retirement. Revoked permission rejects a later read; refreshing a descriptor
cannot manufacture permission. Crash recovery uses whichever current head
actually committed, not the uncommitted workspace. Physical relocation chains,
concurrent publication conflicts and arbitrary MVCC histories are not modeled.

`EpochFloors` keeps its burned audit maximum through all live-epoch operations.
On crash it drops the active reservation and resets floors to recorded committed
maxima, preserving the independently recorded ID frontier. Its saved old floor
is an oracle-only witness, never an authority that recovery consults. The
`AVolatileResetWitness` trace explicitly demonstrates that an unrecorded absent
ID's floor can decrease at restart. The three-version hot-object trajectory
exercises abort preservation; it is not a long-history scalability experiment.
Only two admitted floor keys exist; general key churn and floor-map admission
failure require runtime qualification beyond this fixture.

## Gate B: proposed protocols, separate from A

B is preparatory evidence for **new** durable reservation and external-metadata
protocols. It is never an assumed existing guarantee or a dependency of A.
`checks-b.json` selects only B modules/configurations. It does not by itself
validate the complete future object/root/floor checkpoint extension or authorize
its runtime implementation.

`DerivedSpill` has two keys, a one-entry RAM overlay, one installed derived
scratch index, at most one staged replacement and one cleanup debt. It commits
one update and one tombstone through pre-reserved LPs. Selection applies the
committed overlay/index before the superseded base source; a missing/corrupt
scratch authority produces an error until reconstruction. Capturing/building a
replacement does not install it. Two one-key steps prove complete coverage
before an atomic root swap clears the overlay. Old/new/cleanup root overlap is
charged against capacity two; a new spill waits for cleanup if necessary.

One crash, one independent scratch-loss event and one construction abort may
occur at any enabled edge. Crash discards **all scratch roots**, including a
previously installed root; reconstruction selects retained durable base plus
committed tail. It applies one key per transition using a bounded cursor and
scratch workspace. An abandoned staged root cannot become recovery authority.
A lost publication acknowledgement resolves the durable request exactly once;
naively committing it again fails the exactly-once invariant. This models the
atomic install/authority protocol, not the B+tree bytes or page allocator.

`ReservationFloors` introduces the proposed durable-before-return fence, unlike
A. There are two keys, per-key bounds 0..5, three transaction steps (absent-key
abort; hot-key abort; hot-key commit), at most one lost acknowledgement and one
crash. Reservation blocks have size **one** in this fixture. A fenced upper
bound survives restart, including lost-ack/unused reservations. Candidate
process tokens are dropped on crash. Histories and `everBurn` are ghost audit
state: they check reuse but are never read to reconstruct authority.

A separate floor checkpoint captures per-key durable maxima, persists its
pages, then publishes atomically. Only after publication may journal entries
at or below the captured cut be removed. Newer per-key records remain retained.
Recovery reconstructs a key from the committed checkpoint plus retained journal,
one key per step; unpublished checkpoint construction is abandoned on crash.
Checkpoint states 0..4 represent absent/captured/durable/published/retired.
This is a scalar per-key cut abstraction, not a proof of physical mixed-stream
boundaries, checksums, object/root/frontier coupling or format compatibility.
The two B modules are separate trajectories, not a joint spill+reservation
refinement. Those integration obligations remain before full gate-B runtime
acceptance. Their capacities are fixed logical resources, not measured bytes.

## Fairness and exclusions

Each positive safety check explores its entire reachable finite graph. No
simulation, depth/state constraint, symmetry reduction or state-space trimming
is used. Finite failures are optional; weak fairness forces enabled workload,
recovery, release and maintenance transitions. Progress assumes releasable pins,
successful modeled persistence and enough declared reserve. A permanent pin,
permanent I/O failure or exhausted quota is not an unconditional progress case.
Negative controls check one **exact named invariant**, not any nonzero exit.
Reachability witnesses negate a desired reachable state and are listed
separately from fault controls. TLC uses 64-bit fingerprints; exhaustive search
is modulo fingerprinting and is not a collision-free mathematical proof.

The models do not prove Rust locks/RAII, source-range validation, frame/schema
parsing, type-registry lifetimes, cache replacement under arbitrary concurrency,
multi-region operation, generation/version wraparound, all owner budgets,
resumable whole-heap recovery/undo, real payload sizes, disk-space amortization,
or sustained performance. Missing/corrupt authority is abstracted as unavailable
in B; A assumes valid retained current descriptors and models lifetime/admission
rather than malformed storage. Separate-module invariants are not automatically
invariants of their runtime composition. Runtime qualification and the parent
independent gate remain necessary.

## Reproduce and preserved evidence

From the persistent-gc worktree:

```sh
python3 tests/transaction_gc_tla/bounded_metadata/check.py --gate A \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/bounded-metadata-a-reproduce
python3 tests/transaction_gc_tla/bounded_metadata/check.py --gate B \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/bounded-metadata-b-reproduce
```

The standalone runner invokes `/home/shisoft/.local/lib/tla2tools.jar` directly
through Java/TLC, with a 512 MiB heap, `-fp 0 -seed 1`, and separate SSD output
for each gate. Its defaults place output under `~/.cache/wasmtime-gc-tlc`, not
`/tmp`. Every report preserves the exact commands, Java/jar/manifest/runner/
model/config/log SHA-256 values, exit codes, timings, and graph counts. Use
repeatable `--check NAME` arguments to select checks. Output inside the
repository is refused. No parent-runner integration is performed here.

Gate A local evidence:
`/home/shisoft/.cache/wasmtime-gc-tlc/bounded-metadata-a-final/{freeze,report}.json`.
All **32 outcomes matched: 6 positive checks, 20 fault controls, 6 witnesses**.
The 37 executable inputs are frozen, including the shared runner.

| A module | Safety distinct states | Liveness distinct states |
| --- | --- | --- |
| DemandCache | 113 | 113 |
| AuthorityViews | 21 | 21 |
| EpochFloors | 47 | 47 |

All six searches drained their queues. Each check took less than one second
locally. The complete A suite took seconds, not minutes. Gate A freeze SHA-256:
`386c22f9a4552dd849364467abaeaf27cb8d7acb1c0e17aa1fc01e84bccf6b6a`.
Gate A local report SHA-256:
`36248944d941822c4cca9e114332b7d6fce321ff8a5a877c65b0363081c10e6b`.
The parent's independent A result is recorded separately when available.

Gate B local evidence:
`/home/shisoft/.cache/wasmtime-gc-tlc/bounded-metadata-b-final/{freeze,report}.json`.
All **20 outcomes matched: 4 positive checks, 12 fault controls, 4 witnesses**.
Its 24 executable inputs are frozen; only `check.py` is shared with the A freeze.

| B module | Safety distinct states | Liveness distinct states |
| --- | --- | --- |
| DerivedSpill | 6,666 | 6,666 |
| ReservationFloors | 5,312 | 5,312 |

All four searches drained their queues and each check finished in under one
second locally. Gate B freeze SHA-256:
`808f282021b73718e5eb5873798884688601a8765c8b0605d7f58bc98a8d1c9c`.
Gate B local report SHA-256:
`80f900b1df3d2165eb71fe7d96777d2c7970070f8037ade45b8d39472f1aad14`.
These candidate B checks are preparatory; the integration exclusions above
remain open. They do not establish that durable reservation logging currently
exists, and are not counted toward the independent A gate.

## Named checks

### Gate A

**Positive checks**

| Configuration | Module | Property / invariant |
| --- | --- | --- |
| DemandCacheSafe | DemandCache.tla | All configured invariants |
| DemandCacheLive | DemandCache.tla | All configured invariants + configured progress |
| AuthorityViewsSafe | AuthorityViews.tla | All configured invariants |
| AuthorityViewsLive | AuthorityViews.tla | All configured invariants + configured progress |
| EpochFloorsSafe | EpochFloors.tla | All configured invariants |
| EpochFloorsLive | EpochFloors.tla | All configured invariants + configured progress |

**Fault controls**

| Configuration | Module | Property / invariant |
| --- | --- | --- |
| ResidentMissIsAbsent | DemandCache.tla | ExistenceIndependent |
| EvictDropsTypeBinding | DemandCache.tla | TypeIdentityStable |
| EvictRebindsAlias | DemandCache.tla | AliasIdentityStable |
| PinAfterRetireCheck | DemandCache.tla | LeasesReadable |
| ReuseWithReader | DemandCache.tla | LeasesReadable |
| CacheDropReleasesOtherReaders | DemandCache.tla | ViewsLeased |
| EvictUsesCurrentForSnapshot | DemandCache.tla | SnapshotVersionExact |
| PrunePinnedPredecessor | DemandCache.tla | LeasesReadable |
| RetireOnCacheMiss | DemandCache.tla | AuthorityReadable |
| UnchargedPayloadClone | DemandCache.tla | PayloadCharged |
| EvictPinnedCell | DemandCache.tla | PinnedCellPreserved |
| ReuseCacheGeneration | DemandCache.tla | CacheHandleNoABA |
| PrepareMakesVisible | AuthorityViews.tla | PreparedInvisible |
| ReplaceHeldGuard | AuthorityViews.tla | OldGuardImmutable |
| SnapshotReadsWinner | AuthorityViews.tla | ReadVersionExact |
| RefreshBypassesPermission | AuthorityViews.tla | ReadHasPermission |
| EvictBurnedFloor | EpochFloors.tla | EpochBurnsPreserved |
| RebaseDropsAbsentFloor | EpochFloors.tla | EpochBurnsPreserved |
| LiveMaxIsFrontier | EpochFloors.tla | IdentityFrontierPreserved |
| RecoverUnrecordedVolatileFloor | EpochFloors.tla | RecoveryUsesRecordedOnly |

**Reachability witnesses**

| Configuration | Module | Property / invariant |
| --- | --- | --- |
| AReadOnlyWitness | DemandCache.tla | NoTemporaryViewWitness |
| ABackpressureWitness | DemandCache.tla | NoBackpressureWitness |
| AHeldOldGuardWitness | AuthorityViews.tla | NoHeldOldGuardAtNewHead |
| ALostAckWitness | AuthorityViews.tla | NoLostAckWitness |
| AVolatileResetWitness | EpochFloors.tla | NoVolatileResetWitness |
| AAbsentBurnWitness | EpochFloors.tla | NoAbsentBurnWitness |

### Gate B

**Positive checks**

| Configuration | Module | Property / invariant |
| --- | --- | --- |
| DerivedSpillSafe | DerivedSpill.tla | All configured invariants |
| DerivedSpillLive | DerivedSpill.tla | All configured invariants + configured progress |
| ReservationFloorsSafe | ReservationFloors.tla | All configured invariants |
| ReservationFloorsLive | ReservationFloors.tla | All configured invariants + configured progress |

**Fault controls**

| Configuration | Module | Property / invariant |
| --- | --- | --- |
| BaseReadBeforeOverlay | DerivedSpill.tla | NoSupersededBaseRead |
| ScratchLossMeansEmpty | DerivedSpill.tla | LookupFailClosed |
| LookupErrorMeansDead | DerivedSpill.tla | LookupFailClosed |
| UnpublishedSpillGrantsAuthority | DerivedSpill.tla | CommittedWinnerExact |
| PartialTraversalGrantsCoverage | DerivedSpill.tla | CommittedWinnerExact |
| CommitBeforeOverlayReserve | DerivedSpill.tla | LPHasReservation |
| IgnoreOldNewOverlap | DerivedSpill.tla | AggregateRootBound |
| RestoreOldBaseOnFailure | DerivedSpill.tla | CommittedWinnerExact |
| RetryUnknownCommitAsNew | DerivedSpill.tla | ExactlyOnceLP |
| CrashBeforeReservationDurable | ReservationFloors.tla | ReturnedTokenDurable |
| AckLossReusesToken | ReservationFloors.tla | ReservationBlocksUnique |
| CheckpointDropsBurnedFloor | ReservationFloors.tla | DurableAuthorityCoversBurns |

**Reachability witnesses**

| Configuration | Module | Property / invariant |
| --- | --- | --- |
| BInstalledSpillWitness | DerivedSpill.tla | NoCommittedSpillWitness |
| BLostAckRecoveryWitness | DerivedSpill.tla | NoLostAckRecoveryWitness |
| BDurableAbsentBurnWitness | ReservationFloors.tla | NoAbsentBurnWitness |
| BCheckpointRetirementWitness | ReservationFloors.tla | NoCheckpointRetirementWitness |

## Ownership

Only new files in `tests/transaction_gc_tla/bounded_metadata/` belong to this
sidecar: five TLA modules, separate A/B manifests and configurations, this README,
and the standalone runner. No runtime edits, Cargo commands, staging, commits,
M2 changes or parent root-driver edits accompany it.
