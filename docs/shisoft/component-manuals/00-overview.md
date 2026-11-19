# Transactional Wasmtime: Component Interface Manual

This manual describes the component interfaces of the transactional,
persistent WebAssembly runtime in this fork of Wasmtime. It is written for two
readers: someone who wants to build, configure or extend a component, and the
thesis, which cites the interfaces and their guarantees.

Sections 1–5 describe the code at commit `51100ce5e6` (2026-11-18), the tested
base of the thesis freeze. Section 0.5 lists the changes landing before the
freeze tag and the sections they affect; each such passage is marked
**changing**. Paths are relative to the repository root unless they start with
a crate name. A `path:line` reference points into `51100ce5e6`.

Correction of 2026-11-19 (interface audit A1, after the component-interface
consolidation A2–A8): statements that had become false were corrected to the
code at that point; corrected passages cite files without line numbers. The full
rewrite to the consolidated interfaces follows later (audit B8).

## 0.1 Component map

The runtime is assembled from six component families, plus the in-place version
store, which the logging scheme selects. Each has one interface and several
implementations. All are chosen at build time: one Cargo feature
per family selects the implementation, and the runtime refuses at
initialization to substitute a different one
(`crates/wasmtime/src/runtime/transaction/components.rs`,
`TransactionBuildComponents::validate`).

| Family | Interface | Implementations | Selected by | Section |
| --- | --- | --- | --- | --- |
| Concurrency control | `TransactionConcurrencyControl` trait (`transaction/concurrency/mod.rs`) | lock-based, no-wait, optimistic validation, strict 2PL, timestamp ordering, wait-die, wound-wait | exactly one `transaction-cc-*` feature (default `transaction-cc-lockbased`) | 1 |
| Visibility | `TransactionVisibility` (`transaction/visibility.rs`) | single-version, MVCC | `transaction-mvcc` | 1 |
| Durability logging | `LoggingScheme` trait (+ `CommitSequence` in `vm/libcalls.rs`) and `SelectedLoggingScheme` alias; public identity `TransactionLoggingScheme` | `ZeroLogging` (out-of-place versions), `UndoLogging`, `RedoLogging` (in-place homes) | `transaction-logging-undo`, `transaction-logging-redo`; neither means Zero | 2 |
| In-place version store | `VersionStore` facts and `SelectedVersionStore` alias (`transaction/version_store.rs`); the data structure is `HomeVersionStore` (`transaction/home_versions.rs`) | `NoVersionStore` (Zero), `PreImageStore` (Undo), `DelayedInstallStore` (Redo) | the logging scheme (`LoggingScheme::VersionStore`) | 2, 3 (not yet described in detail) |
| Persistent GC | `PersistentCollector` + `CollectorTrace` traits, selected per store from the `TransactionPersistentCollector` enum via `dispatch_collector!`; `Store::transaction_persistent_gc` | Reference, RetainedGraph (default), ParallelSnapshot | `transaction-gc-reference`, `-retained`, `-parallel` (the build compiles a set; each store binds one) | 3 |
| Storage backend and addressing | `DurableMappedBytes` → block-region backend → durable log; `TransactionAddressingMode` | volatile, file-backed, DAX PMEM (fsdax), Optane, CXL; object table or persistent offsets | `TransactionStorageConfig` at run time; `transaction-storage-optane`, `-cxl`, `transaction-address-offset` at build time | 4 |
| Guest interface | Wasm extensions (`tfunc`, `tglobal`, `pglobal`, `tmemory`, `tstruct`/`tarray`/`tref`, `tfail`), the `twasm_intrinsics` ABI, the host `Store` API | Rust SDK + `twasm-rust` rewriter; Kotlin SDK + `twasm-kotlin` | the guest's toolchain | 5 |

The interfaces are deliberately narrow. A policy, scheme or collector sees only
granule identities, versions, and the persistence primitives of the storage
layer. No component reaches into another's state. The rules that combine two
components live in one matrix, `transaction/components/compatibility.rs`
(0.3); the few that need the module or the engine stay at the storage setup
boundary and are listed there.

