# Incremental stable-key directory protocol gate

This is an independent milestone-2 sidecar. It does not modify the parent
`check.py`, existing suites, runtime, or staged baseline. The parent independently
reproduced all 24 outcomes on the SSD before authorizing runtime integration;
see the completed gate record below. A passing finite model is not a proof of
the runtime implementation.

## Contract and abstraction

The parent design uses immutable radix pages: 16 IDs per leaf, 16 children per
index, and 15 index levels for u64 IDs. A link includes an exact page reference
and count. Canonical bytes are compared with the old node at the same prefix
and level; identical nodes reuse their references. Absent links mean known
empty ranges, while invalid referenced pages must produce errors. Streaming the
complete current sorted directory makes omissions/deletions authoritative only
when the completed new root is published. It does not require an old/current
merge. The root/count and exact committed cuts publish atomically after all
copy-on-write dependencies are durable. Orphan pages confer no authority.

The models quotient the fixed height into changed and unchanged paths. They do
not choose a manifest encoding: an atomic copy-on-write root can be represented
by an opaque root/count, a tree manifest, or another representation satisfying
these obligations. Shared dependencies have identity independent of the latest
checkpoint epoch. A construction attempt has identity independent of its epoch
as well; abandoned attempts must not alias a retry's physical page references.

`IncrementalDirectory.tla` is a new protocol model, not a renamed earlier
checkpoint model. Its state contains an actual directory image and semantic
log replay, explicit leaf/index/root/cut dependency sets, a pending build,
an exact old/attempted authority pair, and slot incarnations. Its workload is:

1. Start at generation 0 with IDs 1 and 100 at logical version 1.
2. Commit an update to ID 1, capture/publish generation 1.
3. Commit insertion of ID 7, capture/publish generation 2.
4. Commit deletion of ID 7, capture/publish generation 3.
5. Commit a newer update to ID 100; recovery must replay this protected tail.

IDs 1 and 7 share a low range. The ID-100 leaf **and its index dependency** are
shared unchanged through generations 0, 1, 2, and 3. Changed low-range leaf,
index, root, and exact-cut pages are separate immutable dependencies. Child
pages become durable before their parent, and every dependency must be durable
before publication. Deletion is justified by the supplied complete snapshot;
the completed-liveness proof producing that snapshot is outside this model.

There may be one explicit construction abort, one rejected publication, and
`MaxCrashes` crashes, at arbitrary transition boundaries. Publication can commit
or leave the exact previous head unchanged. The uncertain phase retains both
identities until resolution; a crash there loses the acknowledgement and
recovers whichever head actually committed. Abort, rejected publication, and
crash abandonment burn attempt IDs while preserving the checkpoint epoch.
Already durable orphan pages may survive and be retired later. Recovery cannot
substitute a partial build for the durable head.

Retirement deletes one lowest-address eligible page per transition, with
arbitrary interleaving and crashes between deletions. Both current authority
and pending dependencies are protected. This models a deterministic bounded
retirement scan, **not every permutation of eligible-page deletion**. Covered
log entries may be trimmed separately, but the entire newer tail is retained.
The initial root slot may be reused once after retirement, advancing its
incarnation from 1 to 2. It represents a new unrelated occupant at that address;
live references must never match it by address alone.

`StableRanges.tla` separately checks the radix construction obligations. Its
sparse IDs are 1, 17, and 4096, in leaf buckets 0, 1, and 256. It updates ID 1,
inserts ID 17 into an absent leaf, deletes it to prune that leaf, and finishes
an unchanged capture. The high leaf and index retain their original references.
The unchanged capture reuses the root and appends zero directory nodes. Counts
remain exact, and a changed path appends at most three nodes in this two-level
quotient. That numeric bound is **not** the runtime's 15-level write bound.
This structural model is a fixed five-state trajectory, not an enumeration of
all directory graphs, edit histories, or radix shapes. Its positive liveness
check exhausts only that trajectory and its possible stuttering schedules.

## Finite bounds and progress assumptions

| Dimension | Checked bound |
| --- | --- |
| Main-model keys | Exactly 3: 1, 7, 100 |
| Logical versions | 0 (absent), 1, 2 |
| Committed edits / log positions | Exactly 4, one complete transaction each |
| Changed checkpoint epochs | Initial 0 plus 1, 2, 3 |
| Unchanged dependencies | One leaf and one index across all four epochs |
| New dependencies per attempt | Leaf, index, root, exact-cut page |
| Construction aborts | At most 1 total |
| Rejected publications | At most 1 total |
| Crashes in supplied configurations | At most 1 total |
| Construction attempt IDs | 0 through `MaxCrashes + 2` (0 through 3 in configs) |
| Page-reference universe | 66 references in supplied main configs |
| Slot reuse | One initial-root slot, incarnation 1 to 2, no wraparound |
| Structural model | 3 sparse IDs; 3 leaves; 2 indexes; 5 snapshot states |

