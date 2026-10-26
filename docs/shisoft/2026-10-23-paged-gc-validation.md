# Paged transactional GC: formal checks, implementation, and limits

Historical report for the October 23 increment. The
[October 24 directory checkpoint report](2026-10-24-directory-checkpoint-validation.md)
supersedes the directory/recovery/history-retirement status below.

This report covers the revised GC implementation in `.worktrees/persistent-gc`.
The [design](2026-10-21-transactional-gc-meeting-design.md) remains the target.
The [earlier implementation report](2026-10-23-durable-gc-implementation.md)
describes the preceding DGC1 collector and its historical test results.

The new public path uses paged metadata, incremental publication, bounded root
preparation, dependency-aware GC-history retirement, and a limited quiescent
mixed-chunk cleaner. **It does not yet provide end-to-end bounded recovery RAM
or bounded long-term storage consumption for the entire object store.** Online
collection remains a later milestone.

## TLA+ gate before implementation

The [reproducible TLC runner](../../tests/transaction_gc_tla/README.md) checked
31 configurations before runtime edits: ten positive exhaustive checks and
21 deliberate negative controls. All expected outcomes matched. The checked
model/config hashes were verified again against the final source files.

The models cover progress/discovery atomicity, durable checkpoint dependencies,
committed replay cuts, conditional relocation, pin release, generation reuse,
and progress under stated fairness/failure assumptions. Unsafe variants fail
when a guard is removed. In particular, insufficient source/target reservation
can prevent progress even under fair scheduling.

These are finite protocol checks, not a refinement proof of Rust, a proof of
the models' composition, or a hardware persistence/performance result. The
runner records model hashes, commands, logs, expected violations, and state
counts. The suite README documents the finite bounds and assumptions.

## Implemented components

| Component | Behavior |
| --- | --- |
| Paged marks and cursors | A sparse radix tree covers full-width object IDs. Leaves contain marks and resumable scan cursors; index summaries locate pending work. Dirty metadata has a validated capacity, including reservation for a source and a new target. |
| Incremental checkpoint | `PGC1` publishes immutable changed leaves and ancestor paths, sharing unchanged subtrees. There is no periodic full-live-set rewrite. Page dependencies reach persistence before the manifest's main-log commit. |
| Addressed storage | Page references bind storage incarnation, physical region/chunk/block, generation, offset, size, and record identity/checksum. Missing or corrupt referenced pages are errors, never empty coverage. |
| Root preparation | Persistent roots and volatile bridges feed bounded root/frontier builders. Per-slot visit state avoids another graph-sized visited set. Preparation consumes `max_slices`; before the first manifest, a crash abandons preparation safely. After publication, the durable fixed view resumes. |
| Runtime context | `RGL5`/`RGI5` pages carry logical positions and tree tags. Exact physical-reference membership prevents repeated failed captures in the same epoch from retaining all their abandoned context pages. |
| Metadata retirement | Fixed-depth lookup checks whether a candidate mark/index/context page is still needed. Old GC log blocks are retired before their unreferenced data chunks; shared current pages and surviving log pointers remain protected. |
| Recovery selection | Recovery selects the latest committed paged manifest without retaining every GC payload. Application winner candidates spill through a 4,096-record buffer and bounded external merges. Completed liveness filters objects without another full live-ID set; changed application state uses the safe reachability fallback. Final application winner/directory state remains resident. |
| Identity and cleanup | Sparse object slots avoid allocating memory proportional to the highest ID. Local and shared-directory cleanup use cursors; allocation frontiers and handle tombstones preserve identity. |
| Mixed-chunk cleaning | Eligible sealed object-only chunks are checked, live current records copied in increments, and explicit `GCRL1` decisions published before changing directory/cache locations. Logical object versions and identities remain unchanged. |
| Relocation recovery | Decisions are discovered before original publication bytes are read. Expected-source chains redirect original log entries to validated final copies even after original/intermediate storage is retired or reused. Ordinary conflicting equal-version publications still fail. |
| Uncertain outcomes | Graph/storage failures stop speculative work. An uncertain relocation decision blocks transaction execution until committed redirects are replayed into the directory and caches. |

GC pages and decisions use logical streams in the existing physical transaction
log/storage system. This is not a separate GC log file. The implementation does
not claim that allocation and block-metadata updates are sequential physical
writes; those existing backend mechanisms still need an I/O audit.

## Public behavior and enforced limits

`Store::transaction_persistent_gc(config)` remains exclusive and quiescent.
Transactions cannot execute while a durable collection is pending. Calls can
return incomplete progress and continue in later calls. Root preparation before
the first durable manifest blocks mutation in the current process; a crash at
that stage restarts preparation from recovered roots.

Tracing resumes its published cursor. Physical cleanup cursors are process-local:
after reopening a completed mark, a fresh cycle may perform the remaining
cleanup. This is conservative recovery, not durable resumption of every cleanup
cursor or a promise to avoid retracing after every crash.

The configuration controls scan bytes/work, batching, metadata reservation,
buffered metadata work, and maximum slices per call. Invalid configurations are
rejected before admission or mutation. The metadata budget is a conservative
reservation for the collector and its specified adapter buffers, not an RSS
measurement or a bound on every allocation in Wasmtime.

