# Transactional Wasmtime: Component Interface Manual

This manual describes the component interfaces of the transactional,
persistent WebAssembly runtime in this fork of Wasmtime. It is written for two
readers: someone who wants to build, configure or extend a component, and the
thesis, which cites the interfaces and their guarantees.

The manuals describe the main line `research/interface-consolidation-2026-11-19`
at `63e339de08` (2026-11-25), after the interface reduction of 2026-11-24/25
(0.8). The documentation pass that closed the reduction rechecked every
manual's names, counts and file references against `5460f25b17`, and
rechecked in detail the sections the reduction changed (merged at
`c54d9cffdf`). Two code changes followed: the concurrency-control trait
route (`67b9ffab83`) and a review fix (`63e339de08`). They touch only the
concurrency-control files and their test imports, two test-only MVCC
readers and one control-registration constructor. M00, M01 and the M04
sections its first line names were brought forward to `63e339de08`, and
the gate counts (0.2) are recounted there. Any other section was last
checked in detail against the commit its manual's first line names. The
freeze review of 2026-11-26 (`fix/fable-qa-2026-11-26`, on `e0a5b0ae86`)
then corrected the passages listed at the end of 0.8.

History. The manuals were written against `9da5ed8d16` (2026-11-20, after
phases A and B of the consolidation,
`docs/shisoft/2026-11-19-interface-audit.md`) and brought forward by each
merged branch in the sections it changed: the cfg and component-generic
work of 2026-11-21 (`db8a3000ff`, `0792512e5a`, `e251616af5`), the dispatch
audit (0.1.2), the addressing re-homing, the review pass
(`refactor/review-pass-2026-11-22`), the reference word and never-type
rounds of 2026-11-22, and the dispatch-leftovers round of 2026-11-23
(`docs/shisoft/2026-11-23-dispatch-leftovers.md`). The review pass kept only
changes that left the Zero machine code of the compared binaries unchanged;
the reviewed changes that moved Zero code between codegen units stayed on
`experiment/review-pass-<step>-2026-11-22` branches. The reduction accepted
code-layout shifts (0.8) and so applied most of them: removing
`ConcurrencyControl::release_transaction_result` (`-F5b-`), the facade's
test-only trait impl (`-F4-`), the dead `dyn Any` path of
`NoCommitStaging::publish_relocated` (`-F8-`), the uncalled and test-only
storage members (`-12-`, `-14-`) and the typed offset reader slot (the
dispatch-leftovers measurement). `HomeStoreVisibility<K>` (`-F9-`) stays
unapplied, and `-F14-` is moot (`UnavailablePmem` is now `!`).

The manuals cite files and item names rather than line numbers. Paths are
relative to `crates/wasmtime/src/runtime/` unless they start with a crate
or a top-level directory; `transaction/` is the runtime's transaction module.

## 0.1 Component map

Each component is one trait (or a trait with sub-traits) with a set of
implementations. One implementation per component is compiled into a build and
named by a `Selected*` type alias; calls go through that alias, so dispatch is
static. The run-time choices (the storage medium, a checked store's collector)
and the remaining trait objects are listed in 0.1.2. Each trait states an identity constant `KIND`, mirrored by a public or
crate-public enum, and the facts other components may read (0.3).
`TransactionBuildComponents::compiled()` (`transaction/components.rs`) reports
the compiled identities, and `TransactionBuildComponents::validate` refuses a
configuration that asks for a component the build does not contain.

| Component | Trait(s) | `KIND` enum | Selected alias | Implementations | Chosen by | Manual |
| --- | --- | --- | --- | --- | --- | --- |
| Concurrency control | `ConcurrencyControl` (`transaction/concurrency/mod.rs`) | `TransactionConcurrencyPolicy` (public) | `SelectedConcurrencyControl` | `LockBased` (default), `NoWaitAbort`, `StrictTwoPhaseLocking`, `WoundWait`, `WaitDie`, `OptimisticValidation`, `TimestampOrdering` | exactly one `transaction-cc-*` feature | 1 |
| Visibility | `Visibility` (`transaction/visibility.rs`) | `TransactionVisibilityMode` (public) | `SelectedVisibility` | `SingleVersionVisibility`, `MvccVisibility` | `transaction-mvcc` | 1 |
| Logging scheme | `LoggingScheme` (`transaction/logging/mod.rs`); commit hooks `CommitSequence` (single-version) and `MvccCommitSequence` (MVCC) in `vm/libcalls/` | `TransactionLoggingScheme` (public) | `SelectedLoggingScheme` | `ZeroLogging` (default), `UndoLogging`, `RedoLogging` | `transaction-logging-undo` / `-redo`; neither is Zero | 2 |
| Version store | `VersionStore` (`transaction/version_store.rs`); data structure `HomeVersionStore` (`transaction/home_versions.rs`) | `VersionStoreKind` (crate) | `SelectedVersionStore` | `NoVersionStore` (Zero), `PreImageStore` (Undo), `DelayedInstallStore` (Redo) | the logging scheme (`LoggingScheme::VersionStore`) | 6 |
| Persistent collector | `PersistentCollector` (`transaction/collector.rs`; its members `advance_trace` and `quiesce_for_relocation` are the tracing side) | `TransactionPersistentCollector` (public) | none: each checked store binds one, dispatched by `dispatch_collector!` | `Reference`, `RetainedGraph` (default), `ParallelSnapshot` | `transaction-gc-reference` / `-retained` / `-parallel` compile a set; the store's config picks one | 3 |
| Addressing | `Addressing` + `ReferenceAddressing`, `ExternAddressing`, `MutatorAddressing`, `ObjectAccessAddressing` (selected mode only), `HomeAddressing`, `MvccExternAddressing` (`transaction/addressing.rs`, `addressing/mvcc.rs`); provided types `Addressing::Commit` (`CommitStaging`, `MvccCommitStaging`; `addressing/commit_staging.rs`), `Addressing::Recovery` (`RecoveryStaging`; `addressing/recovery_staging.rs`), `Addressing::Gc` (`GcRecordFormat`), `Addressing::MovingEpoch`; checklist `CompleteAddressing` | `TransactionAddressingMode` (public) | `SelectedAddressing` | `ObjectTableAddressing` (default), `PersistentOffset` | `transaction-address-offset` | 4 |
| Storage backend | `DurableMappedBytes` (`vm/memory/tmemory/block_region.rs`) under the block-region backend; the log calls its backend through `TxDurableLogBackend` (`transaction/persist.rs`, a trait object, 0.1.2) | `TransactionStorageConfig` (public, run time) | none (chosen at run time) | volatile, file-backed, DAX PMEM (fsdax), Optane, CXL | `TransactionStorageConfig`; `transaction-storage-optane` / `-cxl` compile the native media | 4 |
| Guest interface | Wasm extensions, the `twasm_intrinsics` ABI, the host `Store` API | – | – | Rust SDK + `twasm-rust`; Kotlin SDK + `twasm-kotlin` | the guest toolchain | 5 |

Two runtime options sit beside the build choices: the collector of a checked
store, and the GC call's `TransactionPersistentGcConfig` (`interleave_transactions`,
`reclamation`). The matrix (0.3) checks them too.

### 0.1.1 The component bundle of the transaction state

The per-Store transaction state is generic over one bundle of components,
`TransactionStateG<K: TransactionComponents>`
(`transaction/components/bundle.rs`, `transaction/state.rs`):

