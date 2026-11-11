# Reference GC

Reference is the third selectable persistent collector. It performs one
synchronous full mark with a `Vec` worklist and `BTreeSet` of seen identities,
then uses the existing durable publication and reclamation coordinator. It has
no workers or durable tracing frontier. Every outgoing slot is read; only repeat
object traversal is skipped. Mandatory source validation remains in place.

## Current native implementation

Enable `transaction-gc-reference` and select
`TransactionPersistentCollector::Reference`. Both the root package and the
Wasmtime library expose the feature. It supports object-table and offset
addressing, with single-version or MVCC transactions. Reference offsets remain
nonmoving even when `transaction-gc-offset-moving` is compiled; explicit offset
relocation is rejected. Existing collector defaults remain preferred when their
features are compiled; a Reference-only build defaults to Reference.

The implementation is small and shares the storage engine:

| Responsibility | Source |
|---|---|
| Full graph trace, cycles, aliases and callback checks | [durable_gc/reference.rs](../../../../crates/wasmtime/src/runtime/transaction/durable_gc/reference.rs) |
| Captured-root adapter, source validation and full-set import | [state/reference.rs](../../../../crates/wasmtime/src/runtime/transaction/state/reference.rs) |
| Idempotent completed-mark import and exact count check | [paged/completed_import.rs](../../../../crates/wasmtime/src/runtime/transaction/durable_gc/paged/completed_import.rs) |
| Selector, feature availability and capabilities | [collector.rs](../../../../crates/wasmtime/src/runtime/transaction/collector.rs) |
| Capture, context encoding, recovery and shared cleanup | [state.rs](../../../../crates/wasmtime/src/runtime/transaction/state.rs) |
| Capability-aware automatic scheduling | [transaction_gc_schedule.rs](../../../../crates/wasmtime/src/runtime/store/transaction_gc_schedule.rs) |

The adapter completely prepares each object's physical source before exposing
edges and releases its prepared frame at validated `End`. It retains no worker
or cross-object edge cache. Dangling targets, unreadable sources, invalid callback
progress and canonicalization errors fail closed before completed liveness.

## Calling contract and example

Reference requires `max_slices = None` and `interleave_transactions = false`.
Unsupported requests fail before collector work. Actual GC admission and the
applicable MVCC barrier exclude transactions while required capture, tracing,
publication and cleanup run. There is no deliberate hold after that work finishes.
Active snapshots and pending commits retain their existing admission restrictions.

Given an engine and a matching transactional module, use fresh storage paths:

```rust
use wasmtime::{
    Instance, Store, TransactionComponentConfig, TransactionPersistentCollector,
    TransactionPersistentGcConfig, TransactionPersistentGcSchedule,
    TransactionStorageConfig, TransactionStorageMode,
};

let mut store = Store::new(&engine, ());
let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
    memory_path: "reference-memory".into(),
    log_path: "reference-log".into(),
    mode: TransactionStorageMode::Create { log_blocks: 128 },
});
profile.persistent_collector = TransactionPersistentCollector::Reference;
store.configure_transaction_components(&module, &profile)?;
let instance = Instance::new(&mut store, &module, &[])?;
// Run application calls here.
let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
assert!(report.complete);
```

For automatic collection, set this before configuring the Store:

```rust
profile.automatic_gc = Some(TransactionPersistentGcSchedule {
    gc: TransactionPersistentGcConfig::default(), // None / noninterleaved
    ..Default::default()
});
```

A Reference-only default schedule already uses this full-call contract. Explicit
Reference selection in a multi-collector build needs the compatible `gc` override
shown above; an incremental default schedule is not silently widened.
`slice_bytes`/`slice_work` still govern common maintenance pieces, not the full
Reference trace. Worklist/seen/frontier RAM and total latency are unbounded;
`metadata_cache_bytes` is not an end-to-end memory limit.

## Publication, recovery and selection

The full graph trace finishes before any mark import. Imported `SEEN|DONE`
identities can be checkpointed in batches, but partial imports remain
non-authoritative `Roots` with `root_cursor=0` and `pending=0`. Recovery reconstructs
ALL captured roots and retraces with fresh RAM state; imported `DONE` bits never
prune that traversal. Exact imported count is checked before finishing, and only
an acknowledged `Complete` checkpoint enables the shared cleanup path. Selected
control, source leases and retirement checks still govern physical freeing.
Completed recovery does not require already-retired original E bodies.

**Current context contract:** existing RGC6 byte 254 explicitly encodes
`RetainedGraph=0`, `ParallelSnapshot=1`, `Reference=2`. Unknown values fail.
Capture and closing preserve the exact enum; recovery compares it with the
selected collector for complete and incomplete checkpoints. Reference also
rejects interleaving even when complete. The 340-byte layout is unchanged, and
Reference sidecar tags remain 6 for tables and 7 for offsets. There is no
compatibility fallback for experimental Reference checkpoints encoded as 0.

**Superseded initial design:** sharing a boolean context discriminator was
initially accepted; the trial allowed Reference and Retained to share byte 0.
A sidecar-change fixture exposed the missing independent checkpoint-kind binding.
The [selection decision](selection/README.md), checked before the writer change,
supersedes that boolean proposal and the corresponding initial review wording.
The original 22-case protocol evidence is preserved unchanged.

Exact-kind binding applies only while a PGC checkpoint/context is present.
After required PGC metadata is safely forgotten, common C-only storage may have
no historical collector kind to compare. Normal sidecar selection and common
control/storage checks remain. No cryptographic historical sidecar binding is
claimed, and no extra C-only kind record, artificial metadata retention or pause
is introduced. The negative selection fixture acknowledges a partial import
before tampering, so it tests a checkpoint whose kind still matters.

A persistent-root error causes no new collector advancement or proof publication.
A fresh pre-capture error preserves application admission; an existing pending
cycle remains closed. No artificial fresh-error latch was added.

## Qualification and frozen evidence

Final qualification records **12 profiles: 1,075 passed, 0 failed, 46 ignored**,
plus **three successful production checks**. These are filtered test executions,
not the whole repository suite. Exact commands, profile counts, ignored-test
scope, source hashes, scoped formatting and the post-matrix root-feature-forwarding
note are in [NATIVE-RESULTS.md](NATIVE-RESULTS.md),
[native-results.json](native-results.json) and
[production-checks.json](production-checks.json). Library Rust sources stayed
unchanged after the matrix; the root manifest forwarding addition is recorded
separately. This lane verified the recorded test-log hashes and ran no Cargo.

**39/39 expected TLA+ outcomes matched before their corresponding semantic
changes:** [22 protocol cases](RESULTS.md) and [17 selection cases](selection/RESULTS.md).
Frozen inputs, JAR hashes, commands and compressed full logs remain in `evidence/`
and `selection/evidence/`. Both suites have independent Astra review. The parser-
rejected initial draft remains archived separately and contributes no proof.

Reproduce each suite into a new output directory with its recorded JAR:

```sh
python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/protocol
python3 selection/evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/selection
```

The models abstract shared control/storage authority, source immutability and
native representation. They do not establish adapter budget behavior, uncertain
publication I/O, native MVCC internals, OS power-loss behavior, multi-Store
concurrency, a memory/latency bound or liveness. The selection suite assumes a
present validated checkpoint. Actual native source findings and subsequent gap
resolutions are in [NATIVE-REVIEW.md](NATIVE-REVIEW.md).