`durable_batches` counts tracing-manifest publications, not relocation decisions.
`durable_metadata_bytes` counts tracing/context payload, excluding framing,
relocation decisions, and object copies. `copied_bytes` counts completed raw
object relocations; it is not total device traffic or failed-copy write volume.

The first mixed cleaner accepts encoded object records of at most **64 KiB**,
including the outer data header, and source chunks of at most **16 blocks**.
Copy increments are at most **2,048 bytes**. Allocation and whole-record
validation have separate fixed bounds; they do not read only 2,048 bytes.
The current mixed-cleaner controller supports source region zero.
Oversized records, writable tails, and chunks containing metadata are retained
conservatively. Current runtime/cache references and admission barriers prevent
premature source retirement. MVCC mode requires the existing quiescent barrier
and rebase; this is not an online MVCC collector.

## Validation

Commands from the worktree:

```sh
python3 tests/transaction_gc_tla/check.py
cargo test -p wasmtime --lib --offline -j4 -- --test-threads=4
cargo test -p wasmtime --lib --features transaction-mvcc --offline -j4 -- --test-threads=4
```

| Run | Result | Log |
| --- | --- | --- |
| TLC gate | 31/31 expected outcomes; ten positive and 21 negative controls | `/tmp/transaction-gc-tlc-gate/report.json`, superseded progress entries in `/tmp/transaction-gc-tlc-progress-final/report.json` |
| Default library suite | 1,359 passed, zero failed, nine ignored; 49.86 seconds | `/tmp/persistent-gc-paged-default-final.log` |
| MVCC library suite | 1,498 passed, zero failed, nine ignored; 52.64 seconds | `/tmp/persistent-gc-paged-mvcc-final.log` |

After those full runs, a reporting-only correction excluded the manifest's
44-byte framing from `durable_metadata_bytes`. The public batching/resumption
test was rerun successfully in both configurations; logs are
`/tmp/persistent-gc-paged-counter-default.log` and
`/tmp/persistent-gc-paged-counter-mvcc.log`. All 35 changed/new Rust files passed
the selective formatting check, and `git diff --check` passed. Changes remain
unstaged and uncommitted.

The ignored crash-child helper is explicitly executed by its parent process
test; other ignored cases are not counted as passes. Formatting and
`git diff --check` are checked separately.

Coverage includes:

- All 256 bounded three-node graphs against an independent reachability oracle,
  including cycles, aliases, null edges, and restart at published prefixes.
- Failure before/after page and manifest writes, including a durable commit
  whose acknowledgment is lost; missing/corrupt pages and invalid coverage.
- Sparse high IDs, partial large-array scanning, tiny metadata reservations,
  changed-path-only writes, shared pages, and bounded dependency lookup.
- Every append boundary in context construction, repeated same-epoch failed
  captures, removal of abandoned pages, and continued readability of the
  published trees.
- Physical GC-log/data retirement followed by reopening; stale generation and
  recreated-storage rejection; provisional and late-committing transaction cuts.
- A public test with **8,200 distinct persistent roots**, exceeding the old
  64 KiB root-manifest limit, followed by successful reopening.
- A public mixed-chunk fixture with **20,000 nodes**, retaining one in a sealed
  middle chunk. It verifies actual movement, unchanged identity/version, owned
  host aliases, source reclamation, reopening, and another collection.
- The same fixture with failure after an unpublished copy write and immediately
  after a durable relocation decision but before directory installation. Both
  reject transactions while recovery is needed, then preserve the reference's
  value and equality after retry and reopening.

## Remaining work toward the complete design

1. **Whole-system memory/work bounds.** Initial Store root-handle enumeration,
   storage snapshot/recovery, source frontier maps, and MVCC admission/rebase are
   outside the slice bound. Runtime object directories and final application
   winner vectors remain resident. Relocation recovery retains a map per
   object/version. External spilling bounds the application candidate buffer,
   but the final winner vector, classification/root state, application stream
   lists, legacy pending transactions, and undo/DGC1 paths still grow. Directory
   interfaces provide foundations for further paging; reopening is not fully bounded.
2. **Relocation dependency compaction.** Raw copy-stream chunks and relocation
   decision history are retained conservatively. Even a logically dead copy
   can remain a recovery dependency until a durable replacement directory or
   decision checkpoint covers its origin. Reclaiming it solely from current
   liveness would break recovery. Long-term disk use is therefore not bounded
   by this first cleaner.
3. **General storage cleaning.** Giant records, repeated cleaning of copy
   destinations, shared metadata segments, application-log retirement, and
   reserve/backpressure management need the remaining lifecycle protocols.
4. **Online collection.** Allowing mutators between slices needs publication
   barriers, consistent cuts, version retention, and dynamic pin admission.
5. **Measurement.** Synthetic address-range and functional tests do not establish
   terabyte-scale performance, total peak RSS, SSD write amplification, or DAX
   hardware crash guarantees. Measure those before making deployment claims.

The implementation advances the quiescent milestones and preserves the old
collector as a compatibility/oracle path. The remaining items above are not
claimed complete by the successful model or Rust test results.