```rust
pub(crate) trait TransactionComponents: 'static + Sized + Send + Sync + Default + Debug {
    type Addressing: Addressing<Components = Self> + MutatorAddressing;
    type Visibility: Visibility;
    type ConcurrencyControl: ConcurrencyControl + Default + Debug;
}
pub(crate) struct BuildComponents<A>(PhantomData<fn() -> A>); // A + the build's other Selected*
pub(crate) type SelectedComponents = BuildComponents<SelectedAddressing>;
pub(crate) type TransactionState = TransactionStateG<SelectedComponents>;
```

| State part | Type in `TransactionStateG<K>` | Component |
| --- | --- | --- |
| mutator, mode extension | `<K::Addressing as Addressing>::{Mutator, StateExt}` | addressing (M04 4.5) |
| visibility runtime, active snapshot | `K::Visibility`, `<K::Visibility as Visibility>::Snapshot` | visibility (M01 1.5) |
| per-variant visibility state | `VisibilityStateOf<K>` = `<K::Visibility as Visibility>::State<K::Addressing>`: `MvccState<A>` (terminal commit in flight) or zero-sized `SingleVersionState` | visibility |
| the table mutator's read back-off | `ReadBackoffOf<K>` = `<K::Visibility as Visibility>::ReadBackoff`: `bool` or zero-sized `NoReadBackoff` (MVCC) | visibility |
| local lock domain | `ConcurrencyControlStateG<K::ConcurrencyControl>` | concurrency control (M01 1.2) |
| suspended workspaces | `TransactionWorkspace<K>` (the same visibility parts) | – |

Each addressing mode names the bundle its hooks run in
(`Addressing::Components`, `BuildComponents<Self>`), and the bundle names
the mode back, so every addressing hook takes
`TransactionStateG<Self::Components>` and state code generic over `K` passes
itself to `K::Addressing`'s hooks (`state/mutator.rs`). The mode's provided
staging types (`Addressing::Commit`, `Addressing::Recovery`) name the mode
back the same way (`type Addressing`), and their hooks take
`TransactionStateG<<Self::Addressing as Addressing>::Components>`. The bundle bounds
its mode by `MutatorAddressing`, the one hook sub-trait that generic state
code calls; a bound on an associated type is implied wherever the trait is,
so that code needs no `where` clause. The bundle is a type,
never a value: dispatch stays static, and the selected bundle's state has the
layout of the selected components only (a variant's state is zero-sized where
the variant is not selected, const-asserted in `visibility.rs`).

Where the generics stop. Code generic over the state (`Default`, the mutator
boundary, `object_id_for_volatile_handle`) reads `K::…`. The state's own
methods (`impl TransactionState`), the logging-scheme and version-store
hooks, the libcall entry points (`vm/libcalls.rs`) and `Store` use the
concrete `TransactionState` and the `Selected*` aliases: each runs one build's
paths, and making them generic would move their code generation without
making any choice selectable. The logging scheme is not in the bundle: no
code generic over the state reads it; the state, the commit drivers and
recovery name `SelectedLoggingScheme`, and its hooks take `TransactionState`.

### 0.1.2 Dispatch

How each component's calls are bound. *Static*: a direct call to code the
build chose, or a `match` on a closed enum followed by direct calls.
*Dynamic*: a vtable call through a trait object. The transaction layer stores
and calls no function pointer (the libcall table is upstream's; the
`const _: fn() = ...` items are compile-time checks). Counts are per Zero
transaction on the `offset-read-cost` harness (file-backed storage); see the
measurement notes below the table.