## 0.2 Selecting a build

A build is one point in the product of the families. Cargo features fix it:

```sh
# Default: lock-based CC, single-version, Zero logging, RetainedGraph GC,
# object-table addressing.
cargo build -p wasmtime

# MVCC with optimistic validation
cargo build -p wasmtime --no-default-features \
  --features "<default features>,transaction-gc-retained,transaction-cc-optimistic-validation,transaction-mvcc"

# Undo logging (in-place object homes)
cargo build -p wasmtime --features transaction-logging-undo
```

`scripts/transaction-cc-bench.py` holds the canonical default feature list
(`BASE_FEATURES`); `scripts/transaction-component-modules-check.py` builds all
14 concurrency-control × visibility profiles and checks from the compiler's
dependency info that only the selected policy and visibility modules are
linked.

These mechanisms keep a build honest:

- `compile_error!` in `transaction/config.rs` rejects zero or two
  concurrency-control features, and `compile_error!` in
  `transaction/logging/mod.rs` rejects both logging features.
- Const asserts tie each selected type to its public identity and to the
  enum mirrors of its facts (`addressing.rs`, `visibility.rs`,
  `concurrency/mod.rs`, `version_store.rs`).
- `TransactionBuildComponents::validate` rejects a configuration that asks for
  a component the build does not contain, instead of silently substituting
  the compiled one.

## 0.3 Combination rules

Not every point in the product is supported. The rules that combine two
components live in `transaction/components/compatibility.rs`
(`compatibility::validate` when checked storage is configured or opened,
`compatibility::validate_gc` for each persistent GC call). Each component
states only facts about itself; the matrix combines them. Volatile storage
skips the matrix. The rules are part of the design and should be stated with
any result:

| Rule | Reason |
| --- | --- |
| Undo/Redo with MVCC need a version store that serves snapshots: **both accepted (Undo 6a, Redo 6b)** | An MVCC snapshot reads the versions an in-place home does not hold from the version store: Undo's pre-images (older versions), Redo's committed images that are not installed yet, whose installs wait for the snapshot horizon. |
| Undo/Redo require object-table addressing | Direct offsets name physical versions; an in-place home has one location. |
| Undo/Redo require a lock-based policy (not optimistic validation or timestamp ordering) | Single-version: those policies read object bytes without excluding a committer and could observe a home mid-commit. MVCC: the per-object commit order must equal the stamp order (R10), shown only for policies that hold write ownership through publish. Supporting them needs a per-home sequence word or latched reads. |
| Interleaved marking over in-place homes needs a version store that reproduces E | Both Undo and Redo have one, so every collector is admitted with every scheme; the concurrent markers read E through the store. The Reference collector is only the default for Undo/Redo. |
| Offset-moving GC requires offset addressing and the retained collector | `transaction-gc-offset-moving` implies both (Cargo). |
| Native Optane/CXL storage rejects transactional linear memory | Their recovery contract covers object roots only (`reopen.rs`, at setup). DAX linear memory is reachable through the internal tmemory configuration. |

## 0.4 Format identifiers

Durable images carry the identifiers recovery checks before it trusts
anything:

- `REGION_MAGIC` = `TRG5` (`vm/memory/tmemory/durable_log.rs`). TRG5 introduced
  the 8-byte atomic metadata gate; earlier images are rejected.
- The manifest byte records the logging scheme (bits 4–5: Zero 0, Undo 1, Redo
  2) and the collector's recovery format. A store created by one build is
  reopened only by a build with the same scheme.
- Redo record formats are accepted only by Redo builds.

## 0.5 Changes landing before the freeze

Each item is on its own branch, tested on its own, and merged before one final
test matrix. This manual will be updated for each one when it merges.

