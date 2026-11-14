# Registered old-MVCC physical selection supplement

Separate worktree: `.worktrees/offset-read-cost-snapshot-2026-11-13`, starting at
`a6f10abbb5aa8707e5cf5899819cd31f852f492b`. The main offset-read-cost measurement
worktree is frozen and is not modified by this supplement.

This measures the existing physical version selector against a **genuine old
registered snapshot**, plus separately defined admission, resolve and projection
helper operations. It is a standalone physical-selection kernel, below the
complete Wasm permission and concurrency-control endpoint. Its timings must not
be added to or subtracted from endpoint timings as component costs.

## Actual registration and source protection

The WAT fixture has one pglobal pointing to one tstruct with one mutable i64.
Seed commits value 7. `SnapshotReadProbe::register_after_seed(&mut store)` then:

1. Rejects active transactions or any automatic/past persistent GC activity.
2. Obtains that Store's existing shared publication runtime.
3. Calls its visibility facade's real `begin_snapshot()`; the retained
   `SnapshotRegistration` captures the currently visible coordinator timestamp.
4. Uses the existing quiescent chain publication observer to locate the sole
   child's physical raw reference. It rejects any other graph shape or scalar
   value. It reads canonical committed records; it does not forge a raw address.

The host performs exactly history exported update transactions while that old
registration remains live. Each increments the child value by one and commits.
`prepare` consumes the probe, verifies the same owning runtime, registers the
current visible snapshot, and acquires a real User region permit and collective
source admission. The resulting session borrows the Store until finished and
is not Send/Sync. No Store mutation is permitted through that borrow.

Both registrations remain live throughout measurement. The old one pins the
MVCC history cut; User/collective admission separately protects the physical
source. The existing durable-log adapter and collective scopes handle mapping
and geometry validation. There is no unsafe pointer/view construction, fake
snapshot timestamp, caller-provided raw reference, or change to selection or
GC algorithms.

Normal completion explicitly calls `SnapshotRegistration::finish()` for both
registrations after releasing collective/source protection. Failure paths use
the registrations' existing Drop cleanup. No manual coordinator state edits or
synthetic authority are introduced.

## CLI

Every option takes a value, including booleans. The storage directory must be
empty; the program never removes it. This supplement has no recovery mode.

```sh
/path/to/wasmtime-offset-read-snapshot \
  --data-dir /scratch/snapshot-old-64 \
  --history 64 --selection old --iterations 10000 --calls 100 \
  --warmup true --label offset-mvcc-snapshot-bare
```

- `--history`: 0, 1, 8, 64; default 64. These are real committed updates.
- `--operation`: select (default), admission, resolve, project; definitions below.
- `--selection`: old or current; default old. Timestamp comes only from the
  corresponding authentic registration. Expected values are 7 and 7+history.
- `--iterations`: physical selections per batch; 1..1000000000, default 10000.
- `--calls`: number of batches; 1..1000000, default 1. These are native API calls,
  not Wasm transaction calls. No guest transaction runs in the measured interval.
- `--warmup`: true/false, default false. True performs one real selection/read
  before the measurement gate. This can install the selector's existing forward
  shortcut. The harness does not write or invent any shortcut itself.
- `--log-blocks`: default 512.

Admission and collective scope setup are outside each batch timer. Every
operation repeats the existing implementation, without changing its algorithm:

| Operation | Repeated operation inside batch timer/count interval | Checksum factor |
| --- | --- | --- |
| select | Resolve initial anchor, select at genuine registered cut, read scalar field | selected value (7 or 7+history) |
| admission | runtime.validate_user_admission_fast with the actual retained permit | 1 |
| resolve | scope.resolve(initial anchor), validate the returned object identity | actual canonical object_id |
| project | selected.read(StructField(0)), validate actual scalar | selected value |

For project, a real scope resolves and selects the record once **before every
batch's timer and counter interval**; its actual User/collective protection
remains live. This is the safe selected-record helper with source mapping locks
and bounds checks, not the endpoint's warm borrowed-view decoder. Admission
and resolve do not select versions or project fields in their batch loops.
All operations still run a full selected-value oracle after measurement, then
the independent current-value Wasm oracle after session finish.

No selected frame or endpoint borrowed view is reused between select iterations.
With warmup=false, the first measured selection can itself install a normal
forward shortcut; subsequent iterations need not have identical forward-hop
counts. Project's preselection can also install the normal shortcut outside its
batch interval. Old selection still walks the actual predecessors for its cut.

There is one Instant timer per batch and one outer interval timer; there are
no per-read or per-stage clocks. Outer elapsed includes batch setup, project
preselection when applicable, count start/finish, accumulation and storing
results in a preallocated Vec. JSON construction occurs after perf disable.
Batch elapsed includes the selected operation and per-operation factor checking;
admission/scope setup and project preselection are outside that timer. JSON
reports total operations as its denominator and separate selected-operation
counts, with project setup selections explicitly outside batch intervals.
No subtraction or additive attribution is inferred between these operations.

## Gates and optional mechanism counts

`--ready-file PATH --go-file PATH` writes readiness JSON/PID after all setup and
optional warmup, then polls for go-file existence. Both must be absent at start.
Wait until the ready JSON is complete before parsing: creation precedes writing.
Default `--gate-timeout-ms` is 60000. Gate waits are outside all batch timing.