All positive checks exhaust their specified reachable finite state spaces; no simulation,
depth limit, state constraint, or symmetry reduction is used. Page references
are explicit and retirement ordering is part of `Next`, not a hidden constraint.
The TLA source permits a crash bound up to 2, but the supplied exhaustive gate
only establishes the bound 1. The number of protocol state variables and the
reference universe are finite; these are not measurements of runtime RAM.
TLC uses disk-backed 64-bit fingerprints. Logs retain its collision estimates;
"exhaustive" describes the drained finite search modulo fingerprinting, not a
collision-free mathematical proof.

`FairSpec` applies weak fairness to commit, capture, page writing, submission,
resolution, recovery, retirement, and covered-log trimming. With finitely many
crashes/aborts/rejections, it checks eventual publication of generation 3,
reconciliation of the local head, completion of the tail update, and eventual
removal of all obsolete pages and covered log entries. No fairness assumption
forces crashes, aborts, rejected publications, or address reuse to occur.
Separate reachability witnesses ensure those optional behaviors are reachable.
There is no progress claim under infinite failures, unavailable persistence,
unfair scheduling, concurrent mutation, or active-reader pins.

## Reproduce

From this directory, with Java and the specified jar available:

```sh
python3 check.py --jar /home/shisoft/.local/lib/tla2tools.jar \
  --workers 8 --timeout 1800 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/incremental-directory-reproduce
```

The runner invokes `java ... tlc2.TLC` directly. All TLC state, counterexample
traces, and reports go outside git. `report.json` preserves exact argument
arrays, working directory, Java version, jar/model/config/runner/manifest/log
SHA-256 values, exit codes, elapsed time, and state counts. TLC fingerprint
polynomial and seed are fixed (`-fp 0 -seed 1`). Use repeated `--check NAME`
options for selected checks. A parser error, timeout, wrong invariant name,
or unrelated nonzero exit cannot satisfy a negative control.

## Named outcomes

`Safe`, `Liveness`, `RangesSafe`, and `RangesLiveness` must complete successfully.
The following fault controls must violate exactly their listed invariant:

| Configuration | Required violation |
| --- | --- |
| EarlySharedDelete | SharedDependenciesDurable |
| EarlyPublish | CheckpointDependenciesDurable |
| DropCut | CutDependencyDurable |
| LateCut | ExactSnapshotCut |
| DropTail | TailRetained |
| DropPending | PendingDependenciesDurable |
| ReuseLive | GenerationSafe |
| RetryStaleRoot | PublicationAttemptExact |
| PartialCapture | CompleteSnapshot |
| LateCutRecovery | RecoveryExact |
| DropTailRecovery | RecoveryExact |
| PositionalShift | UnchangedBranchShared |
| KeepDeletedLeaf | EmptyBranchPruned |
| RewriteUnchanged | UnchangedRootReused |
| WrongCount | RootCountExact |

Five additional configurations deliberately negate desired reachability and
must find the named witness. These are **coverage witnesses, not fault controls**:

| Configuration | Negated invariant |
| --- | --- |
| WitnessThreeGenerations | NoThreeSharedGenerations |
| WitnessSameEpochRetry | NoSameEpochRetry |
| WitnessRejectedPublish | NoRejectedPublish |
| WitnessSlotReuse | NoRetiredSlotReuse |
| WitnessRecoveredTail | NoRecoveredTail |

The three-generation witness reaches the third changed root; the no-fault
safety invariants require its shared dependencies to remain durable throughout.
The retry witness includes a construction abort and a later published attempt.
The slot witness includes actual retirement before incarnation advancement.
The recovered-tail witness includes recovery that installs the post-cut update.

## Limits of this gate

The models do not verify byte serialization, malformed-page validation, prefix
or level checks, overflow, torn writes, actual 15-level traversal, bounded
buffers/cache eviction, v1 migration or v2 format dispatch, object payload
retirement, relocation chains, multiple application streams, provisional/mixed
transactions, online barriers, or nonobject logs. The cuts here are exact scalar
boundaries of whole committed transactions. The previous suites remain necessary
for richer cut, relocation, and generation rules. Durable page loss/corruption
is introduced only through named faults; correct operation assumes durable
storage preserves committed pages until authorized retirement. These protocol
checks do not establish measured amplification, bounded obsolete bytes, total
memory bounds, sustained storage progress, or any later milestone's acceptance.
The main model treats immutable leaf/index/root/cut dependencies as aggregate
sets with a prescribed child relation. It assumes canonical page contents and
correct stable-key routing; it does not derive them from bytes or traverse all
15 levels. Its numeric IDs label low/high abstract ranges rather than encoding
the concrete radix prefixes; only `StableRanges` computes literal ID/16 buckets.
Neither model establishes a refinement relationship to Rust code.

## Completed independent gate, 2026-10-26