| Change | Branch | Affects | Interface impact |
| --- | --- | --- | --- |
| Crash-safe live growth of DAX linear memory (five fenced steps; commit point is the first payload block's `chunk_blocks` word; open trusts the header over a longer file) | `research/dax-live-growth-2026-11-18` | 4.2, 4.3 | none; on-disk format unchanged |
| Undo keeps its stream lease when commit cleanup already finished (`take_completed_cleanup`) | `research/undo-lease-hold-2026-11-18` | 2.5 | none (internal runtime query) |
| Object publication fences its log entries before the commit LP (was flush only; on DAX/CXL the commit bit could persist first) | same branch | 2.3 | none |
| Rust allocator chunk hint and SDK transaction depth kept in rewriter-provided `tglobal`s, so an abort rolls them back (fixes MVCC allocation starvation). **Landed.** | `research/rust-alloc-hint-2026-11-18` | 5.2, 5.3, 5.4 | **yes**: four new `twasm_intrinsics` imports, `__twasm_chunk_hint_get/set` and `__twasm_tx_depth_get/set` |
| Mixed-chunk compaction for in-place homes (Undo/Redo), run once after the whole-dead pass under a single attached Store (`PagedPostmark::InPlaceCompact`). **Landed.** | `research/inplace-compaction-2026-11-18` | 3.4, 3.9 | none; new admission rule |

Kept as a design trade-off, not changed: commits that log only images (Rust
linear memory, pure in-place updates) take a fresh stream each, so their whole
log block can be retired once a newer stream commits. Keeping the stream would
need a new durable prefix-trim authority in recovery. The cost is one log
block allocation (about four fences) per such commit; at most two log blocks
per Store are live.

## 0.6 What writing this manual found

The section authors read the code against its documentation. Findings, and
what was done:

| Finding | Status |
| --- | --- |
| Object publication flushed its log entries without a fence before the commit bit (`persist.rs:4413`) | fixed (0.5) |
| SDK `TRANSACTION_DEPTH` lives in ordinary memory and is decremented only by a destructor, which an abort skips | fixed: on wasm32 the depth is a rewriter-provided `tglobal` that rolls back with the transaction (`crates/transaction-sdk/src/alloc.rs`); the static is host-only |
| `LockBased` and `WoundWait` make identical decisions (older wounds younger; younger aborts) | documented; see 1.4 |
| `WouldWait` never blocks: `TransactionState::handle_conflict_action` turns it into an abort of the requester, so wait-die behaves like no-wait apart from the error. Retries get a fresh transaction id, so the classic age-priority guarantee of wait-die and wound-wait does not hold across retries | documented; open design question for the thesis |
| Timestamp ordering never prunes `read_timestamps` / `write_timestamps` (volatile; grows by one entry per granule ever touched) | open: needs a low-watermark of issued-but-unreleased transaction ids |
| Module comment in `region_runtime/log_streams.rs` said every transaction leases a fresh stream | fixed |
| `docs/shisoft/2026-11-10-offset-addressing-integration.md` says interleaved marking is off in offset builds; the code allows it | doc to update |
| The 2026-11-04 GC design note says default builds use exclusive GC; the default schedule interleaves when the collector is incremental | doc to update |
| Ignored real-PMEM tests return early, and pass, when their environment variables are unset | listed in 4.8 with every variable |

Each section ends with its own open questions.

## 0.7 Reading order

- To build and run a transactional guest: 5, then 0.2.
- To add a concurrency-control policy: 1.2, 1.9, then 0.3.
- To reason about crash consistency: 2.3–2.4, 4.2, 3.5.
- To add a storage backend: 4.1, 4.7.

## 0.8 Per-component manuals

- [Concurrency control and visibility](01-concurrency-control-and-visibility.md)
- [Durability logging schemes and publication](02-logging-and-publication.md)
- [Persistent garbage collection and collectors](03-persistent-gc.md)
- [Storage backends, region layout and addressing](04-storage-and-addressing.md)
- [Guest interface: Wasm extensions, SDKs, rewriters, host API](05-guest-interface.md)