`--perf-control CTL_FIFO --perf-ack ACK_FIFO` uses parent-created FIFO paths and
perf `--delay=-1 --control=fifo:CTL_FIFO,ACK_FIFO`. Enable/disable each wait for
`ack\n`; Linux perf's trailing NUL padding is accepted only before a fresh ACK
response. Embedded NUL or malformed ACK content is rejected. FIFO I/O is
nonblocking, uses direct file APIs, and invokes no shell. Perf enable ACK precedes
the outer loop; disable ACK precedes final validation. On a batch error the
harness still attempts count shutdown and perf disable before propagating it.

The default binary has `transaction-read-cost` but no TLS events. `--features
observe` adds `transaction-read-counts`. The native batch helper resets/enables
counts immediately before each operation loop, then disables/snapshots counts
after its timer. The driver sums those snapshots after perf disable. Batch and
aggregate counts exclude all setup, project preselection, optional warmup and
final validation. Unlike those TLS counts, the **outer perf interval includes
batch setup and project preselection**. The batch API owns its count lifecycle;
callers should not nest another observation interval around it.

Expected loop-level distinctions can be verified by observed counts: admission
has N LiveAdmissionCheck events; resolve has N FrameResolve events; project has
N DirectDecode events. All three should have zero ForwardHop/PredecessorHop in
their batch-count snapshots. Project preselection can have those events outside
the batch snapshots. Endpoint StructGet/CastRead counters need not match native
operations: this kernel calls physical helpers, not Wasm gets or casts. Counts
are diagnostic and their timings remain separate from bare throughput runs.

## Build handoff

The first authorized build exposed missing Store T:static bounds; build-v1 logs
preserve that failure. Build-v2 succeeds for both bare and observe binaries, and
the 80-case smoke matrix validates all four operations, histories and selections,
with a warmup subset. Timing begins only after committing the frozen sources.
The standalone manifest
uses the endpoint harness's dependency graph/release configuration and copied
ignored lockfile, fixed to offset+MVCC+read-cost. Reproduction after permission:

```sh
CARGO_TARGET_DIR=/path/to/separate/snapshot-bare \
CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
cargo build --release --locked \
  --manifest-path experiments/transaction-components/offset-read-snapshot/Cargo.toml
```

Build another isolated target with `--features observe` for counts. Keep the
binaries, build logs, exact source and binary hashes with results. The sole
runtime integration is an offset+MVCC cfg-gated module include and reexport in
read_cost.rs. The new module is not compiled when read-cost is absent, and its
include is absent for table or non-MVCC builds. It changes no existing algorithm.

Suggested parent smoke matrix before measurement: both bare/observe,
history=0/1/8/64, selection=old/current, operation=select/admission/resolve/project,
warmup=false/true, iterations=1 and 129,
calls=2; verify old 7, current 7+history, timestamps advancing only for positive
history, aggregate/batch checksum agreement, zero GC, and explicit snapshot
finish. Check predecessor counts for old positive history against current
selection, without assuming counts before observing them. Exercise two FIFO
ACK responses with trailing NUL padding.

## JSON contract

One stdout JSON line, schema `offset-read-snapshot-v1`; ok=false plus nonzero
exit on error. Successful output includes:

- args, compiled build components, addressing/visibility, observe/debug flags.
- WAT FNV-1a64/source size, initial canonical raw reference and object identity.
- Actual old/current/selected registered timestamps; lifetime and finish facts.
- Setup timings, optional warmup value/time, gate wait, post-validation time.
- Exact batch count, iterations/batch, total selected-helper operations, operation
  definition, checksum factor, physical selections/projections or admission/frame
  operations, project preselection setup count, per-batch/aggregate checksums,
  batch and outer elapsed, sum of batch elapsed, per-batch and summed TLS counts.
- Post-read selected-value oracle, independent current-Wasm-value oracle after
  finishing the native session, and persistent GC status including last_error.

The source snapshot pins old history before any committed updates. At history=0
old/current timestamps can be equal. At positive history the current timestamp
must be strictly newer. The native session checks expected values on every
iteration and again after measurement, then the Wasm oracle checks the current
value after explicit snapshot cleanup. No performance claim is established
until the parent completes its build, runtime smoke and actual sampling runs.

## Authorized campaign runner

`campaign.py` is a serial runner pinned to CPU 2; all native children are pinned
to CPU 14. Each child waits at a readiness gate while the runner verifies its
actual /proc CPU affinity. Commands, binary/source hashes, raw stdout/stderr,
ready facts and strictly validated normalized results are saved per case. The
`validate.py` module checks independent values/checksums, registered timestamp
advancement, zero GC, exact denominators and per-batch/aggregate count oracles.

Run stages smoke, timing, counts, then summary, always using the copied frozen
binaries and a new stage directory. `timing` has five repetitions per specified
cohort; `counts` is a separate diagnostic stage. `summary` revalidates every
native output and writes observations.csv, summary.json and summary.md under
the supplied campaign root. The primary ns/operation is summed batch elapsed
divided by exact operations; outer ns/operation is also retained separately.

```sh
taskset -c 2 env PYTHONDONTWRITEBYTECODE=1 python3 \
  experiments/transaction-components/offset-read-snapshot/campaign.py \
  /path/to/snapshot-v1 timing --build-dir /path/to/snapshot-v1/build-v2
```
