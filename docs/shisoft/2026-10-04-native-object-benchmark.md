# Native transactional object benchmark baseline

## Scope

`examples/transaction_benchmark.rs` exercises exported Wasm functions through
typed host calls, rather than benchmarking only Rust transaction data structures.
It uses the public checked storage API, exact retained module bytes, Cranelift
`Speed`, the copying collector, and no guest-debug instrumentation.

The single-worker cases are:

| Case | Operation |
| --- | --- |
| Ordinary `noop` | Scalar typed host/Wasm call, no transaction or heap access |
| Native `empty` | Scalar typed `tfunc` call with no transactional field access |
| `read` | Read the account balance through the bank root |
| `write` | Subtract one and return the updated balance |
| Native `abort` | Subtract one inside a block, then explicitly abort with code 7 |
| `publish` | Allocate an account and bank, share the account in two fields, replace the root |

Ordinary WasmGC supplies matching `read`, `write`, and `publish` controls.
Native cases use default in-memory storage and checked file-backed storage.
Every workload/repetition starts from a fresh bank. Mutation and publication
measure whole transactions, not an isolated commit instruction.

## Measurement contract

The arguments are measured calls, repetitions, and warmup calls. Defaults are
1,000 / 3 / 100; bounds are 1..10,000 / 1..10 / 0..1,000. File-backed logs have
128 blocks of 512 KiB (64 MiB). Log exhaustion fails the run rather than being
counted as successful throughput.

One timer surrounds each batch. `ns_per_call` is its arithmetic average, not a
latency percentile. The three-repetition tables below take the median of these
batch averages. Calls include typed host/Wasm dispatch, guest execution, and
transaction completion. Compilation, instance startup, storage creation,
warmup, explicit post-sample GC, and validation are excluded. Ordinary
allocation may trigger automatic GC within its timed batch. Native graph
publication does not measure persistent-history collection, so it is not a
steady-state memory-reclamation comparison.

After measurement, the harness checks return values, expected final balance,
and shared account identity after GC. For file-backed cases it closes the Store,
creates a fresh Engine, perturbs its type registration, and compiles the exact
module again outside the timer. It separately measures:

1. `open-storage`: manifest comparison plus backend opening and recovery.
2. `instantiate-recovered`: normal instance allocation, type/function binding,
   root installation, and startup.

It then verifies the recovered balance and aliases after GC, commits another
write, and verifies another abort. These checks are outside recovery timing.
Reopen is warm-cache, same-process recovery into a new Engine/Store, not a cold
machine reboot, interrupted-commit experiment, or power-loss guarantee.

Only accept JSONL with a successful process exit and final `complete` record.
Samples are emitted after their correctness checks; a failed run is not a valid
complete benchmark. Debug builds label themselves `debug-probe`.

## Reproduction

```sh
cargo run --offline --release --features transaction --example transaction_benchmark -- 1000 3 100 > /tmp/txn-object-single.jsonl
cargo run --offline --release --features transaction,transaction-mvcc --example transaction_benchmark -- 1000 3 100 > /tmp/txn-object-mvcc.jsonl
```

Set `TMPDIR` to an existing directory on the filesystem being measured:

```sh
mkdir -p target/transaction-bench/object-disk-scratch
TMPDIR="$PWD/target/transaction-bench/object-disk-scratch" \
  cargo run --offline --release --features transaction --example transaction_benchmark -- 1000 3 100 > /tmp/txn-object-disk.jsonl
```

The recorded run used a standalone host manifest with only `wasmtime`
(`default-features = false`, `cranelift`, `gc-copying`, `wat`,
`transaction-cc-lockbased`, optionally `transaction-mvcc`), `serde_json`, and
`tempfile`. This reuses the example source without the CLI's development-feature
closure. Saved feature graphs confirm that the runtime `debug` feature was
absent. The normal example commands above also leave guest debugging disabled,
but can compile additional crate features through the CLI's dependencies.

## Initial local results

Date: 2026-10-04. Host: AMD Ryzen 9 9950X3D2, 32 logical CPUs, Linux x86-64.
Toolchain: `rustc 1.100.0-nightly (5db7f4be8 2026-09-01)`. Base revision:
`aec3e5725f6027ac50db5c0064ee7363e45980f9`, with the current uncommitted research
changes. Both profiles use lock-based concurrency control. Background activity
was present and CPUs were not pinned. These are short exploratory measurements,
not publication-quality comparisons or a ranking of MVCC against single-version.

The default `/tmp` is **tmpfs**, not a persistent disk. Its file-backed numbers
measure the file/log/recovery code path with RAM-backed files and cannot measure
physical storage durability costs. A separate run uses ext4 on
`/dev/nvme2n1p2`; filesystem and device-cache behavior still affect those results.

Median microseconds per typed call in the tmpfs run:

| Case | Single-version | MVCC |
| --- | ---: | ---: |
| Ordinary scalar call | 0.018 | 0.017 |
| Ordinary read | 0.017 | 0.017 |
| Ordinary write | 0.022 | 0.022 |
| Ordinary publication | 0.035 | 0.035 |
| In-memory empty transaction | 0.578 | 0.605 |
| In-memory native read | 1.535 | 1.050 |
| In-memory native write | 3.028 | 3.490 |
| In-memory explicit abort | 1.324 | 1.333 |
| In-memory two-object publication | 3.690 | 5.522 |
| File-backed native write on tmpfs | 21.970 | 22.071 |
| File-backed publication on tmpfs | 40.746 | 43.073 |

Opening after 1,100 publication workload calls takes a median 1.436 ms in
single-version and 1.491 ms in MVCC on tmpfs. Recovered instantiation separately
takes 0.031 ms and 0.038 ms. Only the latest bank/account pair is the live root
graph; historical publication cost is therefore distinct from current graph size.

Raw object results and runtime feature graphs are under
`target/transaction-bench/2026-10-04-native-objects/`. Each complete run contains
42 call samples and 30 recovery samples. Generated files are local artifacts,
not committed source fixtures.

Median **milliseconds** per file-backed mutation on the ext4/NVMe filesystem:

| Case | Single-version | MVCC |
| --- | ---: | ---: |
| Native write | 6.094 | 5.726 |
| Two-object publication | 5.948 | 13.886 |

These are a separate filesystem run, not another estimate of the tmpfs table.
The three MVCC write averages range from 2.812 to 6.079 ms; publication ranges
from 10.838 to 16.135 ms. This variability prevents a confident policy ranking.
Read-only and empty transactions do not pay this mutation cost. Opening after
publication takes medians of 1.307 / 1.839 ms; recovered instantiation separately
takes 0.038 / 0.046 ms, for single-version / MVCC respectively. Recovery is
warm-cache; these small values do not make a cold-recovery claim.

The large disk-versus-tmpfs gap makes file-log synchronization the first profiling
target. This is an inference from the measurements, not a breakdown of time
spent in individual flush syscalls. Keep synchronization/commit-ordering
guarantees intact until their costs and recovery invariants are understood.

## Separate contention companion

The existing concurrency-control benchmark already supplies invariant-checked
parallel granule workloads; there is no need to create a second scheduler here.
The companion invocation was:

```sh
CARGO_NET_OFFLINE=true python3 scripts/transaction-cc-bench.py \
  --policies lockbased,mvcc-lockbased --backends vmemory,file-backed \
  --workloads read-only,disjoint-writes,hot-key,write-skew \
  --workers 1,2 --warmup-ms 20 --measure-ms 100 --repetitions 3 \
  --output-dir target/transaction-bench/2026-10-04-native-objects-companion
```

Both policies complete and the reporter validates all 96 core cells and 24
`tfunc` controls. Workloads include contended hot-key increments and write-skew
schedules that must preserve the serializable invariant. Requested duration is
100 ms per cell, with retry/drain/GC time included in effective throughput.
This companion also uses the default tmpfs backing directory.

These cells use internal parallel `TransactionState` workers and linear-memory
granules, not concurrent calls to the public checked native-object store. They
must not be pooled with native-object timings or presented as proof of concurrent
public-store scalability. Public checked storage still requires exclusive
access and one module instance per Store.

## What to do next

The following performance work is deferred. The current priority is the meeting
correctness map in `docs/shisoft/2026-10-04-meeting-correctness-coverage.md`.

1. Profile file-log staging and synchronization on the intended disk. The
   disk-versus-tmpfs gap is large; measure flush counts, byte ranges, and syscall
   time before deciding whether safe batching can help. Do not remove durable
   commit ordering to improve timings.
2. Profile empty transaction entry/exit and native read paths in release mode.
   They already cost appreciably more than the scalar host/Wasm control; do not
   remove permission cleanup or identity rewriting just to improve timings.
3. Sweep graph size and publication history, including explicit persistent-GC
   maintenance, then repeat recovery measurements. Two-object replacement alone
   does not characterize long-running retained object graphs.
4. Repeat longer, pinned-core runs on the intended storage device before making
   architectural or concurrency-policy decisions.

Correctness stays the gate: reference identity, fresh permissions, scalar/result
behavior, rollback, and live reopen must remain green for any optimization.

## Validation

The new example's three tests pass in both single-version and MVCC builds.
The native reference-boundary, checked-reopen, and public-storage regressions
also pass: 28 tests per profile including the benchmark tests. All four release
object runs (two visibility modes, tmpfs and ext4) finish with validated record
counts: 168 call samples and 120 recovery samples altogether. The contention
reporter accepts the complete companion run; its Python regression suite passes
26 tests. Targeted Rust formatting and `git diff --check` pass.