| Component / trait | Dispatch | Chosen by | Why | Cost on a Zero transaction |
| --- | --- | --- | --- | --- |
| Concurrency control, visibility, logging scheme and commit hooks, version store, addressing | static: `Selected*` aliases and the bundle `TransactionComponents` (0.1.1) | cargo features | one implementation per build | none |
| Persistent collector `PersistentCollector` | static: `dispatch_collector!` matches the store's collector over the compiled set | features compile the set; the checked store's config picks one | playground option per store | none |
| Media policy `PersistentStorageBackend`, flush kind `PersistFlushKind` | static: enum `match` | `TransactionStorageConfig` (run time) | closed set of media | none |
| Mapped bytes, block region, log storage (`DurableMappedBytes`, `BlockRegionBackend`, `DurableRegionStorage`) | static: `DurableRegionLog<R>` is generic, `DaxPmemBlockRegion` holds a `DaxPmemMapping` | the log backend | – | none |
| Log backend `TxDurableLogBackend` (`TxDurableLog::storage: Box<dyn …>`; the sink's `publication_backend` returns `&mut dyn`) | **dynamic** | `TransactionStorageConfig` per Store (run time): `InMemoryTxDurableLog`, `DurableRegionLog<FileBackedMemoryBlockRegion>`, `DurableRegionLog<DaxPmemBlockRegion>` (Optane, CXL), `MultiRegionDurableLogBackend<_>` (retained cohorts, region sets); recording backends in tests | the medium is a playground option, and a type parameter would make `TransactionState` and `Store` generic over it; a closed enum was measured and rejected (below) | backend method entries (gdb; an upper bound on its vtable calls): 66 per offset write commit, 43 per table write commit, 3 per offset read-only transaction, 0 per table read-only transaction; none per read |
| Mapped region reads `MappedRegionSource` (`Arc<dyn>`, `&dyn`; slice callbacks `&mut dyn FnMut`) | dynamic | `FileBackedMapping` (file and DAX), `CompositeMappedRegionSource` (region sets), `RecordBytesSource` (retained views); 20 test sources (2026-11-25) | the byte seam shared by recovery, GC and the object heap. The source is chosen per record at run time (one mapping, a region set's composite, a retained view), so a static form is a closed enum over the sources, the shape measured and rejected for the log backend (below); a generic or a `Selected*` alias has no build choice to name. Not done: devirtualizing the per-read identity check (probe, 2026-11-23) saves at most 14 instructions per table read (0.2%) and none on offset (`docs/shisoft/2026-11-23-dispatch-leftovers.md`) | per warm read: 2 calls (offset: two coordination-key checks), 7 plus one callback (table: six key checks and `with_mapped_slice`); 8 per read-only transaction |
| Callbacks passed as `&mut dyn FnMut`: `HomeAddressing::validate_home_frame`'s `read` (called from `overwrite_object_home_in_region`, `persist.rs`); the log backend's retain callbacks (`retire_mixed_object_chunk_step`, `retire_gc_history_step`, `retire_dead_object_chunks_step`) and `with_recovered_region_snapshot`'s `f` | dynamic (the callee calls the closure through its vtable) | the caller's closure | one signature per hook, object-safe on the `TxDurableLogBackend` trait object | none on a Zero transaction: `validate_home_frame` runs once per in-place home overwrite, so Undo/Redo only (the object table's default ignores `read`; offsets read the frame); the retain callbacks run in GC post-mark maintenance and the mixed-chunk cleaner, the snapshot callback in recovery and GC setup (cold) |
| Offset reader cache `TxDurableLog::direct_user_reader` | static: `Mutex<Option<DirectUserAddressSpace>>` | one type, `DirectUserAddressSpace` (compiled in every build) | typed since 2026-11-24; it was a `dyn Any` slot (`ErasedReaderCache`) downcast per direct-mutator segment. The 2026-11-23 measurement of a typed slot (with a padding word that kept the layout) found +1.5% instructions per warm offset read and Selene offset `array_scalar` +4.3% (A/A within 1.8%; `experiment/dispatch-reader-slot-2026-11-23`); code-layout shifts are now accepted, and this slot has no padding word | none |
| Transactional linear memory `TMemoryBackendStorage` (`Box<dyn>` in `TMemory`), `LinearRegionBackend` (region sets) | dynamic | `TransactionConfig::tmemory_backend` (run time): volatile, file-backed, DAX | per tmemory access, only in modules with transactional linear memory (native PMEM rejects it); the A/B harness has no tmemory case, so a change could not be measured | none for object, global and table workloads |
| Persistent GC policy `TransactionPersistentGc` (its MVCC argument is the concrete `MvccGcMetadata`, `Option<&MvccGcMetadata>`) | dynamic | one production policy (`CurrentStatePersistentGc`); tests install a recording policy | test seam | per `Store::transaction_gc` call (one virtual call); the durable cycle's operation ignores the policy, and its admission only selects it (and, under MVCC, calls `mvcc_mode` once) |
| `HomeVersionStore` parts `HomeIo`, `SnapshotPinSource` (the store's pins are the concrete `Arc<PinSet>`, called statically; the snapshot source sits inside it) | dynamic | one production implementation each; tests inject fakes | test seam | none: Zero has no version store (`RegionHomeVersions::for_selected_scheme` is `None`); per home access under Undo/Redo |
| Recovery indexes `RecoveryLogIndex`, `RecoveryWinnerIndex` (`#[cfg(test)]`); block-metadata view `BlockRegionBackendView` | dynamic | recovery, validation, control initialization | cold paths | none |
| Test hooks (MVCC commit fault observer, protection observation), benchmark worker closures | dynamic | tests, `benchmark/runner.rs` | – | none in a non-test build |
| Upstream: `&mut dyn VMStore` (every libcall; `store_opaque_mut()` is a vtable call), `dyn GcHeap`, the builtin libcall table (Wasm to host), `ResourceLimiter`, error vtables | dynamic | upstream Wasmtime | not the component layer's | the largest share of the hot path's indirect calls (below) |

**Indirect call sites on the Zero hot path** (CGU=1 release of the harness at
`0792512e5a`, functions reachable within three direct or GOT calls of the 21
Zero begin/read/write/commit libcalls, sites attributed by line table; a
measurement of that commit, not repeated after the reduction: the
`ErasedReaderCache` column is the reader slot typed since 2026-11-24):

| Build | Sites | std/alloc drop glue | upstream `VMStore` | upstream `GcHeap` | `TxDurableLogBackend` | `MappedRegionSource` | `TMemoryBackendStorage` | error-path drops, closures | `ErasedReaderCache` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Zero offset | 529 | 214 | 211 | 35 | 20 | 18 | 17 | 13 | 1 |
| Zero table | 472 | 196 | 209 | 22 | 16 | 6 | 17 | 6 | 0 |

**The log backend as a closed enum (measured, not adopted).** Commit
`ebc09dc134` (branch `experiment/dispatch-enum-2026-11-21`) replaced the box
with `TxDurableLogStorage`, an enum of boxed backends with a trait-object
variant in test builds, and gave the sink a concrete `PublicationTarget`;
behaviour, formats and the feature-gate count were unchanged, and the lib
suites, the 14 integration builds and the Zero `.cwasm` files matched. It
removed the backend's vtable calls from the hot path (sites 20 to 1 offset,
16 to 0 table) but each `match` over five variants compiles to a jump table,
so retired indirect branches per transaction did not drop (Genoa
`ex_ret_ind_brch_instr`: offset read-only 432.3 to 429.3, table read-only
323.4 to 323.4, offset write 13950 to 13959, table write 1304.5 to 1322.3).
Selene A/B, work against base (pooled 3 × 6 rounds; read-only medians of
3 × 20 rounds):

| Zero case | release (CGU 16) | CGU = 1 |
| --- | --- | --- |
| offset scalar_cast / array_scalar / alias / round_robin / scalar_precast | +6.1 / +4.8 / +3.6 / +3.2 / +3.1% | −2.4 / −1.4 / −1.7 / −2.1 / −0.6% |
| offset own_write / read-only | +2.1 / −1.7% | +0.2 / −2.8% |
| offset+MVCC, every case | −6.5 … −0.6%, read-only +2.5% | −2.8 … +0.9% |
| table scalar_cast / own_write / read-only | +1.3 / +1.5 / −2.4% | +2.6 / +4.9 / +1.3% |

The release build is slower beyond the 3% bound on five offset read cases
that make no backend call: the change moved codegen-unit boundaries, and 33
of 253 read-path functions (selected by name) changed machine code with
unchanged source.
Under CGU = 1 the table write commit, which makes 43 backend calls, is 4.9%
slower. Neither build stays within the bound on every Zero case, so `TxDurableLog`
keeps `Box<dyn TxDurableLogBackend>`: the box costs at most 66 indirect calls
per commit and none per read, the enum trades those calls for jump tables
rather than removing indirect branches, and it costs code layout the A/B can
see. Evidence: Genoa
`~/.cache/wasmtime-dispatch-g2-20261121/evidence`, Selene
`/mnt/nvme-scratch/shisoft/dispatch-g2/evidence`.

## 0.2 Selecting a build, and the cfg policy

```sh
# Default: lock-based CC, single-version, Zero logging, RetainedGraph GC,
# object-table addressing.
cargo build -p wasmtime

# MVCC with optimistic validation (exactly one CC feature: drop the default)
cargo build -p wasmtime --no-default-features \
  --features "<default features without transaction-cc-lockbased>,transaction-cc-optimistic-validation,transaction-mvcc"

# Undo logging (in-place object homes), with MVCC
cargo build -p wasmtime --features transaction-logging-undo,transaction-mvcc
```

`scripts/transaction-cc-bench.py` holds the default feature list
(`BASE_FEATURES`); `scripts/transaction-component-modules-check.py` builds the
concurrency-control × visibility profiles and checks that only the selected
modules are linked. The root crate's integration tests (`tests/transaction_*.rs`)
pick a policy the same way; `scripts/transaction-root-integration-rows.py
--cc <policy> [--rows ...] [--run --output-dir DIR]` prints or runs them
(M01 1.4, Selection).

**What keeps a build honest.**

- The build script (`crates/wasmtime/build.rs`,
  `check_transaction_component_selection`) rejects zero or two
  concurrency-control features and both logging features.
- Each cfg-selected `Selected*` alias (addressing, visibility, logging
  scheme, concurrency control, the Optane and CXL policies, the offsets'
  GC record format and moving epoch) is defined by one `cfg_select!`
  (stable since Rust 1.95; the workspace pins Rust 1.100 in
  `rust-toolchain.toml` and `rust-version`), one arm
  per implementation, first match wins. Where no implementation is a valid
  build the last arm is `compile_error!` (concurrency control); where two
  are invalid and the pair list is short the first arm is (logging).
  `build.rs` stays the check for two concurrency-control features.
- Const asserts tie each selected type to its `KIND` and to the enum mirrors
  of its facts (`concurrency/mod.rs`, `visibility.rs`, `addressing.rs`,
  `version_store.rs`), and pin each derived constant to the feature
  expression it replaced.
- The addressing checklist `CompleteAddressing` (`addressing.rs`, M04 4.5)
  is asserted for every compiled mode, and with `ObjectAccessAddressing` for
  the selected one. `#[diagnostic::on_unimplemented]` on it, on
  `ObjectAccessAddressing` and on `CommitDriver` turns a missing impl into
  an error that names the file to implement it in and the manual's
  checklist.
- `TransactionBuildComponents::validate` refuses a substitution at run time.

**cfg policy.** A component feature should appear only in the arm of a
`Selected*` alias's `cfg_select!`, an `AVAILABLE` constant, the `mod` declaration of a mode-private
module, or a const-assert pin; shared code reads trait constants and calls
hooks. Implementation-only code lives in a module declared once for its
builds (for example `vm/libcalls/mvcc_commit.rs`, `state/mvcc_commit.rs`,
`addressing/offset.rs`, `persist/gc_control/moving.rs`,
`state/control_capture/moving.rs`, `object_heap/direct_move.rs`,
`storage/optane.rs`),
reached through the component's trait (`CommitDriver`,
`Visibility::State`, `ObjectAccessAddressing`,
`Addressing::MovingEpoch`). A trait whose bodies need the selected state's
own paths is implemented only for the selected type, in that mode's module
(`CommitDriver`, `ObjectAccessAddressing`). Where both arms type-check in
every build, shared code branches on a fact (`MULTIVERSION`,
`READ_WITNESSES`, `GC_CHAIN_MEMBERS`, `GC_MOVING_EPOCH`, `SELECTED_IS_OFFSET`)
instead of a cfg pair. A variant-only enum arm carries an associated type
that has no value where the variant is not compiled in (the moving control
records: `ControlPayload::Moving(MovingControl)`, `NoMovingControl` an empty
enum), and variant-only state is an associated type that is zero-sized there
(`CaptureMoves`: `NoCaptureMoves`; `Visibility::State`: `SingleVersionState`;
`Visibility::ReadBackoff`: `NoReadBackoff`), so the Zero layout and the
accepted records do not change. A variant that is not compiled in and is
never a value is the never type `!`: `Addressing::MovingEpoch` of a mode or
build without a moving epoch, and `SelectedOptane` / `SelectedCxl` when the
medium's feature is off (`impl GcMovingEpoch for !`, `impl PmemPolicy for
!`). The moving control records stay the empty enum `NoMovingControl`:
their values pass through shared codec arms, where rustc reports a use of a
`!` expression as unreachable code (M04 4.5). A test function keeps its gate, so the test inventory
of every build is unchanged.

**Gate counts.** A gate is a line matching `feature *= *"transaction-` in a
`.rs` file under `crates/`. From the repository root:

```sh
# total
grep -rcE 'feature *= *"transaction-' crates --include='*.rs' \
  | awk -F: '{s+=$2} END {print s}'
# non-test: the same, without test files (tests.rs, *_tests.rs, *_tests/, tests/, test_support.rs)
grep -rcE 'feature *= *"transaction-' crates --include='*.rs' \
  | grep -vE '(^|/)tests\.rs:|_tests\.rs:|_tests/|/tests/|test_support\.rs:' \
  | awk -F: '{s+=$2} END {print s}'
```

Totals on 2026-11-25 at `63e339de08`: **1237, non-test 827**. The
interface reduction took them from 1279 and 869 (`76770f8815`, the plan's
base) to 1239 and 829 at `5460f25b17`, and the trait route
(`67b9ffab83`) to 1237 and 827 (0.8). Earlier: 1278 and 869 after
`refactor/ref-word-2026-11-22`, 1290 and 873 after
`refactor/review-pass-2026-11-22`, 1294 and 877 at `e251616af5`, 1309 and
892 at `refactor/components-generic-2026-11-21`, 1327 and 910 at
`db8a3000ff`, 1421 and 1003 at `468c6a2490`. Per group, the non-test
command with the group's feature prefix in the pattern (for example
`'feature *= *"transaction-mvcc'`); a line naming two groups counts in both:

| Feature group (pattern prefix) | Non-test gates at `76770f8815` / `5460f25b17` / `63e339de08` | What remains |
| --- | --- | --- |
| logging (`transaction-logging-`) | 35 / 35 / 35 | selection (3), const-assert pins in `version_store.rs`, `components/derived.rs` and `gc_step.rs` (17), test-module and test-helper declarations in shared files (15; M02 2.2) |
| concurrency control (`transaction-cc-`) | 55 / 55 / 53 | selection, `compile_error!`, pins, inline tests of shared files; `67b9ffab83` removed the transaction module's test-only trait import, gated to two policies (−2; the policy test files import the trait themselves, M01 1.9.1) |
| `transaction-mvcc` | 233 / 226 / 226 | the MVCC-only snapshot variants (`GlobalSnapshot`, `TableElementSnapshot`) and their match arms in `state.rs` and `vm/libcalls.rs` (kept: a variant arm can change discriminants and niches in hot code), MVCC-only functions and test helpers, `region_runtime.rs`, `benchmark/storage.rs`, `state/direct_refs.rs`; the per-transaction MVCC state is `Visibility::State` (0.1.1) |
| `transaction-address-offset` | 260 / 262 / 262 | offset-only state in `persist.rs` (owned by the shared-attach work), `vm/table.rs`, `state.rs`, `block_region.rs`, `mvcc/coordinator.rs` (M04 4.9). The two added gates gate the read-cost snapshot supplement on MVCC and offset (0.8) |
| `transaction-gc-offset-moving` | 190 / 188 / 188 | moving GC state machines in recovery (`semantic.rs`, `validation.rs`, `relocations.rs`), `control_retirement.rs`, `metadata.rs`, `state.rs` |
| collector (`transaction-gc-(reference\|retained\|parallel)`; until 2026-11-24 also `batching`) | 77 / 46 / 46 | `AVAILABLE` and the per-collector overrides in `collector.rs`, the algorithms' `mod` lines and `TraceStep` variants in `state.rs`, the golden generator's rows, `direct_gc.rs`, `durable_gc/paged.rs` |
| storage (`transaction-storage-`) | 12 / 12 / 12 | `mod` lines, the `PmemPolicy` aliases, the flush selection in `block_region.rs` |
| read cost (`transaction-read-`) | 8 / 8 / 8 | the read-cost and read-count measurement hooks (the `read_cost` module and its event macro in `transaction/mod.rs`, `object_heap.rs`, `persist/direct_address.rs`, `read_cost_snapshot.rs`, the re-export in `lib.rs`): kept, they back thesis measurements (0.8) |
| diagnostics (`transaction-diag-`) | 2 / 2 / 2 | the two unchecked-direct diagnostic switches (`transaction/mod.rs`): kept (0.8) |

Variant-only hooks are traits of their own in a module gated once
(`addressing/mvcc.rs`, `logging/mvcc.rs`). One trait member is still gated
on a component feature: `TxDurableLogBackend::prepare_gc_direct_records`
(`transaction-gc-offset-moving`, `persist.rs`), a member of the log
backend's direct-records section and so of its trait object (0.1.2); moving
it would need a second trait object or a provided no-op, and ungating it
would add the member to the vtable of every build without the moving GC.

## 0.3 Combination rules: the compatibility matrix

Every rule that combines two components is in one file,
`transaction/components/compatibility.rs`. Each component states facts about
itself; the matrix combines them; no trait names another component's
variants. Each fact is a trait constant mirrored by a `const fn` on the public
enum, so combinations not compiled into the library are validated too (and
the golden file `components/compatibility_golden.txt` records the decisions of
every recorded build). `validate` (rules 1–3) takes the build's components
only: no rule there combines a collector, so it takes none; the collector's
own contract is `TransactionPersistentCollector::validate`, and rule 5, the
one rule that combines a collector, runs per GC call with rule 4.

| # | Rule | Facts combined | Checked |
| --- | --- | --- | --- |
| 1 | in-place homes under MVCC need a version store that serves snapshots | logging `IN_PLACE_OBJECTS`; version store `SERVES_SNAPSHOTS`; visibility `MULTIVERSION` | `validate`, when checked storage is created or opened |
| 2 | in-place homes need records that may be overwritten in place | logging `IN_PLACE_OBJECTS`; addressing `MUTABLE_HOMES` | `validate` |
| 3 | in-place homes need a home's readers and writers ordered: a single-version read excludes a committer or is validated by the version store; an MVCC commit holds its write set through publish (R10) | logging `IN_PLACE_OBJECTS`; visibility `MULTIVERSION`; CC `READS_EXCLUDE_COMMITTER`, `HOLDS_WRITES_THROUGH_PUBLISH`; version store `VALIDATES_CURRENT_READS` | `validate` |
| 4 | interleaved marking over in-place homes needs a store that reproduces E for the marker | logging `IN_PLACE_OBJECTS`; version store `SERVES_GC_E_VIEW` | `validate_gc`, per GC call (`validate_interleaving`) |
| 5 | non-moving reclamation needs every survivor-moving step to be skippable: a control capture no cycle skips must be able to witness survivors where they lie | logging `GC_CONTROL_CAPTURE`; addressing `GC_WITNESSES_SURVIVORS`, `GC_MOVING_EPOCH`; collector `OFFSET_RELOCATION`; GC config `reclamation` | `validate_gc` (`validate_reclamation`) |
| 6 | (retired with phase 4 of the in-place offset design) a GC call whose collector ends with the offset moving epoch was refused over in-place homes; the epoch is now admitted per call and skipped while the home version store holds anything or an image body of this runtime is live (derived `MOVE_NEEDS_DRAINED_HOMES`, M03 3.4.7) | – | – |
| 7 | (retired with phase 3 of the in-place offset design) in-place homes on offsets were staged by phase; every combination rules 1–5 admit is supported | – | – |

What the rules admit today: Undo and Redo run with single-version or MVCC
visibility (rule 1), with object-table and persistent-offset addressing
(rule 2; on offsets each object keeps one home record and commits overwrite
it in place, design `2026-11-20-inplace-offset-design.md`, phases 1–5, with
the offset moving epoch since phase 4), with every
concurrency-control policy (rule 3: the lock-based policies exclude a committer
from a home read; optimistic validation and timestamp ordering read homes
through the version store's validated read, `VALIDATED_HOME_READS`; every
policy holds its write set through publish, by its write locks or the
certification permit), and with every collector (rule 4; `default_collector` makes
Reference the default for in-place schemes). `NonMoving` reclamation is
admitted for every scheme and addressing (Zero with the object table since item D,
2026-11-20: its control capture witnesses survivors instead of copying them),
except the collectors that run the offset moving epoch (`RetainedGraph`, `ParallelSnapshot`) under
`transaction-gc-offset-moving` (rule 5). Volatile storage skips
the matrix: a volatile log falls back to publications, so no home is
overwritten in place.

Rules kept elsewhere, because they need more than the components:

- storage × module: native PMEM backends reject transactional linear memory,
  and persistent-offset storage rejects `Config::guest_debug` (`transaction/reopen.rs`);
- automatic GC × storage: an automatic schedule needs checked persistent
  storage (`TransactionComponentConfig::validate`);
- Cargo implications: `transaction-logging-undo`/`-redo` enable
  `transaction-gc-reference`; `transaction-gc-offset-moving` enables
  `transaction-address-offset` and `transaction-gc-retained`.

## 0.4 Format identifiers

- `REGION_MAGIC` = `TRG5` (`vm/memory/tmemory/durable_log.rs`); earlier images
  are rejected.
- The manifest byte records the logging scheme (`LoggingScheme::MANIFEST_BITS`,
  bits 4–5: Zero 0, Undo 1, Redo 2) and the collector's recovery format
  (`PersistentCollector::RECOVERY_FORMAT`, from `manifest_code`). A store is
  reopened only by a build with the same scheme and format.
- Redo records are accepted only by Redo builds (`ACCEPTS_REDO_RECORDS`).
- The GC runtime context records the cycle's reclamation mode (byte 255,
  0 = `Compacting`), so a recovered cycle keeps its mode.

