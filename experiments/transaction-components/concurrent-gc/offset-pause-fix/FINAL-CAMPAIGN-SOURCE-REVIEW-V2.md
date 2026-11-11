# Final campaign review v2: moving profiles and CC metrics

2026-11-11. **SOURCE GO for the updated orchestration**, subject to the existing
final-source native/PMem qualification gates. This is a new receipt; the original
`FINAL-CAMPAIGN-SOURCE-REVIEW.md` and its hashes remain unchanged as research
history. No native code or runner code was edited by this review lane. No Cargo,
native executable, remote benchmark or server command was run.

## Confirmed scope

Pure Python enumeration yields 70 unique build jobs, including 42 native GC
executables. The 28 ordinary profiles remain; 14 new profiles select Retained
moving offsets across seven concurrency policies and both visibility modes.
Each moving profile explicitly forwards `moving-offsets` to `offsets` and
`wasmtime/transaction-gc-offset-moving`.

There are 8,836 unique executable cases:

| Suite | Cases |
| --- | ---: |
| Ordinary GC measurements | 5,040 |
| Retained moving-offset GC measurements | 840 |
| Ordinary GC warmups | 336 |
| Moving-offset GC warmups | 56 |
| CC cells | 2,520 |
| Standalone logging cases | 8 |
| Standalone offset/table cases | 12 |
| Auxiliary probe tests | 24 |

Thus the GC comparison has 5,880 measured trials and 392 warmups. The 588 native
composition gaps, 56 unsupported Reference/Parallel moving-offset combinations
and eight separate unrun PMem checks remain explicit. Supported Retained moving
combinations are now executable cases, not placeholders. Warmups sort before
measurements; suite filtering never removes other suites from the ledger.

Every GC case and warmup retains CPUs 0–7/node 0. Every CC case retains CPUs
0–15/node 0, including the smaller worker counts. Moving cases use the same
artifact, source, media, placement, failure, retry and resume checks as ordinary
GC. Existing source-freeze and raw-evidence guarantees from v1 remain in force.

## Closed finding: empty CC metrics

`validate_cc` now calls `validate_cc_metrics` for completed cells. It requires
the schema's measurement, count, latency, fairness, GC, version, schedule,
restore and anomaly fields. Requested elapsed time must match the 500-ms recipe;
effective time must be positive. Counts must be unsigned u64 values, satisfy
the existing attempt/commit/retry identities and report zero unexpected errors.
Throughput must be finite, nonnegative and consistent with counts/time. Driver
and cell GC policy must agree. Write-skew schedule/restore presence is checked.
The anomaly flag remains report evidence rather than a reason to discard a cell.

The actual Rust `CellMetrics`, `AttemptCounts`, restore construction and throughput
formula were checked against these rules. Missing or empty metrics now fail.
Resume also rechecks positive libtest completion before accepting a stored CC
result. This closes the v1 finding without changing benchmark runtime semantics.

## Moving capability and performance limits

GC JSON now reports actual compile-time `moving_offsets` and the selected
collector's `supports_moving_objects()` result. The campaign validator requires
both flags and rejects a mismatch with the requested profile. Table collectors
support movement; ordinary offset builds do not; the new Retained moving builds
do. Unsupported collector substitutions are rejected.

The independent graph/scalar/alias/cycle/reopen oracles and matched transaction
work apply to all moving cases. Existing synchronous selected-C moving/rebind
work remains a disclosed residual. A long public call or admission closure is
measured and retained; no timing threshold removes that valid result. Compiled
moving capability does not alone prove relocation happened in a particular
trial: use its actual copied-object/byte counters when making that claim.

## Executed checks and limits

`python3 -B -m unittest -q test_remote_all_components`: **16 tests passed**
(0.165 seconds in this review run). These fixtures cover all 840 moving trial
oracles, moving flag rejection, retention of synchronous moving results,
strict CC metrics, placement and moving execution/resume ledger behavior.
The command mocks native execution and storage; it is not a hardware test.
In-memory enumeration independently checked all counts, distinct build/case IDs
and every placement. The companion JSON freezes reviewed inputs.

This receipt does not assert that the 42 native builds compile, that the 5,880
trials have run, that every configuration passes, or that pause targets were
achieved. Those outcomes must come from the final native qualification and
campaign evidence. Native PMem evidence remains separate from files on DAX.