The parent's independent SSD run matched **24/24 expected outcomes: 4 positive
checks, 15 fault controls, and 5 reachability witnesses**. Every recorded model
and configuration hash matches the frozen inputs. The durable repository copy
of the [complete evidence report](../../../docs/shisoft/gc-evidence/2026-10-26-incremental-directory-tlc.json)
preserves the commands, Java/jar/model/config hashes, log hashes, timings, exit
codes, and counts.

| Positive check | Independent outcome |
| --- | --- |
| Safe | Passed: 37,748,370 generated, 10,474,280 distinct, zero queued; 58.102 seconds |
| Liveness | Passed: 37,748,370 generated, 10,474,280 distinct, zero queued; 398.586 seconds |
| RangesSafe | Passed: 5 generated/distinct, zero queued |
| RangesLiveness | Passed: 5 generated/distinct, zero queued |

The run used eight workers, a 2 GiB Java heap, fingerprint polynomial 0, seed 1,
and SSD metadata at
`/home/shisoft/.cache/wasmtime-gc-tlc/incremental-directory-parent/`. The
independent liveness result completes the gate without reducing state bounds or
changing model/configuration inputs. The structural results still cover only
the fixed five-state trajectory, and the limits above remain applicable.

## Earlier local execution record, 2026-10-26

The executable inputs are frozen. Local completed evidence contains **23 of 24
expected outcomes: 3 positive checks, 15 fault controls, and 5 reachability
witnesses**. Main-model liveness did not finish locally because the `/tmp`
per-user quota was exhausted. This earlier local record alone is not a completed
24-check gate; the independent result above supplies the complete gate.

| Positive check | Local outcome |
| --- | --- |
| Safe | Passed: 37,748,370 generated, 10,474,280 distinct, zero queued, depth 63 |
| Liveness | Incomplete: quota error after 32,275,244 generated, 9,225,400 distinct, 505,530 queued, depth 49 |
| RangesSafe | Passed: 5 generated/distinct, zero queued |
| RangesLiveness | Passed: 5 generated/distinct, zero queued |

All 15 fault controls failed at their exact named invariant, and all five
reachability witnesses found their exact named witness. Neither category is
counted as a successful positive proof. The local safety run's TLC fingerprint
collision estimates were `1.5E-5` optimistic and `5.9E-5` based on actual
fingerprints. The structural checks cover only their fixed five-state path.

Preserved evidence is outside git on the SSD:

```text
/home/shisoft/.cache/persistent-gc-tlc-sidecar-20261026/
  prior-results.json       23 completed outcomes, commands, hashes, log paths
  preservation.json        source/artifact hashes and removed-state inventory
  resource-status.json     terminal status and incomplete-liveness counts
  sources/                 all 29 sidecar files as preserved before cleanup
  artifacts/               all 52 preserved logs/reports/helper artifacts
```

The evidence summary verifies every completed model/config/log hash before
consolidating the separate runs. Exact Java argument arrays are retained in
the individual reports. Java was OpenJDK 25.0.4.1; TLC was 2.19, revision
`5a47802`. Important SHA-256 values:

| Input / artifact | SHA-256 |
| --- | --- |
| tla2tools.jar | `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88` |
| IncrementalDirectory.tla | `6675921328f75f4929ee8f0cf52e12ea9db3fb456a6a28b14e42b5ab75c8f731` |
| StableRanges.tla | `9d5ac49aaff7b4b9d5b372b03ca76923740cff54cc44956ceab88e0fb5ff1431` |
| checks.json | `34de02c7977139a5be8584fee04d0fbb5d4163e77e336edf29ed4fad6d42b916` |
| Executable freeze.json | `bbfc521aa64b38f9be85da5d362cc2a381abe94065cbc857b327afc3d4d91ab0` |
| prior-results.json | `06fd20b6823ea744df42271f0d755b91e6874062f86756d66ca791609865283c` |

All sidecar TLC processes were terminal before cleanup. Only their `states`
directories were removed, releasing 4,605,571,451 bytes; no logs, reports, or
model sources were removed. No duplicate heavy check was launched afterward.
The parent's subsequent independent SSD run completed all 24 checks, as recorded
above. The earlier local 23/24 evidence and its incomplete liveness trace are
retained unchanged. The prior `/tmp` quota failure is neither a temporal
counterexample nor a passing local liveness check.

For resource-constrained reruns, serialize heavy runs and place TLC metadata
and reports on a filesystem with audited per-user quota. Free space reported
by `df` did not establish available `/tmp` user quota here. The installed jar
recognizes `-lncheck final`, which can defer repeated temporal analysis until
the completed graph, and `-gzip` for value streams. These options do not remove
the need to store the liveness graph; neither changes the model's bounds or
properties. The frozen runner does not add these flags automatically.

## Files added

All 29 added files are in this directory: `IncrementalDirectory.tla`,
`StableRanges.tla`, `check.py`, `checks.json`, this `README.md`, and the 24 `.cfg`
files named by the positive-check, fault-control, and witness tables above.
No parent runner, existing suite, runtime file, index, or commit was changed by
this sidecar. No Cargo command was run.