## 0.5 Trade-offs and limits a result must state

Each is deliberate, documented at the cited place, and measurable where a
counter is named.

| Limit | Where | Measured by |
| --- | --- | --- |
| Under Redo, a long MVCC snapshot keeps the committed images it pins out of their homes, and their redo chunks (and image-log blocks) in the log, until the snapshot ends and a Store call installs them | M06 6.4 | `installs_deferred_by_snapshot`, `redo_groups_retained` (`HomeStoreCounters`) |
| `NonMoving` reclamation never reclaims a mixed chunk (live and dead records); a later `Compacting` cycle does | M03 3.2.5, 3.4.7 | report `unreclaimed_mixed_chunks`, `unreclaimed_mixed_live_bytes`, `unreclaimed_mixed_dead_bytes` |
| Under in-place compaction, a chunk that holds a committed root record (a persistent global's or table's) is never retired: object-table in-place builds run no control capture that could relocate the record, so about one chunk per persistent global or table stays (`chunk_contains_retained_records`) | M03 3.4.7 | test `persistent_gc_compacts_mixed_chunks_with_in_place_homes` |
| Offset addressing relocates references at a commit only with exactly one attached Store ("direct reference relocation requires exactly one attached Store") | M04 4.9 | test `direct_reference_relocation_requires_one_store_and_excludes_another_guard` |
| An object named only by a native exception payload is not a GC root at quiescent boundaries (both modes): held across `transaction_gc` or persistent GC it may be collected, and a later catch fails on use. Under offsets a catch of a persistent object outside a transaction resolves its record under source admission | M04 4.5, 4.9 item 16 | tests `exception_payload_is_not_a_*_gc_root_and_fails_closed`; `transaction_exception_payload_cost` (ignored) |
| Under MVCC, offset reclamation waits for no snapshot at all (`RECLAIM_NEEDS_QUIESCENCE`: snapshots read superseded records) | M06 6.6 | `steps_deferred` (`MvccGcSnapshotCounters`) |
| In-place compaction under MVCC needs the full barrier (no snapshot, no pending commit): it moves homes the store names and needs the store drained (`GcStep::Quiescent`) | M06 6.6 | `steps_deferred` |
| On offsets with in-place homes the managed offset read caches are off (`IMMUTABLE_VERSION_RECORDS` false) and in-place compaction never runs (`IN_PLACE_COMPACTION`); only the moving epoch relocates homes | 0.3; design 2026-11-20 | – |
| On offsets with in-place homes, GC proofs certify a home's frame, not its payload (`GC_CERTIFIES_PAYLOAD`): reopen validation of a moving seal checks the copies' frames, so a scalar corrupted in place after the seal is admitted; a changed reference is still refused by recovery's walk from the roots. Inherent to mutable homes (the table build has the same property): a payload is protected by the media only, and by the image log while an image is live (risk R8) | M03 3.4.7; M04 4.5; design 2026-11-20, Phase 4 notes | test `moving_offset_gc_recovery_rejects_corrupted_selected_record_and_edge` (`store/transaction_direct_gc/tests.rs`) |
| On offsets with in-place homes, the moving epoch after a completed cycle is skipped, not deferred, while an MVCC snapshot is open or a commit pending, a GC E pin is held, a Redo image is uninstalled, the version store holds a version, or an image body of this runtime is live: the call reports the cycle complete and the next completed cycle tries again. Under a workload whose snapshots never all end, homes never move | M03 3.4.7; design 2026-11-20, Phase 4 notes | `moving_epochs_skipped_*`, `moving_bootstraps_deferred` (`HomeStoreCounters`) |
| After a crash that leaves an image chunk live (a Redo image whose retirement the crash cut, or an image of a commit cut before its commit point), commit-time image-log retirement waits until the first completed GC cycle of the process that reopens: until then each commit keeps its image-log block. That cycle captures the leftover's stream, its control retirement retires the chunk and the kept blocks, and its end clears the reopen flags, so retirement resumes in the same process (since 2026-11-22; before, it waited for the rest of the process). Bounded by the GC schedule, not by the log. Builds that run no control capture (Undo and Redo on the object table) still wait for the rest of the process | M02 2.5, 2.9; M03 3.4.7; design 2026-11-20, Phase 5 notes; logging-retirement model, seal-cut mode | test `in_place_offset_tests::leftover` |
| On offsets under Redo, a control seal waits until every committed image is installed (recovery replays no image logged before the seal's cut); under MVCC an open snapshot older than a commit made during the cycle (that is, a snapshot that stays open across interleaved marking) holds that image, so the cycle completes only after the snapshot ends, and no transaction enters meanwhile (post-mark steps are exclusive) | M03 3.4.7, M06 6.6 | `installs_blocked_by_snapshot`, `uninstalled_entries` |
| Timestamp ordering can starve a writer against readers that keep recording newer read timestamps (no aging; `READS_REFUSE_OLDER_WRITERS`). Accepted as a liveness limit of the policy; on offsets with in-place homes the longer write window makes it visible against tight reader loops, so `in_place_occ_tests::concurrent_readers_never_commit_a_torn_or_uncommitted_home` spaces its readers there | M01 1.11 item 12; design 2026-11-20, Phase 3 notes | conflicts per round |
| A transactional array holds at most 214,748,357 elements (its record must fit every storage's `u32` record length, `MAX_PERSISTENT_OBJECT_RECORD_BYTES`), fewer under a heap with smaller configured limits; a longer guest length traps at the constructor before anything is allocated | M04 4.2 ("Object records") | test `transaction_tarray_constructors_refuse_lengths_the_heap_cannot_hold` |
| Undo/Redo under optimistic validation or timestamp ordering, single-version: every mapped home read is copied and validated (shard read lock, record copy, generation re-check) and no home is borrowed; not optimised | M06 6.4 | `generation_retries` (`HomeStoreCounters`) |
| Installs need a Store's sink: images stay uninstalled after the last snapshot ends until the next Store call (or recovery replays them) | M06 6.4 | `uninstalled_entries` |

## 0.6 Reading order

- To build and run a transactional guest: 5, then 0.2.
- To add a concurrency-control policy: 1.2, 1.9, then 0.3.
- To reason about crash consistency: 2.3–2.4, 4.2, 3.5.
- In-place homes, MVCC and GC together: 2.2, 2.3.6, 6, 3.4.7.
- To add a storage backend: 4.1, 4.7.
- What the interface reduction of 2026-11-24/25 removed and kept: 0.8.

## 0.7 Per-component manuals

- [1. Concurrency control and visibility](01-concurrency-control-and-visibility.md)
- [2. Durability logging schemes and publication](02-logging-and-publication.md)
- [3. Persistent garbage collection and collectors](03-persistent-gc.md)
- [4. Storage backends, region layout and addressing](04-storage-and-addressing.md)
- [5. Guest interface: Wasm extensions, SDKs, rewriters, host API](05-guest-interface.md)
- [6. Version store: in-place homes under MVCC and GC](06-version-store.md)

## 0.8 Interface reduction, 2026-11-24/25

The reduction removed code that no thesis option, measurement or
crash-consistency argument needs, and flattened traits that only grouped
members. Rules (the author's, 2026-11-24): zero abstraction in the Rust
sense (static dispatch and monomorphisation; no new `dyn`, run-time dispatch
or indirection); no performance A/B; correctness is the bar, with the full
matrix run and every test-count change explained; gates never go up. Merges
on the main line: `9f66b87bdb` (misc), `e05496ba36` (storage), `2549d0610a`
(dead code, addressing and misc), `9545462480` (GC), `3037ffd8fe` (second
subtraction pass), `5460f25b17` (concurrency control), `67b9ffab83`
(the concurrency-control trait route, `5ac77f6ca8`, with `16ff02726a`), and
the review fix `63e339de08`, committed on the main line.

**What went.**

- Documented component traits: 72 to 42 (the `TRAITS` list of
  `scripts/interface-reference/build.sh`). The 13 `TxDurableLog*` and 13
  `DurableRegion*` group traits were flattened into `TxDurableLogBackend`
  and `DurableRegionStorage`, with the same members, defaults and
  overrides, in the same source order, their groups kept as `// ----`
  sections (M04 4.1). The emitted vtable layout was not compared.
  `PinSource` became the concrete `Arc<PinSet>` (M06 6.2), `CollectorTrace`
  was folded into `PersistentCollector` (`advance_trace`,
  `quiesce_for_relocation`; M03 3.2.6), `TransactionMvccGcView` became the
  concrete `MvccGcMetadata` (M03 3.2.7), and `MarkMeter` went with the
  batching experiment.
- Members: `TransactionComponents::LoggingScheme` (no reader; 0.1.1),
  `ConcurrencyControl::release_transaction_result` (its one caller calls
  `release_transaction`, the default's own body), the facade's trait impl in
  non-test builds (now `#[cfg(test)]`), the uncalled storage members, and
  the `collector` parameter of `compatibility::validate` (0.3).
- The facade's route to the policy (`67b9ffab83`). The facade called
  `self.policy.<name>(..)`, which for `validate_read`, `validate_write`,
  `refresh_read_version`, `release_transaction` and `owner_for_granule`
  (and timestamp ordering's `commit_transaction_result`) resolved to each
  policy's inherent method of the same name, so production never called
  those trait members. Every facade forward now names the trait,
  `<SelectedConcurrencyControl as ConcurrencyControl>::<member>(&self.policy, ..)`
  (static dispatch), and each policy's inherent body moved into its trait
  impl; the duplicates are gone (M01 1.2). The alternative, gating the
  validation members under `cfg(test)` (lane C's `b590397a9c`), was rejected
  because it takes commit validation out of the interface. The same merge
  made `MvccCoordinator::metadata` and
  `MvccVisibility::extern_bridge_history_is_quiescent` `#[cfg(test)]`
  (`16ff02726a`): only tests call them.
- `63e339de08`, a review fix. Removing the never-read
  `PendingAllocationFloors` (`9c7d0ffa6b`) had also removed four checks
  from `PendingControlRegistration::new`: a publication whose txid, role
  sequence, control serial or attempt nonce is at its maximum is refused
  before any I/O. They are restored as plain `checked_add` checks. The
  facade's `sharing_certification` now calls
  `attach_transaction_timestamps` through the trait like every other
  forward.
- Trait objects: three removed (`PinSource`, `ErasedReaderCache`,
  `TransactionMvccGcView`) and the `dyn Any` path of
  `NoCommitStaging::publish_relocated`; none added.
- Features and experiments: `transaction-gc-batching-experiment` and its
  experiment crate; `RegionSelection::ThreadOwned`, NUMA placement and
  `numa.rs` (a region set appends to its selected region, M04 4.4); the
  stale comparison harnesses (`offset-chain-comparison`, the table-borrowed
  and offset-hoisted runners). Their result documents under `docs/shisoft/`
  stay as records, and the code is at `0a68873009`, the main-line commit
  before these removals. The mark-batching results (`summary.json`,
  `validation.json`, `raw-evidence.tar.gz`, `artifact-sha256.json`) went
  with the experiment's directory and were restored unchanged under
  `docs/shisoft/2026-11-14-parallel-mark-batching-results/`.
- Test-only code moved under `cfg(test)`, among it `Visibility::read_object`,
  four of the six `TransactionPersistentGc` members, the GC mark/sweep
  report types and the test-only storage members and constructors.
- Gates: 1279 to 1237, non-test 869 to 827 (0.2): misc 0, storage −2, dead
  code −5, GC −32, second pass 0, concurrency control −1, trait route
  (`67b9ffab83`) −2, `63e339de08` 0. No merge raised the total. One group
  rose: the second pass gated the read-cost snapshot supplement on MVCC and
  offset (+2 `transaction-address-offset`), because table + MVCC read-cost
  builds did not build. That was true only since `7540e08e95`
  (2026-11-18), which had dropped the offset half of the same gate; the
  second pass restored it.

**What stayed, and why.**

- The axes, each a selectable thesis option: concurrency control (seven
  policies), visibility (single-version, MVCC), logging scheme (Zero, Undo,
  Redo) with its version store, addressing (object table, persistent
  offsets), the collector (three, bound per store) and the storage medium
  (run time). The compatibility matrix (0.3) and its golden file give the
  same answers.
- Storage is still `Box<dyn TxDurableLogBackend>`, a run-time choice per
  Store (`TransactionStorageConfig`). Making it a type parameter would make
  `TransactionState` and `Store` generic over the medium, and the closed
  enum was measured and rejected (0.1.2). The other trait objects of 0.1.2
  are test seams or per-record choices and stay.
- No A/B. The author ruled out a performance A/B for the reduction and
  accepted code-layout shifts: a change that moves Zero code between codegen
  units is acceptable if behaviour, formats and the test inventory are
  unchanged. That is why the reviewed changes the 2026-11-22 review pass had
  measured and not kept are now applied (introduction above). Correctness
  was checked instead: the lib suites, the crate rows and the integration
  grid on Genoa, and the PMEM and CXL rows on Selene, against the base of
  each merge.
- Kept on purpose:
  - the read-cost and read-count features (`transaction-read-cost`,
    `-read-counts`) and the unchecked-direct diagnostic features
    (`transaction-diag-unchecked-direct-admission`, `-authentication`): they
    back thesis measurements;
  - the benchmark profiling tests (`WASMTIME_TX_PROFILE_*`), which produced
    the final-matrix commit-scaling table, the parallel-commit design table
    and the logging-scheme results, and the `WASMTIME_TX_ARENA_BLOCKS`
    benchmark knob;
  - the DGC1 tracer and replay (`DurableGc`, `GcRecovery`), now
    `transaction/durable_gc/oracle.rs` under `cfg(test)`: the test oracle of
    the paged collector;
  - `PagedPostmark::PgcHistory`: handled but never assigned (M03 3.10, item
    1). An open question for the author: dead code, or awaiting a caller.
- Left for the author: whether to add `GcGraph` and `GcPageStore` to the
  reference (44 traits). `TxDurableLogBackend::prepare_gc_direct_records`
  keeps its feature gate (0.2). Considered and not done: a generic `NativeBlockRegion<M>`, storage
  as a type parameter or enum, a static `TransactionPersistentGc`, removing
  the `HomeIo`, `SnapshotPinSource`, `DurableSink` and `MappedRegionSource`
  trait objects, merging the addressing or staging traits, null-object
  moving-GC traits, `HomeStoreVisibility<K>`, and merging
  `MvccLoggingScheme` into `LoggingScheme`. The lane-C commit that gated
  the validation members of `ConcurrencyControl` under `cfg(test)`
  (`b590397a9c`) was not merged: commit validation stays on the trait, and
  the facade now reaches it through the trait (above).

The interface reference was regenerated from `63e339de08` plus the
documentation follow-up of 2026-11-25: 42 traits, 445 members, documented
100%, coverage missing 0.

**Freeze review, 2026-11-26** (`fix/fable-qa-2026-11-26`, on `e0a5b0ae86`).
A review of the code and the manuals before the freeze. It changed:

- `CommitSequence::before_commit_point` is gone (members 445 to 444). The
  hook recorded "commit point attempted" in the scheme's journal before
  `publish_transaction_commit_authority`, whose first steps (staging
  validation, relocation targets, the stream binding and sink) can still
  fail with the commit certainly not durable. After such a failure
  `abort_homes` did nothing: Redo left its pending after-images in the
  region's version store, so every later commit of those objects was
  refused, and Undo left the written homes and its pending pre-images to
  the quarantine. `CommitRollback::finish_on_error` now reads the
  publication's phase instead, which changes only when the durable commit
  operation is entered, and calls `abort_homes` unless the commit point
  was attempted (M02 2.2, 2.3.3, 2.3.5). Tests
  `commit_failing_on_entering_the_commit_point_*`
  (`transaction/in_place_home_tests.rs`).
- A GC report of a build that runs no control capture (Undo and Redo on
  the object table) counted its whole-dead and in-place-compaction steps
  as control preparation (`control_prepare_calls`, `control_prepare_nanos`),
  and `whole_dead_nanos` stayed 0. The steps are now timed under their own
  phase (`advance_paged_gc_cycle`; test
  `persistent_gc_report_times_no_control_capture_that_never_runs`).
- `Visibility::read_object` (`#[cfg(test)]`) has a provided body,
  `read_object_request` with `ObjectRead::Payload`, so a new visibility's
  test build no longer fails without it (M01 1.9.2). The two
  `#[cfg(test)]` hooks of `MutatorAddressing` stay required: a default
  ("no segment", zero hand-offs) would let the safepoint tests of a new
  mode pass without testing it (M04 4.10 step 1).
- Manual and comment corrections: M01 (what a policy may record on
  `WouldWait`, `AbortOther` under wound-wait, the terminal-owner check of
  the waiting policies, the certification authority's quarantine members,
  `begin_prepare`), M02 (`after_commit_lp` can fail after acknowledgement),
  M03 (`InPlaceCompact` in the post-mark listing, `ALL`, `report.slices`),
  M04 (`MUTABLE_HOMES` is true for both modes, the generation is in
  `entry_meta`, log entries and cache lines, the file-backed grow), M06
  (the Undo restore, the install service points).

The interface reference regenerated from this branch: 42 traits, 444
members, documented 100%, coverage missing 0. Gates unchanged (1237, 827).

**DAX write-back ownership, 2026-11-26** (`fix/pmem-flush-ownership-2026-11-26`,
on `fe0da9005e`; review finding N1, found by reading, not reproduced on
hardware). On DAX media the dirty-line set is shared by every thread of a
backing, and `DaxPmemMapping::flush` wrote back only the lines it took from
it. A thread's flush could therefore find its own line already taken by
another thread's flush that had not yet issued its CLWB, write nothing
back, fence and acknowledge. SFENCE orders only the issuing thread's
CLWBs, so a power cut in that window lost an acknowledged write. The
concrete case is Undo and Redo with two stores in one region: store T
overwrites an object home (`overwrite_object_home_in_region`: write,
flush, fence, under the home block's arena lock) in a chunk whose owner W
runs `flush_data_chunk` (no arena lock, whole chunk) between T's store and
T's flush. Recovery does not repair the home: the Undo pre-image belongs to
a committed transaction and the Redo image chunk is retired. The
file-backed flush (`msync` of its whole range, synchronous) is not
affected. No Zero path was found that shares a line between two threads'
flushes without a common lock, but this was not proven for every writer.

The rule now: a DAX flush never relies on a write-back another thread has
not fenced (M04 4.1, write-back ownership). A taken line stays in flight
for its taker until that thread's fence; a flush writes back the dirty
lines of its range and the lines in flight for other threads. It is
enforced in the two places that issue CLWB (`DaxPmemMapping::flush`,
`DaxPmemBlockRegion::flush_for_capture`) and in `PersistEngine::fence`, so
every caller is covered: home writes, log appends and commit markers,
stream links, block-table and control records, GC copies. The alternative,
an unconditional CLWB in the home write and the log append, was not taken:
a home write is not line-aligned, so its unconditional flush would still
take the marks of the neighbouring bytes on its first and last line, which
may be the chunk owner's unflushed tail, and every other flush call site
would need its own argument. No trait member changed
(`DurableMappedBytes::flush` and `fence` keep their signatures; their
documentation states the rule). Gates unchanged (1237). Zero A/B on Selene
against `fe0da9005e`: 12 of 14 cases within 3% (cold transactions +0.2% to
+1.3%); `scalar_precast`, which never flushes, +7.5% on offsets and +6.7%
on offsets + MVCC, from code layout (seven code shapes screened, none under
3%). The author accepted the layout shift on 2026-11-27 (merged at
`3520ff94cd`).

**Wound cleanup, 2026-11-26** (`fix/wound-wait-older-wins-2026-11-26`, on
`fe0da9005e`; review finding N2). Under the two policies that wound
(`WoundWait`, `LockBased`) the older transaction took the lock from a younger
writer and then failed its own read validation, because the victim's abort
advanced the versions of its write set after the wounder had recorded them.
A wounded transaction's cleanup now leaves versions alone
(`TransactionState::bump_aborted_write_granules`); the post-wound refresh of
the wounder's record applies only to a first access
(`refresh_first_read_version_after_wound`). It is safe because writes are
staged until the terminal commit and a terminal commit is never wounded, so a
wounded transaction changed nothing readable (M01 1.4, "Wound cleanup"; 1.11
items 11 and 13). The narrower refresh also closes a lost update of
`LockBased`, the default policy, that the work on N2 found: the refresh
after a wound overwrote the record of a read the wounder had already made,
so a commit that slipped in between the wounder's version sample and its
acquisition went unnoticed and was overwritten (file-backed hot-key
benchmark, 16 workers: "counter value 609 does not equal expected value
612" on `fe0da9005e`; a build with only the bump removed loses more; the
fixed build loses none). No trait member was added, removed or changed in signature:
the rule is the runtime's cleanup, the same for every policy, and no policy
decides it. The doc comment of `ConcurrencyControl::refresh_read_version`
states the narrower call. Tests `tests/cc/wound_cleanup.rs` (five, in every
build); TLA+ model `tests/transaction_gc_tla/wound_cleanup_versions`. Gates
unchanged (1237, 827); the reference stays at 42 traits, 444 members,
documented 100%. Zero A/B on Selene against `fe0da9005e` (the protocol of
`docs/shisoft/2026-11-23-small-correctness-fixes.md`, five runs pooled, A/A
control within 0.5%): 13 of 14 cases within 3% (object table, the default
build: cold transactions +1.5%, scalar read +2.0%; offsets: −1.1% to +1.2%;
MVCC cold transactions −2.6%), and MVCC `array_scalar` +3.4% [+2.6, +4.9].
No read path changed; the three new helpers are kept out of line
(`#[cold]` / `#[inline(never)]`) because without that the default build's
cold transactions cost 5% more. A layout control, the base with a
semantic no-op on the abort path, moved single cases by −4.3% to +3.2% in
the same harness, so shifts of this size are code placement. The author accepted
the `array_scalar` layout shift on 2026-11-27.

**Storage and commit gaps, 2026-11-27** (`fix/gaps-storage-2026-11-27`, on
`744a76a193`; the low-severity storage/commit findings of the review at
`fe0da9005e`). Closed: (1) a generation-exhausted Retired span is skipped
by the first-fit scan in object-table builds too, not an allocation error;
(2) the linear-image retirement retry flushes and fences an already Retired
chunk, as control retirement does; (3) file-backed growth is crash-atomic:
gates durable, then the block count as one atomic header word, and open
takes the header's count over a longer file (before, a cut after the remap
left an image that failed to open); (4) the file-backed
`flush_is_synchronous` is `cfg!(target_os = "linux")`; (5) stream links
are flushed where they are stored and rebuildable forward cells are not
marked dirty, so the dirty-line set returns to empty; (6)
`redo_groups_retained` is coupled to home store resets and never wraps;
(7) the MVCC pre-decision failure arm quarantines instead of rolling back
an acknowledged commit; (8) M04 corrections (recovery identity, mapped
source, file-backed flush path) and compile-time size asserts on the
on-media object headers. Each fix has a regression test that fails on the
base. No trait member was added, removed or changed in signature; four
member doc comments changed (`flush_is_synchronous`,
`flush_orders_writes`, `retire_linear_undo_chunk_generation`,
`store_rebuildable_forward_cell`). Gates 1237 to 1235; the reference stays
at 42 traits, 444 members, documented 100%. Zero machine code changed
(126 / 265 / 136 functions in the offset / MVCC / table harness builds,
mostly the roll-over branch of the appends, the forward-cell store and the
retirement path); Zero A/B on Selene against `744a76a193` (3 × 20 cold,
3 × 6 warm, A/A control within 0.8%): all 14 cases within 3%, worst MVCC
cold transactions +2.4%, table cold transactions −3.5%.

**Guest, GC and concurrency gaps, 2026-11-27**
(`fix/gaps-guest-gc-2026-11-27`, on `744a76a193`; review finding N3 and the
low-severity GC and concurrency findings of the review at `fe0da9005e`).
Closed: (1) N3, every `tarray` constructor (`new`, `new_default`, the
static, fixed, data and element variants) takes its values from
`ObjectTable::reserve_array_values`, which admits the length against
`ObjectHeapLimits::admit_array_record` (the persistent record limit,
214,748,357 elements by default, and the volatile, owned-payload and
transient limits) before allocating, then reserves fallibly; a refused length
traps with "object heap array record limit reached" (M04 4.2, M00 0.5); (2)
on offsets a native function pointer stored in a `tarray` filled from an
element segment is left to the ordinary live-ref resolution instead of being
refused as an invalid direct handle (`ReferenceAddressing::live_ref_value`
contract); (3) the paged GC report keeps the cycle's `marked_objects` on a
backpressure return and counts in-place compaction in `copied_bytes`; (4) a
failed parallel trace is dropped on both the relocation join and the trace
poll; (5) `GcRecordFormat::GC_SELECTION_MAGIC` / `GC_CERTIFICATE_MAGIC`
are renamed `GC_SEAL_MAGIC` / `GC_CARRIER_MAGIC` (the second frames the
carrier, not copy certificates), with a const assert on every format's byte
values, and the derived facts `SNAPSHOT_HISTORY_IN_RECORDS` and
`OFFSET_CACHED_READS`, which stated one fact, are merged as
`IMMUTABLE_VERSION_RECORDS`; (6) the blind-write contract of
`ConcurrencyControl::acquire_granule_write` is stated (a write grant may or
may not record a read; both are serializable, the record only adds a
conservative refusal when a commit lands between the version sample and the
grant), with a contract test in every policy build. The renames are the only
interface change (two associated constants renamed, one derived constant
merged; no member added or removed); the author accepted them on
2026-11-27. Gates unchanged; the reference stays at 42 traits, 444 members,
documented 100%. Zero A/B on Selene against `744a76a193` (3 × 20 cold,
3 × 6 warm, A/A control within 1.2%): all 14 cases within 3%, worst offset
`scalar_precast` +2.9%, most cases faster (table `scalar_cast` −5.2%).
