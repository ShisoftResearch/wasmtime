# Component interface audit: transactional Wasmtime

Snapshot: detached worktree `.worktrees/interface-audit-2026-11-19`, commit `1cac460b8e`
(steps 0–5 of the in-place MVCC/GC work, plus part of 6a). This audit was read-only: no
repository file was edited. Paths are relative to `crates/wasmtime/src/runtime/` unless they
start with `crates/`, `docs/` or `scripts/`. "M0x:NNN" means `docs/shisoft/component-manuals/0x-*.md`, line NNN.

Compiler evidence came from Genoa (`nightly-2026-07-03`, `cargo check -p wasmtime --lib`, 8 rows),
on a copy of the snapshot. See §3.6.

---

## 1. Executive summary

**Verdict: the structure is sound, but it is not yet ready to defend.** Five of the six families
(CC, visibility, logging, collector, addressing) follow one pattern: a trait, a `Selected*`
alias chosen by Cargo, and a public enum that names the choice. The collector's
`dispatch_collector!` and the generic `TransactionStateG<A>` both work well. The trouble is
where a committee will look first. The manuals contradict the code on the combination rules.
The new in-place version store has no interface. The logging scheme's dispatch covers only half
of the commit path. And the cross-component rules are spread over four traits and three other
files, while M00:35 says they are "enforced in one place".

Top 5 problems, ranked by how much each would hurt in a defence:

1. **The manuals contradict the code at the exact points a reader checks** (§5.1, 38 items).
   - Undo+MVCC is accepted (`transaction/logging/mod.rs:495-499`). The manuals say it is
     rejected: M00:78, M01:413, M02:176, M02:696, M02:771, M03:121, M03:576.
   - Every collector is allowed for Undo/Redo (`logging/mod.rs:283-287`, `:320-324`). The
     manuals say only Reference is: M00:81, M02:179, M03:82, M03:481.
   - Several contract claims are false:
     - M02:114 says "the constants are the only place a scheme's properties are stated". There
       are 144 non-test scheme gates.
     - M02:207 says "the drivers … contain no scheme branches". See `vm/libcalls.rs:1607-1627`.
     - M04:579-583 says "everything mode-specific … goes through `A::…`" and that "`collector.rs`
       reads `A::RELOCATION`". `RELOCATION` has zero readers, and `collector.rs:199-247` reads
       `cfg!(feature = "transaction-address-offset")`.
   - The in-place version store (`home_versions.rs`, 2,642 lines, the new research contribution)
     is not mentioned in any manual.
2. **The in-place version store has no interface.**
   - One `Arc<HomeVersionStore>` is wrapped under five names: `RegionHomeVersions`,
     `HomeOverlay`, `EHomeReader`, `InPlaceStore` and `MvccInPlaceHomes`.
   - It is selected three ways at once: the `LoggingScheme::VERSION_STORE` constant, the runtime
     `HomeVersionMode` enum (`home_versions.rs:96-111`), and `#[cfg]` arms *inside* a `match` on
     that enum (`region_runtime/home_store.rs:300-315`).
   - Its behaviour is encoded in three-way cfg combinations: 34 class-(iii) gates such as
     `any(redo, all(undo, mvcc))`.
3. **The logging scheme dispatches only half of the commit sequence.**
   - `CommitSequence` (`vm/libcalls.rs:1361-1450`) covers single-version prepare and finish only.
     The commit-point step uses cfg (`:1607`, `:1623`, `:1626`).
   - The whole MVCC terminal commit calls the Undo code under `#[cfg(feature =
     "transaction-logging-undo")]` (`:2141-2901`).
   - MVCC staging re-implements `stage_object_payloads` with seven `cfg(undo)` gates
     (`transaction/state.rs:6050-6106`).
   - The result: 52 scheme gates at `51100ce5e6`, 248 grep lines now (205 attributes, 144 of
     them non-test). Only 10 of the 144 are legitimate selection or module declarations.
4. **Cross-component rules leak into component traits, and some are vacuous.**
   - `LoggingScheme` carries:
     - `ALLOWED_COLLECTORS`, the same three entries for all three schemes, so it rejects nothing;
     - `GC_E_VIEW_FROM_STORE`, which makes `validate_interleaving` always pass (its test,
       `logging/tests.rs:133-140`, asserts six `is_ok()`);
     - `DEFAULT_COLLECTOR`;
     - a hard-coded `matches!` on CC variants and an addressing-mode equality test
       (`logging/mod.rs:500-511`).
   - `Addressing::IN_PLACE_LOGGING` exists for that rule but has zero readers.
   - The collector's `Default` reads the logging scheme (`collector.rs:54-56`).
   - The collector's `validate_gc` calls into logging (`collector.rs:177-179`).
   - More rules live in `reopen.rs:81-96`, in Cargo feature implications, and in the schedule
     validator.
5. **Identity, dispatch and naming conventions differ per component.**
   - The identity constant is spelled `KIND` (logging, collector) or `MODE` (addressing), or is
     a cfg chain (CC, `config.rs:255-302`) or a `cfg!` (visibility, `components.rs:47`).
   - Trait and enum names are inverted between families: the CC trait is
     `TransactionConcurrencyControl` and its enum `ConcurrencyControl` (re-exported as
     `TransactionConcurrencyPolicy`), while the logging trait is `LoggingScheme` and its enum
     `TransactionLoggingScheme`.
   - Free `SELECTED_*` constants (`SELECTED_IS_OFFSET`, `SELECTED_POLICY_WAITS`) stand beside
     trait constants.
   - There are two addressing enums, `wasmtime_environ::TransactionAddressing` and
     `TransactionAddressingMode`.
   - "In place" means four different things.
   - Dead interface items: `Addressing::IN_PLACE_LOGGING`, `RELOCATION`, `PersistentRef`,
     `RecordPointer`, `has_native_direct_storage`, and `HomeWriter`/`install_writer`.

Most fixes are mechanical and keep behaviour. Several can land now without touching the files
steps 6b and 7 are changing (§4). One caveat: memory records a **thesis code freeze**
("no new features; only suite-greening fixes"). Everything below is a behaviour-preserving
refactor or a documentation fix. Whether it fits the freeze is the user's call.

---

## 2. Per-component findings

### 2.1 Concurrency control and visibility

**Interface.**
- CC:
  - The trait `TransactionConcurrencyControl` (`transaction/concurrency/mod.rs:301-399`) has 12
    hooks, 4 test-only hooks, and no constants.
  - It has seven impls (`lock_based.rs:372`, `no_wait_abort.rs:274`, `optimistic_validation.rs:227`,
    `strict_2pl.rs:305`, `timestamp_ordering.rs:303`, `wait_die.rs:294`, `wound_wait.rs:317`).
  - A facade, `ConcurrencyControlState` (`:400`), *also* implements the trait (`:617`).
  - The private alias is `SelectedConcurrencyControl` (`:46-59`).
  - The public enum is `config::ConcurrencyControl` (`config.rs:237`), re-exported as
    `TransactionConcurrencyPolicy` (`transaction/mod.rs:178`).
  - Guards: `compile_error!` in `config.rs:7-124`.
- Visibility:
  - The trait `TransactionVisibility` (`visibility.rs:14-84`) has one associated type and 10
    read hooks. It has no constants and no commit-side hooks.
  - The alias is `SelectedTransactionVisibility` (`:92-96`), and the public enum is
    `TransactionVisibilityMode` (`components.rs:11`).

**Dispatch.** Four mechanisms are mixed.
1. The alias (good).
2. Identity by cfg chain: `default_for_build()` (`config.rs:255-302`) and
   `cfg!(feature = "transaction-mvcc")` (`components.rs:47`). Neither has a trait constant.
3. Free cfg constants: `SELECTED_POLICY_WAITS` (`concurrency/mod.rs:244-247`).
4. Policy facts expressed as feature tests in shared code:
   - `not(cc-strict-2pl)`, meaning "this policy certifies commits", 12 times;
   - `all(not(mvcc), not(cc-strict-2pl))`, 9 times;
   - `any(not(cc-strict-2pl), mvcc)`, 6 times;
   - `cfg!(any(cc-optimistic-validation, cc-timestamp-ordering))`, meaning "reads are validated
     by version", at `state.rs:3435` and `region_runtime.rs:3632`.

   That last property is also hard-coded a third time, as `matches!(…, OptimisticValidation |
   TimestampOrdering)`, in logging (`logging/mod.rs:505-508`).

On the visibility side, the trait covers reads only. The MVCC commit side (terminal commit,
certification, version install, GC admission) is selected by about 306 plain `cfg(mvcc)` gates,
94 in `state.rs` and 78 in `vm/libcalls.rs`.

**Naming.**
- The trait/enum convention is inverted compared with logging and collector.
- `TransactionConcurrencyControl` (trait) is followed by `ConcurrencyControl` (enum), which is
  exported as `TransactionConcurrencyPolicy`. Three names for one family.

**Leakage.**
- CC properties that other components need (reads exclude a committer; commits are certified;
  write ownership is held through publish, R10) are not stated on the CC trait. Logging and the
  region runtime re-derive them from feature names.

**Constants vs hooks.** Add three constants to the CC trait. Their values follow from the code
that tests them today:
- `KIND: TransactionConcurrencyPolicy`;
- `CERTIFIES_COMMITS: bool` (all policies except strict 2PL, per
  `concurrency/mod.rs:50-54`);
- `VALIDATES_READ_VERSIONS: bool` (optimistic validation, timestamp ordering).

`WAITS` already exists as the free constant `SELECTED_POLICY_WAITS`. Visibility needs
`KIND: TransactionVisibilityMode` and `MULTIVERSION: bool`. The facade implementing the trait it
wraps is odd but harmless. Recommend dropping that impl (`:617-…`) if nothing uses the facade
through the trait. Check the generic contract test `tests.rs:33039` (`assert_contract<T:
TransactionConcurrencyControl>`) for an instantiation with the facade first.

### 2.2 Logging scheme

**Interface.**
- `LoggingScheme` (`transaction/logging/mod.rs:73-163`) has:
  - 13 constants: `KIND`, `NAME`, `MANIFEST_BITS`, `IN_PLACE_OBJECTS`, `HOMES_AFTER_COMMIT`,
    `ACCEPTS_REDO_RECORDS`, `IMAGE_RETIREMENT_NEEDS_FLOORS`, `CERTIFIED_COPY_ALLOWED`,
    `VERSION_STORE`, `ALLOWED_COLLECTORS`, `DEFAULT_COLLECTOR`, `GC_E_VIEW_FROM_STORE`, plus the
    associated type `TMemoryImage`;
  - 5 hooks: `validate_components`, `stage_object_payloads`, `publish_object_image`,
    `prepare_tmemory_image`, `publish_tmemory_image`.
- Impls: `ZeroLogging`, `UndoLogging` and `RedoLogging` (`:230-378`).
- The alias `SelectedLoggingScheme` (`:381-391`) and the `compile_error!` (`:45-51`) are the
  sanctioned cfg sites.
- The public enum `TransactionLoggingScheme` (`:395`) has const-fn mirrors (`:420-470`).
- Second trait: `CommitSequence: LoggingScheme` (`vm/libcalls.rs:1361-1386`), with
  `install_homes_before_commit` and `finish_after_commit`. It exists only under
  `not(transaction-mvcc)`.

**Dispatch.** The trait and alias are right. They are bypassed in four places.
1. The commit point:
   - `#[cfg(any(undo, redo))] undo.mark_lp_attempted()` (`vm/libcalls.rs:1607`);
   - `#[cfg(undo)] undo.publish_homes()` (`:1623`);
   - `#[cfg(redo)] undo.commit_redo_homes()` (`:1626`).
2. The bodies of the scheme impls themselves contain scheme cfgs (`:1405-1411`, `:1436-1438`).
   They are needed because `CommitUndo`'s per-scheme fields and methods are cfg-gated
   (`vm/libcalls/single_version_commit.rs:31-39`, `:49-75`, `:232-451`, `:503-505`).
3. The MVCC path: `#[cfg(undo)]` calls into `libcalls/mvcc_in_place.rs` at `vm/libcalls.rs:2141`,
   `:2156`, `:2269`, `:2830`, `:2862` and `:2901`. MVCC staging, `state.rs:6050-6106`, duplicates
   `commit_object_payloads_into_with_homes` instead of calling
   `LoggingScheme::stage_object_payloads`.
4. The redo install, `install_redo_tmemory_after_commit_point` (`vm/libcalls.rs:7919-7965`).
   This is a shared function with five `cfg(redo)` gates. It belongs in
   `RedoLogging::finish_after_commit`.

**Redundant or vacuous constants.**
- `ALLOWED_COLLECTORS` is identical for all three schemes (`:246-250`, `:283-287`, `:320-324`).
  Its check (`:512-518`) can never fail.
- `GC_E_VIEW_FROM_STORE` equals `IN_PLACE_OBJECTS` in every scheme. So `validate_interleaving`
  (`:525-532`), `!interleave || !IN_PLACE || GC_E_VIEW`, is always true. Its unit test
  (`logging/tests.rs:133-140`) asserts six `is_ok()`.
- `ACCEPTS_REDO_RECORDS` equals `HOMES_AFTER_COMMIT` in every scheme. Make it a derived default
  but keep the name, because it is a format fact.
- `IMAGE_RETIREMENT_NEEDS_FLOORS` and `CERTIFIED_COPY_ALLOWED` are already derived defaults. Good.

**Leakage.**
- `ALLOWED_COLLECTORS`, `DEFAULT_COLLECTOR` and `GC_E_VIEW_FROM_STORE` are collector concerns.
- `validate_in_place_components` (`:490-520`) encodes rules about visibility (`:495-499`),
  addressing (`:500-503`, which ignores `Addressing::IN_PLACE_LOGGING`) and CC (`:504-511`,
  `matches!` on enum variants).
- `VERSION_STORE` is a genuine logging fact. Keep it, but see §2.7.

**Naming.**
- `memory_homes_after_commit()` (`:430`) mirrors `HOMES_AFTER_COMMIT`, so rename it
  `homes_after_commit`.
- `CommitUndo` is the commit's RAM *rollback journal*, but its name collides with the Undo
  scheme. It holds `homes` for Undo and `redo_homes` for Redo
  (`single_version_commit.rs:11-44`).
- `HomeCommit` (Undo) and `RedoHomeCommit` are asymmetric. Use `PreImageCommit` and
  `DelayedInstallCommit` to match `VersionStoreKind`.
- `REQUIRED_` is gone from the code but still appears in M02:83 and M02:717.

**Constants vs hooks.** `CommitSequence` is too coarse. It lacks three things:
- `before_commit_point` (mark the LP attempted);
- `at_commit_point` (stamp and publish the version-store entries);
- `abort_homes` (the error path).

It needs `type HomeCommit: Default`, which is `()` for Zero, to own the per-scheme rollback
state. Without it, `CommitUndo` has to cfg its fields. Under MVCC the same five steps are needed
as an `MvccCommitSequence` (§4, B3).

### 2.3 Persistent collector

**Interface.**
- `PersistentCollector` (`transaction/collector.rs:140-186`) has 12 constants (`KIND`,
  `AVAILABLE`, `SYNCHRONOUS`, `INCREMENTAL`, `INTERLEAVED_MARKING`, `MOVING`,
  `RECOVERS_RETAINED_CURSOR`, `RETAINED_GRAPH_ENTRY`, `OFFSET_RELOCATION`, `CONTEXT_MARKER`,
  `RECOVERY_FORMAT`) and 1 hook, `validate_gc`.
- `CollectorTrace: PersistentCollector` (`transaction/state.rs:376-384`) has one hook,
  `advance_trace`.
- Unit types: `Reference`, `RetainedGraph`, `ParallelSnapshot`.
- The public enum is `TransactionPersistentCollector` (`collector.rs:36`). It maps to a type
  through `dispatch_collector!` (`:8-31`), and has const-fn mirrors (`:69-130`).

**Dispatch.** There is one mechanism, enum to type by macro. That is correct, because a store
binds its collector at creation. The deliberate cfg use is right: a compiled-out collector keeps
its impl and reports `AVAILABLE = false` (`state.rs:386-454`). There are about 43 such module or
stub gates.

**Leakage.**
- `MOVING` and `RECOVERY_FORMAT` are computed from `cfg!(transaction-address-offset)` and
  `cfg!(transaction-gc-offset-moving)` (`:199-247`). They should read `SelectedAddressing::KIND`
  and `RELOCATION`. The values are identical; this is the "collector reads `A::RELOCATION`" that
  M04:582 claims.
- `ParallelSnapshot::AVAILABLE` hides a cross-rule, "not with offset-moving" (`:233-236`).
- `Default` reads `LoggingScheme::DEFAULT_COLLECTOR` (`:54-56`).
- `validate_gc` calls `logging::validate_interleaving` (`:177-179`), which is vacuous (§2.2).
- `RECOVERY_FORMAT` (bits 0-3) enumerates the collector × addressing × offset-moving product:
  codes 1 to 7 over three impls. The addressing part of the manifest identity is therefore
  hidden inside the collector constants. Recommend one `const fn manifest_code(collector,
  addressing_kind, relocation)` table with the same seven values and a golden test.

**Naming.**
- `Reference`, `RetainedGraph` and `ParallelSnapshot` are fine and read as algorithms.
  `TransactionPersistentCollector` is the public name.
- `RETAINED_GRAPH_ENTRY`'s doc ("rather than the in-place path") and
  `collect_persistent_transaction_objects_in_place` (`store/gc.rs:1318`) use "in place" for "the
  shared paged entry". Rename to `collect_paged_cycle` or similar.

**Constants vs hooks.** These are fine. `CollectorTrace` living in `state.rs` is documented
(`collector.rs:138-139`) and acceptable.

### 2.4 Storage backend and region layout

**Interface.**
- This is by design not one trait (M04:37). The stack is:
  - the media policy `PersistentStorageBackend` (`transaction/storage/mod.rs:19`), a runtime
    enum, with media availability by `cfg!`;
  - `DurableMappedBytes` (`vm/memory/tmemory/block_region.rs:2274`);
  - `MappedRegionSource` (`:4197`);
  - `TxDurableLogBackend` (`transaction/persist.rs:836`);
  - `DurableSink` (`persist.rs:735`).
- The public type is `TransactionStorageConfig` (`components.rs:99`), with `Volatile`,
  `FileBacked`, `OptanePmem` and `CxlPmem`, plus `TransactionStorageMode`.

**Dispatch.** The public choice is runtime, availability is a cfg check, and the layers use
generics and trait objects. This is coherent and correctly described in M04. There are only 13
non-test storage-feature gates, 12 of them in `storage/mod.rs` match arms. They are legitimate.

**Naming.** There are two persistence-mode enums, `TMemoryPersistenceMode` (`config.rs:148`) and
`PersistenceMode` (`block_region.rs:200`). M04:108 documents this. Also, DAX is an internal
configuration only (M00:83). Acceptable; record it as a known wart.

**Leakage.** Two storage × component rules live outside any validator:
- "native backend rejects tmemory" (`transaction/reopen.rs:87-91`);
- "offset rejects guest-debug" (`reopen.rs:96+`).

Name them in the compatibility matrix (§2.8). They stay at the setup boundary because they need
the module and engine.

### 2.5 Addressing

**Interface.**
- `Addressing` (`transaction/addressing.rs:36-331`) has:
  - 9 constants: `MODE`, `RELOCATION`, `IN_PLACE_LOGGING`, `GC_SELECTION_MAGIC`,
    `GC_CERTIFICATE_MAGIC`, `GC_CLOSURE_TAG`, `CONTROL_CLASS_COUNT`, `GC_IN_PLACE_SURVIVORS`,
    `ROOT_SLOT_BYTES`;
  - 10 associated types;
  - 54 hooks, of which 7 are `#[cfg(feature = "transaction-mvcc")]` and 2 are `#[cfg(test)]`.
- Impls: `ObjectTableAddressing` (`:337`) and `PersistentOffset` (`:700`, offset-gated).
- Aliases: `SelectedAddressing` (`:1163-1168`) and `TransactionState =
  TransactionStateG<SelectedAddressing>` (`state.rs:833`).
- The free constant `SELECTED_IS_OFFSET` (`:1188`) is used in 85 places.
- The codegen mirror is `Tunables::transaction_addressing`
  (`crates/environ/src/tunables.rs:71`). Its enum, `TransactionAddressing` (`:465`), is a second
  enum for the same concept, converted by an ad-hoc `match` (`crates/wasmtime/src/config.rs:2755-2764`).

**Dead items** (zero readers outside `addressing.rs`, checked by grep):
- `IN_PLACE_LOGGING` (`:48`);
- `RELOCATION` (`:46`);
- `type PersistentRef` (`:65`);
- `type RecordPointer` (`:69`);
- the hook `has_native_direct_storage` (`:281`). Its only caller is the inherent method of the
  same name, `addressing.rs:1062` → `state/direct_refs.rs:128`.

**Leakage.**
- `decode_root_slot` (`:300-302`) returns the offset type `PersistentDirectRef` in the generic
  signature. The object-table impl bails.
- `publish_relocated` (`:124-128`) takes a closure over the *alias* `TransactionState`, not
  `TransactionStateG<Self>`.
- Seven hooks exist only under MVCC (`:114`, `:133`, `:140`, `:177`, `:230`, `:236`, `:255`).
  The shape of the addressing interface therefore depends on the visibility feature; 26 mvcc
  gates sit in `addressing.rs`.
- `IN_PLACE_LOGGING` is a logging concern named on addressing, and nothing reads it.

**Hook grouping.** The 54 hooks fall into seven groups. Counted from the declarations:

| Group | Hooks |
| --- | --- |
| commit | 16 |
| publication | 3 |
| references | 11 |
| extern bridge | 8 |
| mutator | 12 (2 test) |
| recovery | 3 |
| storage query | 1 (dead) |

M04:559-570 lists the groups as a comment and misses 21 hooks.

Recommendation, a judgement call:
- **Option A:** keep one trait, reorder it into these sections, and generate the M04 table
  from it. About 1 hour, zero risk.
- **Option B:** split into supertraits: `AddressingRefs` (references and extern, 19),
  `AddressingCommit` (commit and publication, 19), `AddressingRecovery` (3), and a
  `MutatorState` trait on `A::Mutator` (the 12 mutator hooks are pure delegations to
  `state.table_mutator_*` or `state.direct_mutator_*`). The MVCC-only hooks would move to
  `MvccAddressing: Addressing`, implemented once under `cfg(mvcc)`.

For the thesis, B reads as a designed interface. Recommend B, after 6b/7, because call sites in
`vm/libcalls.rs` and `state.rs` need imports. Do A now if B does not fit before the defence.

**Recorded future work.** Most remaining offset gates are in alias-typed state code and are
deliberate (M04:604-626). Counts are in §3.3.

### 2.6 Guest interface

The guest interface is the Wasm extensions, `twasm_intrinsics`, the SDKs/rewriters and the host
`Store` API. It is largely independent of the consolidation. Mismatches:
- The intrinsics table (M05:155-163) has no `__twasm_tx_depth_get`/`__twasm_tx_depth_set`,
  which exist (`crates/transaction-sdk/src/marker.rs:28-32`).
- The chunk-hint intrinsics are still marked **changing** (M05:162-163, M05:165-171), but they
  have landed: `marker.rs:22-26`, and `alloc.rs:53` describes the tglobal.
- M05:171 cites a `CHUNK_HINT` static, which no longer exists.
- Open question 1 (M05:756) cites `TRANSACTION_DEPTH` (`alloc.rs:80`), but it is resolved. On
  wasm32 the depth is a rewriter tglobal; the static is host-only (`alloc.rs:78-84`).
- M00:107 and M00:125 (the 0.5/0.6 rows for this change) are stale for the same reason.

Public host API:
- `TransactionComponentConfig { build, storage, persistent_collector, automatic_gc }`
  (`components.rs:175`).
- `TransactionBuildComponents { concurrency_control, visibility, addressing, logging }`
  (`:31`).

It is coherent in shape. `validate()` (`:201-222`) checks:
- the build, through equality;
- the backend;
- the collector;
- the logging × build rules, **only for persistent storage**;
- the schedule.

Volatile storage skips the matrix entirely. That is correct today, because volatile logs fall
back to publications. State it in the matrix doc.

The public suffixes are mixed (`…Policy`, `…Mode`, `…Scheme`, `…Collector`, `…Config`). Each
is a fine domain word. Recommend leaving the public names alone, since changing them is
API churn for no gain, and fixing the internal names instead (§4, B7).

### 2.7 In-place version store

**What exists.**
- `HomeVersionStore` (`home_versions.rs:478`): one struct, with an internal mode enum
  `HomeVersionMode {PreImage, DelayedInstall}` (`:96-111`) and `InstallPolicy` (`:115`).
- Injected traits: `HomeIo` (`:84-88`), `SnapshotPinSource` (`:190`) and `PinSource` (`:196`),
  plus `GcPinRegistry` (`:214`) and `PinSet` (`:251`).
- A second write mechanism, `HomeWriteFn` (`:93`), used through the `*_with` methods.
- The region owner `RegionHomeVersions` (`region_runtime/home_store.rs:121`), with
  `RegionHomeIo` (`:46`). Its `writer` slot, the `HomeWriter` trait (`:52`) and `install_writer`
  (`:70`, `allow(dead_code, reason = "… step 5")`) are never used. Step 5 used `HomeWriteFn`
  instead, so production `HomeIo::write_home` always errors (`:97-105`).
- Wrappers: `HomeOverlay` (`object_heap.rs:468`), `EHomeReader` (`retained_view.rs:95`),
  `InPlaceStore` (`mvcc/in_place.rs:35`), `MvccInPlaceHomes` (`state/mvcc_in_place.rs:63`),
  `HomeCommit` and `RedoHomeCommit` (`single_version_commit.rs:49-75`).
- A Zero stub: `impl TransactionRegionRuntime` (`region_runtime.rs:21-47`). It is a
  `NoVersionStore` in disguise.

**Dispatch** is mixed three ways:
- the constant: `HomeVersionMode::for_kind(SelectedLoggingScheme::VERSION_STORE)`
  (`home_store.rs:148`);
- the runtime enum: `match self.config.mode` (`home_versions.rs:1067`) and `home.store.mode()`
  (`home_store.rs:300`);
- cfg arms inside that runtime match (`home_store.rs:303-310`).

**Question: a trait, or a mode enum inside one struct?**
- **Keep `HomeVersionStore` as one struct with its internal mode.** It is the data structure the
  TLA+ model `inplace_version_store` checks. Undo and Redo share the shard, seqlock, retention
  and pin machinery, and splitting it means rewriting 2,600 lines and the model mapping. That
  cost is high and it buys nothing a reader needs.
- **Add a `VersionStore` interface for the rest of the runtime.** This is what the committee
  reads, and it is what removes the cfg combinations:

```rust
// transaction/version_store.rs (always compiled)
pub(crate) trait VersionStore: 'static {
    const KIND: VersionStoreKind;            // None | PreImage | DelayedInstall
    /// The newest committed value may be in the store, not yet in the home (DelayedInstall).
    const CURRENT_IN_STORE: bool;
    /// Old versions serve MVCC snapshot reads (PreImage today; DelayedInstall after 6b).
    const SERVES_SNAPSHOTS: bool;
    /// The GC marker reads E through the store (every kind except None).
    const SERVES_GC_E_VIEW: bool = !matches!(Self::KIND, VersionStoreKind::None);
    // after 6b/7: hooks (§4 B4) — select_snapshot, mapped_home_is_current, current_image,
    // service_deferred_installs, drain_after_unpin, reset_for_recovery, …
}
pub(crate) struct NoVersionStore;      // Zero
pub(crate) struct PreImageStore;       // Undo
pub(crate) struct DelayedInstallStore; // Redo
// LoggingScheme gains `type VersionStore: VersionStore;` and
// `const VERSION_STORE: VersionStoreKind = <Self::VersionStore as VersionStore>::KIND;`
pub(crate) type SelectedVersionStore = <SelectedLoggingScheme as LoggingScheme>::VersionStore;
// Derived cross-component constants (components.rs), each pinned by a const assert
// against the cfg expression it replaces:
pub(crate) const HOME_OVERLAY: bool = SelectedVersionStore::CURRENT_IN_STORE
    || (SelectedVersionStore::SERVES_SNAPSHOTS && SelectedVisibility::MULTIVERSION);
    // == cfg!(any(redo, all(undo, mvcc)))  (object_heap.rs:461-540, object_table.rs:1211)
pub(crate) const SNAPSHOT_PINS_VERSION_STORE: bool =
    SelectedVersionStore::SERVES_SNAPSHOTS && SelectedVisibility::MULTIVERSION;
    // == cfg!(all(mvcc, undo))  (home_store.rs:110-168, :303-307, mvcc/gc.rs, table_mutator.rs)
pub(crate) const DEFERRED_INSTALLS: bool = SelectedVersionStore::CURRENT_IN_STORE
    && !SelectedVisibility::MULTIVERSION; // == cfg!(all(redo, not(mvcc))) until 6b drops the second term
```

Weighed:
- The trait facade reads well, and the version store becomes a named component in M00's table.
- The first part, constants only, is additive and small (A6).
- The hooks come after 6b/7 (B4). Those steps are exactly the ones editing these call sites.
- Recommend: the trait facade; a mode enum inside the struct; no struct split.

**Prerequisite, with evidence.** For constants to replace gates, the store types must exist in
every build. The whole `transaction` module has `#![allow(dead_code)]` (`transaction/mod.rs:1`),
so compiling `home_versions` in Zero builds adds no warnings. Genoa experiments A and A1 (§3.6)
confirm this: identical warning sets in all 8 rows.

### 2.8 Where cross-component rules should live

The rules today are spread over:
- `LoggingScheme::validate_components` and `validate_in_place_components` (logging × visibility,
  addressing, CC, collector);
- `validate_interleaving` (logging × collector, vacuous);
- `PersistentCollector::validate_gc` (collector × interleave, and it calls logging);
- `ParallelSnapshot::AVAILABLE` (collector × offset-moving);
- `TransactionPersistentCollector::default` (collector ← logging);
- `reopen.rs:81-96` (storage × tmemory, offset × guest-debug);
- `components.rs:213-216` (automatic GC × persistent storage);
- the Cargo implications (`undo/redo → gc-reference`, `gc-offset-moving → address-offset +
  gc-retained`);
- the CC `compile_error!`.

**Recommendation: one matrix, `transaction/components/compatibility.rs`.**
- It exposes `validate(build, collector, interleave) -> Result<()>` and
  `default_collector(build)`.
- Each trait states only facts about itself:
  - CC: `READS_EXCLUDE_COMMITTER`, `HOLDS_WRITES_THROUGH_PUBLISH`;
  - visibility: `MULTIVERSION`;
  - addressing: `MUTABLE_HOMES` (replaces the dead `IN_PLACE_LOGGING`);
  - logging: `IN_PLACE_OBJECTS`, `type VersionStore`;
  - collector: `INTERLEAVED_MARKING`.
- The public enums keep const-fn mirrors of those facts, because tests validate non-compiled
  combinations (`logging/tests.rs:40-104`).
- The matrix is one table, mirrored one-to-one by M00 §0.3.
- `reopen.rs` and the Cargo implications stay where they are, but the matrix doc lists them.

Why not keep the rules per trait? Every rule here involves two components. Per-trait rules force
one trait to name another's variants, which is exactly the leakage observed. A matrix makes
"which combinations are supported" one reviewable table, which is what a committee asks.

---

## 3. cfg classification

The counting script is in Appendix A. Gates are attributes or `cfg!` sites; one multi-line
attribute counts once. "Test" means a test file or module, `cfg_attr(…, ignore)`, `all(test, …)`,
or the test-only `benchmark/` and `test_support` modules.

### 3.1 Logging gates (`transaction-logging-undo` / `-redo`)

| Metric | Count |
| --- | --- |
| `git grep -nE 'feature = "transaction-logging-(undo\|redo)"'` lines, at `51100ce5e6` | 52 |
| Same, now | 248 |
| Attribute sites | 205 |
| Test (38 `cfg_attr(…, ignore)` + 23 others) | 61 |
| Non-test | 144 |

Classes:
- **(i)** legitimately module-level or selection;
- **(ii)** replaceable by a single-scheme constant or hook;
- **(iii)** replaceable by a derived two-component constant;
- **(iv)** needs a real hook on a trait.

Per file (non-test, plus test for reference):

| File | i | ii | iii | iv | test | total |
| --- | --- | --- | --- | --- | --- | --- |
| vm/libcalls.rs | 1 | 10 | 0 | 9 | 4 | 24 |
| vm/libcalls/single_version_commit.rs | 12 | 7 | 0 | 2 | 0 | 21 |
| transaction/state.rs | 0 | 3 | 7 | 8 | 0 | 18 |
| transaction/retained_view.rs | 2 | 12 | 0 | 0 | 2 | 16 |
| transaction/object_heap.rs | 0 | 3 | 6 | 2 | 0 | 11 |
| transaction/state/mvcc_in_place.rs | 5 | 0 | 0 | 5 | 0 | 10 |
| transaction/region_runtime.rs | 2 | 5 | 0 | 1 | 1 | 9 |
| transaction/region_runtime/home_store.rs | 0 | 0 | 9 | 0 | 0 | 9 |
| transaction/mvcc/domains.rs | 1 | 2 | 1 | 4 | 0 | 8 |
| transaction/mvcc/gc.rs | 0 | 1 | 6 | 0 | 0 | 7 |
| transaction/mod.rs | 3 | 0 | 0 | 0 | 2 | 5 |
| transaction/logging/mod.rs | 4 | 0 | 0 | 0 | 0 | 4 |
| transaction/object_table.rs | 0 | 0 | 2 | 0 | 0 | 2 |
| transaction/version_chain.rs | 0 | 2 | 0 | 0 | 0 | 2 |
| transaction/mvcc/visibility.rs | 0 | 1 | 0 | 1 | 0 | 2 |
| transaction/state/table_mutator.rs | 0 | 0 | 2 | 0 | 0 | 2 |
| transaction/mvcc/coordinator.rs | 0 | 0 | 1 | 0 | 0 | 1 |
| transaction/state/gc_admission_mvcc.rs | 0 | 0 | 0 | 1 | 0 | 1 |
| store/gc.rs | 0 | 0 | 0 | 1 | 0 | 1 |
| 22 test-only files (durable_gc_integration_tests/*, in_place_*_tests, …) | 0 | 0 | 0 | 0 | 44 | 44 |
| **Total** | **30** | **46** | **34** | **34** | **61** | **205** |

Per pattern:

| Pattern | i | ii | iii | iv | test | total |
| --- | --- | --- | --- | --- | --- | --- |
| `undo` | 13 | 9 | 6 | 23 | 6 | 57 |
| `cfg_attr(<scheme cond>, ignore)` | 0 | 0 | 0 | 0 | 38 | 38 |
| `any(undo, redo)` | 6 | 23 | 0 | 1 | 0 | 30 |
| `all(redo, not(mvcc))` | 1 | 0 | 9 | 2 | 6 | 18 |
| `redo` | 6 | 8 | 0 | 3 | 0 | 17 |
| `not(undo)` | 0 | 1 | 2 | 3 | 1 | 7 |
| `any(redo, all(undo, mvcc))` | 0 | 0 | 7 | 0 | 0 | 7 |
| `all(mvcc, undo)` / `all(undo, mvcc)` | 1 | 0 | 7 | 1 | 0 | 9 |
| `not(any(undo, redo))` | 1 | 1 | 0 | 1 | 0 | 3 |
| `not(redo)` | 0 | 3 | 0 | 0 | 0 | 3 |
| `not(all(mvcc, undo))` / `not(all(undo, mvcc))` | 0 | 1 | 2 | 0 | 0 | 3 |
| `all(mvcc, not(undo))` | 0 | 0 | 1 | 0 | 0 | 1 |
| `all(any(undo, redo), not(mvcc))` | 1 | 0 | 0 | 0 | 0 | 1 |
| `all(undo, redo)` (compile_error) | 1 | 0 | 0 | 0 | 0 | 1 |
| `all(test, …)` / other test | 0 | 0 | 0 | 0 | 10 | 10 |

Every non-test gate, with its target. "drop gate" means the item references no compiled-out
type and can be compiled in every build. The module-wide `#![allow(dead_code)]` covers it, as
the Genoa evidence confirms.

| Site | Class | Target |
| --- | --- | --- |
| logging/mod.rs:45, :381, :384, :387 | i | the sanctioned selection: `compile_error!` and the alias |
| mod.rs:67 (`mod home_versions`) | i→drop | compile in every build (A7) |
| mod.rs:76, :84 (re-exports) | i | drop the spurious `not(mvcc)` term; disappear with B2 |
| region_runtime.rs:11, :16 (`mod home_store`, use) | i→drop | B1 |
| retained_view.rs:4, :9 (use) | i→drop | A7 |
| mvcc/domains.rs:23 (`mod in_place`), vm/libcalls.rs:62 (`mod mvcc_in_place`) | i | stays module-level (Undo-or-Redo × MVCC modules) |
| single_version_commit.rs:49, :62, :71 (structs), :232–:451 (9 methods) | i | move into per-scheme modules `libcalls/commit_sequence/{undo,redo}.rs` (B2) |
| state/mvcc_in_place.rs:63, :78, :93, :110, :165 | i | move into an Undo-only submodule (B3) |
| retained_view.rs:88, 95, 113, 125, 135, 149, 176, 237, 244, 252, 380, 396 | ii | `SERVES_GC_E_VIEW` (exists today as `GC_E_VIEW_FROM_STORE`); drop gates, `e_home` stays `None` (A7) |
| version_chain.rs:51 (`cfg_attr` allow) | ii | delete: redundant under `mod.rs:1` |
| version_chain.rs:158 (accessors) | ii | drop gate (A7) |
| object_heap.rs:2216 (`decode_record_bytes`) | ii | drop gate, and the stale `allow` reason (B1) |
| region_runtime.rs:589, 814, 877, 893, 2572 | ii | `KIND != None`; `for_selected_scheme` already returns `None` for Zero (B1) |
| state.rs:2701, :7611 (`attach_home_store_source`) | ii | drop gate; the body already returns when `home_io()` is `None` (B1) |
| state.rs:2659 (`restore_object_home`) | ii | `KIND == PreImage`; only `HomeLoc` is in the signature (B2) |
| object_heap.rs:552, :1591 (`uninstalled_image`) | ii | new `CURRENT_IN_STORE` (B4) |
| mvcc/domains.rs:718, :721 (fault variants), mvcc/gc.rs:44 (data variant), mvcc/visibility.rs:10 (const) | ii | drop gate |
| vm/libcalls.rs:1405, 1409, 1411, 1436, 1438 | ii | vanish once the scheme's state is its own associated type (B2) |
| vm/libcalls.rs:7932, 7937, 7939, 7941, 7959 | ii | move into `RedoLogging::finish_after_commit` (B2) |
| single_version_commit.rs:5, 31, 35, 39, 216, 218, 220 | ii | `type HomeCommit: Default` on `CommitSequence` (B2) |
| object_heap.rs:461, 468, 475, 516, 525, 540; object_table.rs:1211 | iii | `HOME_OVERLAY` (A6 constant, B4 associated type) |
| home_store.rs:110, 113, 153, 157, 168, 303, 307; mvcc/gc.rs:167, 173, 305, 319, 366, 411; table_mutator.rs:398, 417; mvcc/coordinator.rs:255; object_table.rs:2407 | iii | `SNAPSHOT_PINS_VERSION_STORE` (B4; 6b widens it to Redo) |
| mvcc/domains.rs:111 (field) | iii | associated type `VersionStore::MvccSide` (`()` for None) (B4) |
| home_store.rs:321, 329; state.rs:691, 813, 1129, 2749, 2786, 2818, 2837 | iii | `DEFERRED_INSTALLS` (6b drops `!MVCC`) (B4) |
| vm/libcalls.rs:1607 | iv | `CommitSequence::before_commit_point` (B2) |
| vm/libcalls.rs:1623, 1626 | iv | `CommitSequence::at_commit_point` (B2) |
| single_version_commit.rs:503, 505 | iv | `CommitSequence::abort_homes` (B2) |
| vm/libcalls.rs:2141, 2156, 2269, 2830, 2862, 2901; mvcc/domains.rs:950 | iv | `MvccCommitSequence` hooks: prepare, `register_homes`, `install_homes_before_commit`, `note_versions`, `at_commit_point`, `rollback` (B3) |
| state.rs:6050, 6052, 6054, 6063, 6070, 6104, 6106 | iv | MVCC staging should call `LoggingScheme::stage_object_payloads`, or an MVCC variant of it (B3) |
| state/mvcc_in_place.rs:29, 36, 41, 48, 55 | iv | `type MvccHomes` on `MvccCommitSequence` replaces the stub `MvccTerminalHomes` (B3) |
| mvcc/domains.rs:468, 499, 524 | iv | `VersionStore::select_snapshot` (B4) |
| mvcc/visibility.rs:139; state/gc_admission_mvcc.rs:69 | iv | `VersionStore::after_snapshot_finish`, `after_rebase` (B4) |
| object_heap.rs:578, 582 | iv | `VersionStore::mapped_home_is_current` (B4) |
| store/gc.rs:1214; state.rs:8111 | iv | `VersionStore::service_deferred_installs` (B4) |
| region_runtime.rs:21 (Zero stub impl) | iv | becomes the `NoVersionStore` behaviour, or is simply deleted once the store compiles everywhere (B1, proven) |

### 3.2 `transaction-mvcc` gates

| Metric | Count |
| --- | --- |
| Grep lines (601 at `96a1ab92dd`, 627 at `51100ce5e6`) | 711 |
| Attributes | 710 |
| Test | 325 |
| Non-test | 385 |

| Group (non-test) | Count | Class | Target |
| --- | --- | --- | --- |
| Pure MVCC, `mod`/`use` | 22 | i | legitimate (mvcc module, MVCC-only state modules) |
| Pure MVCC, items (fn/type/field/variant) | 141 | i, after relocation | they sit inline in shared files (state.rs 94, vm/libcalls.rs 78 including statements). Moving them into `state/mvcc_*.rs` and `libcalls/mvcc_*.rs` makes them module-level. Future work, except what B3 touches |
| Pure MVCC, statements/arms | 143 | iv | visibility has no commit-side interface. A `CommitDriver` split (single-version vs MVCC) is future work |
| of which `cfg!(mvcc)` in components.rs:47 (included in the statement row) | (1) | ii | `Visibility::KIND` (A3) |
| In `addressing.rs` (MVCC-only hooks, their impls and imports) | 26 | iv | `MvccAddressing` subtrait (B6) |
| With CC (`all(not(mvcc), not(cc-strict-2pl))`, `any(not(cc-strict-2pl), mvcc)`, …): 15 in shared code, 5 in concurrency/mod.rs | 20 | iii | derived `SINGLE_VERSION_CERTIFICATION = !MULTIVERSION && CERTIFIES_COMMITS` and `CERTIFICATION_AUTHORITY = MULTIVERSION \|\| CERTIFIES_COMMITS` (B5) |
| With logging | 33 | | counted in §3.1 |

### 3.3 `transaction-address-offset` gates (recorded future work)

| Metric | Count |
| --- | --- |
| Grep lines (1113 at `51100ce5e6`) | 603 |
| Attributes; matches the manual's "about 595" in `crates/wasmtime` | 603 |
| Test | 397 |
| Non-test | 206 |
| Existing `SELECTED_IS_OFFSET` const branches | 85 |

| Group (non-test) | Count | Class | Target |
| --- | --- | --- | --- |
| `mod`/`use` (offset modules) | 18 | i | legitimate |
| Items (offset impl, offset-only types and fns) | 38 | i | legitimate while one build holds one mode |
| `cfg!(address-offset)` | 9 | ii, **cheap subset** | collector.rs:199, 204, 216, 224, 238, 243 → `SelectedAddressing::KIND`/`RELOCATION` (A4); durable_gc/cleaner.rs:186 → `GC_IN_PLACE_SURVIVORS` (A4); state.rs:8770 → `SELECTED_IS_OFFSET` (B-phase, conflicts); engine/serialization.rs:44 → `SelectedAddressing::KIND` (A4) |
| Statements/arms in alias-typed state, vm/table.rs (24), vm/libcalls.rs (39), block_region.rs (12) | 141 | iv / future | recorded future work (§6) |

### 3.4 CC-policy gates

| Metric | Count |
| --- | --- |
| Attributes | 238 |
| Test | 172 |
| Non-test | 66 |

| Group (non-test) | Count | Class | Target |
| --- | --- | --- | --- |
| concurrency/mod.rs module decls, alias, re-exports (including 5 `any(not(cc-strict-2pl), mvcc)`) | 28 | i | legitimate selection |
| config.rs `compile_error!` pairs | 2 | i | legitimate |
| config.rs `default_for_build` cfg chain | 8 | ii | `<SelectedConcurrencyControl as ConcurrencyControl>::KIND` (A3) |
| concurrency/mod.rs:244 `SELECTED_POLICY_WAITS` | 1 | ii | trait constant `WAITS` (A3) |
| `cfg!(any(optimistic-validation, timestamp-ordering))`: state.rs:3435, region_runtime.rs:3632 | 2 | ii | `VALIDATES_READ_VERSIONS` (B5) |
| `not(cc-strict-2pl)` in region_runtime.rs (5), lock_authority.rs (4), libcalls.rs:1331 (1) | 10 | ii | `CERTIFIES_COMMITS`. Needs the `optimistic_certification` types in every build, or an associated `type Certification` (B5) |
| With MVCC (state.rs 7, region_runtime.rs 3, lock_authority.rs 3, recovered_install.rs 2) | 15 | iii | §3.2 derived constants (B5) |

### 3.5 Collector gates

| Metric | Count |
| --- | --- |
| Attributes | 402 |
| Test | 78 |
| Non-test | 324 |

| Group (non-test) | Count | Class | Target |
| --- | --- | --- | --- |
| `gc-offset-moving` (inside the moving-offset GC and its recovery) | 263 | i / future | an addressing × collector strategy feature; recorded with §3.3 |
| `gc-batching-experiment` | 20 | i | measurement-only; legitimate |
| Collector module decls, `CollectorTrace` stubs, `TraceStep` variants (`gc-parallel` 15, `-retained` 7, `-reference` 6, combinations 12) | 40 | i | the documented "compiled-out collector keeps its impl" model; legitimate |
| `cfg!` for `AVAILABLE` (collector.rs:197, 213, 233) and the `Default` chain (:57-61) | — | i | the one sanctioned feature read per collector |
| `cfg!(gc-offset-moving)` in `MOVING`/`RECOVERY_FORMAT` (collector.rs:217, 222) and `Addressing` magics (addressing.rs:705-718) | 6 | iii | collector: `SelectedAddressing::RELOCATION` (A4); addressing: legitimate, since they are that mode's own constants |

### 3.6 Compiler evidence (Genoa, `cargo check -p wasmtime --lib`, nightly-2026-07-03)

Baseline warnings per row:

| Row | Warnings | Errors |
| --- | --- | --- |
| none | 42 | 0 |
| mvcc | 45 | 0 |
| addr | 34 | 0 |
| addr-mvcc | 37 | 0 |
| undo | 42 | 0 |
| redo | 42 | 0 |
| undo-mvcc | 45 | 0 |
| redo-mvcc | 45 | 0 |

The baseline warnings are pre-existing: unused imports in `vm/memory/tmemory/*` and
`persist.rs`, two dead `instance.rs` methods, and so on. Separately from this work, 42 warnings
in the default build is itself worth a clean-up commit before the tag.

- **Experiment A** (= A7 + B1): removed 27 logging gate attributes (248 → 194 grep lines):
  - `mod home_versions`;
  - the `version_chain` accessors;
  - `decode_record_bytes`;
  - `mod home_store` and its use;
  - the 5 region-runtime field, init and reset gates;
  - deleted the Zero stub `impl` (`region_runtime.rs:21-47`);
  - `attach_home_store_source` (2);
  - all 14 `retained_view.rs` gates.

  Result: all 8 rows `exit=0`, **warning sets identical to the baseline** (compared as sorted
  message lists with line numbers stripped).
- **Experiment A1** (= A7 alone; touches no 6b/7 file): `mod home_versions`, the `version_chain`
  accessors and the 14 `retained_view.rs` gates (248 → 216 grep lines). Result: all 8 rows
  `exit=0`, **warning sets identical to the baseline**.
- **Test-profile check** (`cargo check --lib --profile test`, rows none, undo, redo and
  undo-mvcc, baseline vs Experiment A). Result: `exit=0`, and identical warning sets:
  54, 57, 57 and 58.
- **Pitfall for the executor.** On the first run, 6 of the 8 Experiment A rows did not recheck
  `wasmtime` at all. Two source trees shared one target directory, so cargo's mtime-based
  freshness reused the other tree's artifacts. The results above come from a rerun that
  touched all `.rs` files before each row, and every row log shows `Checking wasmtime …
  (<tree>)`. For each exit check, grep the log for that line, or use a per-tree target
  directory.

Generated-code note. Experiment A adds, in Zero builds only, a `None` `Option<RegionHomeVersions>`
and an `Option<HomeGcPin>` per region runtime, and an `Option<EHomeReader>` per
`RetainedGraphView`. These are per-runtime or per-cycle singletons, not per-object, so behaviour
is unchanged. If byte-identical codegen is required, use associated types that are `()` for
`NoVersionStore` (B4) instead.

---

## 4. Ordered consolidation plan

Exit check for **every** commit:
1. The 8 `cargo check -p wasmtime --lib` rows (none, mvcc, addr, addr-mvcc, undo, redo,
   undo-mvcc, redo-mvcc) pass on Genoa. Each row's warning set (sorted, line numbers stripped)
   is identical to the previous commit's.
2. `cargo test -p wasmtime --lib --features <row> -- --list | grep -c ': test$'` is unchanged per
   row, except where the commit says it adds a test.
3. The cfg target is met, measured with Appendix A, or with the grep line metric
   `git grep -nE 'feature = "transaction-logging-(undo|redo)"' -- 'crates/*.rs' | wc -l`
   (248 at the snapshot).
4. For judgement commits: the suites named in the commit run, wherever the project normally
   runs them.

The targets below are relative to the snapshot. 6b adds gates, so re-baseline with Appendix A
after it lands.

Legend: **NOW** means no overlap with the 6b/7 file set (`vm/libcalls.rs`,
`single_version_commit.rs`, `state.rs`, `mvcc/`, `home_versions.rs`, `region_runtime.rs` and its
submodules, `object_heap.rs`). **AFTER** means wait for 6b and 7.

### Phase A (can go now)

**A1. docs: correct manual statements that are false at the snapshot** (NOW)
- Scope: `docs/shisoft/component-manuals/*.md`, plus the comment at `crates/wasmtime/Cargo.toml:184-186`.
- Kind: mechanical.
- What:
  - the §5.1 items not tied to 6b: the collectors allowed, `REQUIRED_COLLECTOR`,
    "constants are the only place", "no scheme branches", the `A::RELOCATION` claim,
    `Mutator` per-Store, the `InPlaceCompact` postmark, M05 intrinsics;
  - mark the MVCC rule rows "Undo accepted (6a); Redo pending 6b";
  - leave the full rewrite to B8 (design step 9).
- Behaviour: docs only.
- cfg target: unchanged.
- Effort: 0.5 d.

**A2. Remove dead interface items** (NOW)
- Scope: `transaction/addressing.rs` (`type PersistentRef`, `type RecordPointer`, hook
  `has_native_direct_storage` in the trait and both impls); `transaction/version_chain.rs:51-54`
  (a redundant `cfg_attr(…, allow(dead_code))`); `transaction/mod.rs:69-74` (stale
  `allow(dead_code, reason = "step 2 …")`).
- Kind: mechanical.
- Behaviour: no readers; the hook's only caller is the inherent method (`addressing.rs:1062`),
  which stays. Codegen is identical.
- cfg target: logging −1 (version_chain `cfg_attr`).
- Effort: 0.1 d.
- `IN_PLACE_LOGGING` and `RELOCATION` are *not* deleted here. A4 and A5 give them readers.

**A3. Identity constants for every component** (NOW)
- Scope: `concurrency/{mod,lock_based,…}.rs`, `config.rs`, `visibility.rs`,
  `visibility/single_version.rs`, `mvcc/visibility.rs`, `components.rs`, `addressing.rs`.
- Kind: mechanical.
- What:
  - add `const KIND` to the CC trait (7 impls) and to the visibility trait (2 impls), plus
    `const MULTIVERSION`;
  - `ConcurrencyControl::default_for_build()` returns `SelectedConcurrencyControl::KIND`;
  - `TransactionBuildComponents::compiled()` reads `SelectedTransactionVisibility::KIND`;
  - rename `Addressing::MODE` to `KIND`;
  - `SELECTED_POLICY_WAITS` becomes the trait constant `WAITS`.
- Behaviour: const-evaluated values are equal. Add `const _: () = assert!(…)` that each equals
  the cfg expression it replaces.
- Conflict: one added line in `mvcc/visibility.rs`. Tell the 6b agent.
- cfg target: CC non-test 66 → 57 (`default_for_build` −8, `SELECTED_POLICY_WAITS` `cfg!` −1);
  mvcc −1 (`components.rs:47`).
- Effort: 0.3 d.

**A4. The collector reads addressing through `Addressing`** (NOW)
- Scope: `transaction/collector.rs`, `transaction/durable_gc/cleaner.rs`, `engine/serialization.rs`.
- Kind: mechanical.
- What:
  - `Reference/ParallelSnapshot::MOVING = AVAILABLE && A::KIND == ObjectTable`;
  - `RetainedGraph::MOVING = AVAILABLE && A::RELOCATION`;
  - `RECOVERY_FORMAT` from one `const fn manifest_code(collector, A::KIND, A::RELOCATION)`
    table with codes 1–7 unchanged;
  - `cleaner.rs:186` uses `GC_IN_PLACE_SURVIVORS`.
- Behaviour: add a golden test asserting each collector's `(MOVING, RECOVERY_FORMAT,
  CONTEXT_MARKER)` per row equals today's literal values (lib test count +1). Codegen is
  identical (constants).
- cfg target: addr non-test 206 → 198; gc non-test −2.
- Effort: 0.3 d.

**A5. One compatibility matrix** (NOW, but agree it with the 6b agent first: 6b would otherwise
edit `logging/mod.rs:495-499`)
- Scope: new `transaction/components/compatibility.rs`; `transaction/logging/mod.rs`,
  `logging/tests.rs`, `components.rs`, `components/tests.rs`, `collector.rs`, `addressing.rs`,
  `concurrency/*.rs`, `config.rs`, `reopen.rs`.
- Kind: judgement.
- What:
  - CC facts `READS_EXCLUDE_COMMITTER` and `HOLDS_WRITES_THROUGH_PUBLISH`;
  - addressing fact `MUTABLE_HOMES` (renamed from `IN_PLACE_LOGGING`, now read);
  - remove `LoggingScheme::{ALLOWED_COLLECTORS, DEFAULT_COLLECTOR, GC_E_VIEW_FROM_STORE,
    validate_components}` and `validate_interleaving`;
  - `TransactionPersistentCollector::default()` asks `compatibility::default_collector`;
  - `validate_gc` stops calling logging.
- Behaviour:
  - First, as a separate preparatory commit, add a differential test that enumerates
    7 CC × 2 visibility × 2 addressing × 3 logging × (None + 3 collectors) × 2 interleave = 672
    tuples. It records the current accept/reject result and error text through the *old*
    functions and checks them into the test as a table.
  - The matrix commit must pass it unchanged.
  - Error strings are kept verbatim.
- cfg target: unchanged.
- Effort: 1 d.

**A6. `VersionStore` facts and derived cross-component constants** (NOW, additive)
- Scope: new `transaction/version_store.rs`; `logging/mod.rs` (`type VersionStore`, with
  `VERSION_STORE` derived); `components.rs` (`HOME_OVERLAY`, `SNAPSHOT_PINS_VERSION_STORE`,
  `DEFERRED_INSTALLS`).
- Kind: judgement (naming); the code itself is mechanical.
- Behaviour: no call site changes. Const asserts pin each derived constant to the cfg expression
  it will replace, in every row.
- Value: 6b and 7 can write `if HOME_OVERLAY {…}` instead of adding `any(redo, all(undo, mvcc))`
  copies. **Land this before 6b continues, if the user agrees.**
- cfg target: unchanged.
- Effort: 0.3 d.

**A7. Compile the version store and the E view in every build** (NOW; Genoa Experiment A1)
- Scope: `transaction/mod.rs:67` (`mod home_versions`), `transaction/version_chain.rs:158`, the
  14 gates in `transaction/retained_view.rs`.
- Kind: mechanical.
- Behaviour: in Zero builds `e_home` is always `None`, because `pin_gc_e_view_into` returns
  `Ok(false)`, so every new branch is dead. The only change is one `None` field per
  `RetainedGraphView`.
- cfg target: logging attributes 205 → 189 (non-test 144 → 128); grep lines 248 → about 214.
- Effort: 0.2 d.

**A8 (optional). One addressing enum** (NOW)
- Scope: `crates/environ/src/tunables.rs`, `crates/wasmtime/src/config.rs:2755-2764`,
  `transaction/components.rs`.
- Kind: judgement.
- Options:
  - (a) `impl From<TransactionAddressingMode> for wasmtime_environ::TransactionAddressing` and
    delete the ad-hoc match. Non-breaking.
  - (b) make `TransactionAddressingMode` a re-export of the environ enum. One type, but it
    changes the public type's derives.
- Recommend (a).
- cfg target: unchanged.
- Effort: 0.1 d.

### Phase B (after 6b and 7 land)

**B1. The region owns the version store in every build** (AFTER; Genoa Experiment A)
- Scope: `region_runtime.rs:11, 16, 589, 814, 877, 893, 2572`; delete the Zero stub at
  `region_runtime.rs:21-47`; `state.rs:2701`, `state.rs:7611`; `object_heap.rs:2216` and its
  stale allow.
- Kind: mechanical.
- Behaviour: `RegionHomeVersions::for_selected_scheme` already returns `None` for Zero
  (`home_store.rs:148`), so every method behaves as the stub did.
- cfg target: logging non-test −11.
- Effort: 0.2 d.
- Done (before this phase, in `15ed1bf60a` with A6/A7): the Zero stub is gone,
  `region_runtime/home_store.rs` compiles in every build and
  `RegionHomeVersions::for_selected_scheme` returns `None` for Zero. Nothing was left to do;
  `region_runtime.rs` has no logging gate at `1c1c6c4f73`.

**B2. `CommitSequence` owns the whole single-version sequence** (AFTER)
- Scope: `vm/libcalls.rs` (1361-1450, 1600-1630, 7919-7965), `vm/libcalls/single_version_commit.rs`,
  new `vm/libcalls/commit_sequence/{undo,redo}.rs`.
- Kind: judgement.
- What:
  - add hooks `before_commit_point`, `at_commit_point` and `abort_homes`;
  - add `type HomeCommit: Default` (Zero `()`, Undo `PreImageCommit`, Redo
    `DelayedInstallCommit`);
  - move the per-scheme structs and methods into gated scheme modules;
  - move the Redo-only body of `install_redo_tmemory_after_commit_point` into
    `RedoLogging::finish_after_commit`;
  - rename `CommitUndo` to `CommitRollback`.
- Behaviour: the same call order. The hooks are called exactly where the cfg blocks are. Zero's
  defaults are no-ops and its `HomeCommit` is `()`, so the Zero commit codegen is unchanged.
- Tests: `in_place_home_tests`, `restart_undo_tests`, `optane_home_recovery_tests` (ignored ones
  where hardware is available), and the commit fault tests.
- cfg target: logging non-test about −32 (to about 85 from the post-B1 figure).
- Effort: 1 d.
- Done (branch `research/phase-b1-2026-11-19`):
  - `vm/libcalls/commit_sequence.rs` holds the trait, with hooks `install_homes_before_commit`,
    `before_commit_point`, `at_commit_point`, `finish_after_commit`, `abort_homes`, and
    `type HomeCommit: Default` (Zero `()`); Zero's impl is there.
  - `commit_sequence/undo.rs` (`PreImageCommit`) and `commit_sequence/redo.rs`
    (`DelayedInstallCommit`, plus the former Redo body of
    `install_redo_tmemory_after_commit_point`, now `RedoLogging::finish_after_commit`).
    `lp_attempted` moved into each scheme's `HomeCommit`; `before_commit_point` sets it.
  - Deviation: the scheme modules are *not* gated. The version store compiles in every build
    (A7, B1), so every impl compiles in every single-version build and
    `SelectedLoggingScheme` selects; the gated `HomeLoc`/`HomeVersionStore`/`InstallGroup`
    re-exports became one `not(mvcc)` re-export.
  - `CommitUndo` is now `CommitRollback<S: CommitSequence = SelectedLoggingScheme>`; the hooks
    take `&mut CommitRollback<Self>` or `&mut Self::HomeCommit`, so each impl type-checks in
    every build.
  - Call order and fault points unchanged. Zero's hooks are no-ops; its `finish_after_commit`
    only `debug_assert!`s that no linear memory was deferred (the old shared function
    returned early on the same empty input).
  - Gates (non-test): logging 46 → 10 (4 selection, 5 `version_store.rs` pins, 1 B4 site in
    `gc_admission_mvcc.rs`); mvcc 339 → 335.

**B3. `MvccCommitSequence`** (AFTER; ideally 6b adopts this shape instead of adding `cfg(redo)`
copies)
- Scope: `vm/libcalls.rs` (MVCC terminal commit), `vm/libcalls/mvcc_in_place.rs`,
  `state/mvcc_in_place.rs`, `state.rs:6014-6110`, `mvcc/domains.rs:950`.
- Kind: judgement.
- What:
  - a `cfg(mvcc)` trait beside `CommitSequence` with hooks: stage (MVCC staging calls
    `stage_object_payloads`, or a sibling hook), `register_homes`, `install_homes_before_commit`,
    `note_versions`, `at_commit_point` and `rollback`;
  - `type MvccHomes` replaces the stub `MvccTerminalHomes`.
- Behaviour: the same order of the 5 steps (`state/mvcc_in_place.rs:3-20`). The fault points
  (`MvccCommitFaultPoint`) stay at the same positions.
- Tests: `in_place_mvcc_tests`, the MVCC unit suites against Undo.
- cfg target: logging non-test about −24.
- Effort: 1 d.
- Done (branch `research/phase-b1-2026-11-19`, on `a26f610be9`):
  - The logging gates were already gone (6a/6b branch on `HOMES_AFTER_COMMIT`), so B3 is
    structure only: `vm/libcalls/mvcc_in_place.rs` became `vm/libcalls/mvcc_commit_sequence.rs`
    with `MvccCommitSequence: LoggingScheme` and two hooks, `write_homes_before_commit` (Undo)
    and `publish_homes` (Undo: drop pre-images; Redo: install, retire image chunks, also for a
    memory-only commit). Impls in ungated `mvcc_commit_sequence/{undo,redo}.rs`; Zero takes the
    defaults.
  - `undo_published` is `image_logged` in the libcall MVCC state too.
  - Not done, on purpose: `type MvccHomes`. Registration, image logging, relocation, version
    notes and rollback are scheme-neutral over `MvccInPlaceHomes` (progress flags), so a
    per-scheme type would only duplicate it. The benchmark MVCC commit is test-only and touches
    linear memory only; it already follows `LoggingScheme::{prepare,publish}_tmemory_image` and
    `HOMES_AFTER_COMMIT`, and the object-home hooks do not apply to it.
  - Fault points unchanged. Gates unchanged (logging 10, mvcc 338, CC 27 non-test).

**B4. `VersionStore` hooks** (AFTER 6b and 7)
- Scope: `object_heap.rs` (overlay, `mapped_home_is_current`, `uninstalled_image`),
  `object_table.rs:1211`, `mvcc/{domains,gc,visibility,coordinator}.rs`,
  `state/gc_admission_mvcc.rs`, `state/table_mutator.rs`, `region_runtime/home_store.rs`
  (snapshot pin wiring; the `HomeVersionMode` match with cfg arms at `:297-318` becomes
  `drain_after_unpin`), `store/gc.rs:1214`, `state.rs` (`DeferredRedoRetirement`, `:8111`).
- Kind: judgement.
- What:
  - associated types for per-heap overlay and MVCC side state (`()` for `NoVersionStore`);
  - delete the dead `HomeWriter`, `RegionHomeIo::writer` and `install_writer`.
- Behaviour: each hook body is the code its cfg block guards today. The const asserts from A6
  prove that the selection is equal.
- Tests: in-place suites, the GC interleave suites, the TLA+ model mapping unchanged.
- cfg target: logging non-test to ≤ 20, which leaves selection, module declarations and the
  scheme modules.
- Effort: 1.5 d.
- Done (branch `research/phase-b1-2026-11-19`):
  - `VersionStore` hooks for the sites that release versions without a Store's sink, with the
    store-specific bodies on `PreImageStore` / `DelayedInstallStore` (Zero: defaults, never
    reached): `advance` (snapshot finish and `drain_in_place`), `advance_collected_object`
    (`forget_collected_object`), `drain_after_gc_unpin` (replaces the runtime `HomeVersionMode`
    match in `drain_home_versions_after_unpin`); plus `snapshot_visible` (MVCC snapshot
    selection) and `current_uninstalled_image` (the object heap's Redo read). The wrapper
    function names are unchanged, so the TLA+ README and design-doc mappings still hold.
  - New fact `DRAINED_AT_FULL_REBASE` (Undo only: a delayed-install drain needs a sink, done
    by the GC call after its collection) replaces the last logging gate in shared code,
    `gc_admission_mvcc.rs` `#[cfg(undo)] drain_in_place()`; pinned to `cfg!(undo)`.
    Design-doc table row 9 says the rebase drains for Redo too; the code (and `store/gc.rs`)
    drains it in the GC call instead. Recorded, not changed.
  - Deleted the dead `HomeWriter`, `RegionHomeIo::writer` and `install_writer`;
    `RegionHomeIo::write_home` now fails directly.
  - Not done, on purpose: hooks for the derived-fact reads `HOME_OVERLAY`,
    `SNAPSHOT_PINS_VERSION_STORE`, `DEFERRED_INSTALLS`, `SERVES_GC_E_VIEW` (one body each:
    whether a step happens, which the fact names), and associated overlay / MVCC side types
    (an `Option<Arc<HomeVersionStore>>` gated by `HOME_OVERLAY` costs one word).
  - Gates (non-test): logging 10 → 10 (the gate moved into the `version_store.rs` pins; no
    logging gate is left in shared code: 4 selection, 6 pins); mvcc and CC unchanged.

**B5. CC facts in shared code** (AFTER)
- Scope: `state.rs`, `region_runtime.rs`, `region_runtime/{lock_authority,recovered_install}.rs`,
  `vm/libcalls.rs:1331`, `concurrency/mod.rs` (compile `optimistic_certification` in every
  build; it is 563 lines).
- Kind: mechanical.
- Behaviour: `CERTIFIES_COMMITS == !cfg!(strict-2pl)` and `VALIDATES_READ_VERSIONS`, pinned by
  const asserts.
- cfg target: CC non-test 57 → about 30; mvcc −15.
- Effort: 0.5 d.
- Done (branch `research/phase-b1-2026-11-19`):
  - `TransactionConcurrencyControl::CERTIFIES_COMMITS` (per policy; false for strict 2PL) and
    `VALIDATES_READ_VERSIONS` (default `!READS_EXCLUDE_COMMITTER`), mirrored on the public enum
    and checked against the selected type.
  - Derived in `concurrency/mod.rs`: `SINGLE_VERSION_CERTIFICATION`,
    `CERTIFICATION_AUTHORITY`, `SELECTED_POLICY_{CERTIFIES_COMMITS,VALIDATES_READ_VERSIONS}`;
    each is pinned by a const assert to the feature expression it replaced.
  - `optimistic_certification` and the certification authority compile in every build; the
    lock authority has one field and one `certification`/`certification_ref` pair;
    `TransactionState::acquire_single_version_certification` returns `Option<permit>`.
  - Gates (non-test): CC 57 → 27 (21 selection, 2 `compile_error!`, 4 pins; none in shared
    code); mvcc 360 → 339. Strict-2PL rows lose one unused-import warning.

**B6. Addressing sub-traits** (AFTER)
- Scope: `addressing.rs` and call-site imports (`vm/libcalls.rs`, `state.rs`, `state/mutator.rs`,
  `store.rs`, `promotion.rs`, `durable_ref.rs`, recovery).
- Kind: judgement.
- What:
  - Option B of §2.5;
  - `MvccAddressing` for the 7 MVCC-only hooks;
  - `publish_relocated` over `TransactionStateG<Self>`.
- Behaviour: static dispatch is unchanged. It is a trait-path change only.
- cfg target: mvcc in `addressing.rs` 26 → about 4.
- Effort: 1 d. Fallback: Option A (reorder plus doc table), 0.1 d, NOW.
- Done (branch `research/phase-b2-2026-11-19`, option B): `Addressing` keeps the facts and
  associated types; the 53 hooks are in `CommitAddressing` (14), `ReferenceAddressing` (17),
  `MutatorAddressing` (12), `RecoveryAddressing` (3), and `MvccAddressing: CommitAddressing +
  ReferenceAddressing` (7, `addressing/mvcc.rs`, the only MVCC-gated part). Associated types
  stayed on `Addressing` so `TransactionStateG<A>` and `MvccTerminalCommitState<A>` keep their
  bound. `publish_relocated` hands `TransactionStateG<Self>`; the object-table impl (compiled in
  offset builds too) gets it through `StoreOpaque::transaction_state_for_mode_and_object_table_mut`,
  a downcast that succeeds only for the selected mode. Not done: a `MutatorState` trait on
  `A::Mutator` (the hooks need the state's locks, not just the mutator value). Gates: mvcc
  non-test 338 → 319 (`addressing.rs` 26 → 4).

**B7. Naming pass** (AFTER; last, pure rename)
- Kind: mechanical.
- Renames:
  - trait = bare noun: `TransactionConcurrencyControl` → `ConcurrencyControl`, and the internal
    enum `config::ConcurrencyControl` → `TransactionConcurrencyPolicy` (its public name);
    `TransactionVisibility` → `Visibility`, `SelectedTransactionVisibility` → `SelectedVisibility`;
  - `GC_IN_PLACE_SURVIVORS` → `GC_NONMOVING_SURVIVORS`, and `control_capture.rs:33` `IN_PLACE`
    → `NONMOVING`;
  - `memory_homes_after_commit` → `homes_after_commit`;
  - `collect_persistent_transaction_objects_in_place` → `collect_paged_cycle`.
- After the rename, "in place" means only in-place homes.
- Public API unchanged.
- cfg target: unchanged.
- Effort: 0.5 d.
- Done (branch `research/phase-b2-2026-11-19`): `TransactionConcurrencyControl` →
  `ConcurrencyControl`, `config::ConcurrencyControl` → `TransactionConcurrencyPolicy` (public
  name unchanged); `TransactionVisibility` → `Visibility`, `SelectedTransactionVisibility` →
  `SelectedVisibility`; `memory_homes_after_commit` → `homes_after_commit`;
  `collect_persistent_transaction_objects_in_place` → `collect_paged_cycle`; the `Addressing::MODE`
  alias is gone. `GC_IN_PLACE_SURVIVORS` became `GC_WITNESSES_SURVIVORS` (mirror
  `gc_witnesses_survivors`, `control_capture.rs` `WITNESS_SURVIVORS`), not
  `GC_NONMOVING_SURVIVORS`: NonMoving reclamation (`TransactionGcReclamation::NonMoving`) now
  exists and is a different thing (a runtime choice to skip survivor-moving steps); the fact
  says survivors are certified by a witness where they lie instead of copied. Manuals and the
  in-place design doc use the new names; older dated docs and this audit's body keep the names
  of their snapshot. Golden unchanged. Gates unchanged.

**B8. Manual rewrite to the consolidated interfaces** (AFTER; merges design step 9)
- See §5.2.
- Effort: 1 d.
- Done (branch `research/phase-b8-2026-11-19`, at `9da5ed8d16`):
  - M00 rewritten: one row per component (trait and sub-traits, `KIND` enum, `Selected*`
    alias, implementations, selection), the cfg policy with the remaining gate counts, the
    compatibility matrix as in `components/compatibility.rs` (rules 1–5, the facts each reads,
    where it runs) and the rules kept elsewhere, format identifiers, and a table of the
    deliberate limits with the counter or test that measures each.
  - New M06 (version store): the `VersionStore` facts, hooks and derived constants;
    `HomeVersionStore` (modes, rules, locking, pins, install service); the commit and MVCC
    read sides; the E view; step 7 (`gc_step.rs`, admission, the rule table,
    `RECLAIM_NEEDS_QUIESCENCE`, the `mvcc_snapshot_gc` model, counters); step 8 benchmark
    counters; the three version-store/GC TLA+ suites.
  - M01–M05 corrected to the code: CC facts and the visibility hooks; textbook
    wait-die/wound-wait (waiting, timestamps); step 7 GC admission; `CommitSequence`,
    `MvccCommitSequence`, `CommitRollback` and the MVCC terminal commit (new 2.3.6); the
    current lease rule; rule 5 and NonMoving; in-place compaction (root-record chunks,
    full barrier under MVCC); addressing sub-traits; crash-safe DAX live growth; the
    offset one-Store relocation limit; intrinsics landed. Every §5.1 mismatch is resolved.
  - Line numbers dropped (they drift); files and item names are cited instead. Every
    backticked code name was checked against the tree by a script; the remaining
    unmatched tokens are directory names, sibling-repository paths and placeholders.

**Totals.**
- Phase A is about 2.8 d.
- Phase B is about 6.7 d.
- The minimum for a defensible state is A1–A7 plus B1–B2 plus B8, about 5 d.

---

## 5. Manuals

### 5.1 Mismatches at the snapshot (manual line → code)

| # | Manual | Says | Code |
| --- | --- | --- | --- |
| 1 | M00:8-12, every section header (M01:1, M02:1, …) | describes `51100ce5e6` | snapshot `1cac460b8e` is 83 commits later |
| 2 | M00:16, 23-30 | six families | the version store is unlisted; storage and addressing are merged |
| 3 | M00:32-35 | "cross-component rules are enforced in one place (0.3)" | §2.8: nine places |
| 4 | M00:78; M01:413; M02:176; M02:696; M02:771; M03:121; M03:576 | Undo/Redo require single-version | `logging/mod.rs:495-499` accepts Undo+MVCC |
| 5 | M00:81; M02:179; M02:708; M03:82; M03:126; M03:481; M01:416 | Undo/Redo require Reference | `logging/mod.rs:283-287`, `:320-324` allow all three |
| 6 | M02:66-69 (and `Cargo.toml:184-186`) | the features enable Reference "because in-place homes require it" | it is only the default (`DEFAULT_COLLECTOR`, `:288`, `:325`) |
| 7 | M02:74-104 (trait listing) | `REQUIRED_COLLECTOR`; no `VERSION_STORE`, `ALLOWED_COLLECTORS`, `DEFAULT_COLLECTOR` or `GC_E_VIEW_FROM_STORE`; `finish_after_commit` without `undo` | `logging/mod.rs:73-163`; `vm/libcalls.rs:1378-1386` |
| 8 | M02:114-121 | "the constants are the only place … every production decision reads them" | 144 non-test scheme gates (§3.1) |
| 9 | M02:207 | the drivers "contain no scheme branches" | `vm/libcalls.rs:1607`, `:1623`, `:1626`, `:7932-7959` |
| 10 | M02:219-220 | the MVCC terminal commit "runs only under Zero" | the Undo+MVCC path, `vm/libcalls.rs:2141-2901` |
| 11 | M02:699 | collector row "all / reference / reference" | all three for every scheme |
| 12 | M02:717 | `REQUIRED_COLLECTOR` | removed |
| 13 | M02:821 | the `LoggedDomain`/`HomeDomain` note | fine as history, but now also stale against `VersionStoreKind` |
| 14 | M03:119 | `validate_components` (`T/logging/mod.rs:120`) | `:116`, `:460` |
| 15 | M03:425; M03:575 | in-place stores go `WholeDead → Complete`; "there is no compaction" | `PagedPostmark::InPlaceCompact` (`state.rs:351`, used at `:8091-8098`) |
| 16 | M03:538; M03:575 | test `persistent_gc_preserves_in_place_homes` | does not exist |
| 17 | M03:135-155 | the collector contract | correct, but silent on `validate_gc` → logging and on `Default` → logging |
| 18 | M04:543 | `trait Addressing: 'static` | `'static + Sized + Send + Sync` (`addressing.rs:36`) |
| 19 | M04:546 | `IN_PLACE_LOGGING` "Undo/Redo allowed" | zero readers; the rule tests `MODE` (`logging/mod.rs:500-503`) |
| 20 | M04:555 | `Mutator` "per-transaction write-side state" | "Per-Store mutator state" (`addressing.rs:70`) |
| 21 | M04:559-570 | hook groups | 21 of 54 hooks unlisted; 7 MVCC-gated hooks not mentioned |
| 22 | M04:576 | `state.rs:800` | `state.rs:833` |
| 23 | M04:579-583 | "everything mode-specific … goes through `A::…`"; "`collector.rs` reads `A::RELOCATION`" | 206 non-test offset gates; `collector.rs:199-247` uses `cfg!`; `RELOCATION` unread |
| 24 | M01:94 | `SelectedConcurrencyControl` at `concurrency/mod.rs:118-131` | `:46-59` |
| 25 | M01:181 | facade impl at `:453-527` | `:617` |
| 26 | M01:413-416 | rule rows citing `logging/mod.rs:128-149` | `:490-520` |
| 27 | M02:41 | "the same pattern as the concurrency-control policies" | CC has no identity constant and uses a cfg chain (`config.rs:255-302`) |
| 28 | M05:155-163 | intrinsics table without `__twasm_tx_depth_get/set` | `transaction-sdk/src/marker.rs:28-32` |
| 29 | M05:162-171 | chunk hint **changing**; `CHUNK_HINT` static | landed (`marker.rs:22-26`, `alloc.rs:53-56`) |
| 30 | M05:756-760 | open question: `TRANSACTION_DEPTH` not rolled back | resolved: a wasm32 tglobal (`alloc.rs:78-84`) |
| 31 | M00:107, M00:125 | rust-alloc-hint "in progress" / "fix in progress" | landed |
| 32 | M00:108 | in-place compaction "landing" | landed (`InPlaceCompact`) |
| 33 | all manuals | — | no description of `HomeVersionStore`, pins, the E view through the store, delayed install, `VersionStoreKind`, or the in-place MVCC read path |
| 34 | M02:83 vs code | `REQUIRED_` naming | `DEFAULT_`/`ALLOWED_` |
| 35 | M00:62-66 | "two mechanisms keep a build honest" | also the logging `compile_error!` (`logging/mod.rs:45-51`) and the addressing const assert (`addressing.rs:1171-1183`) |
| 36 | M02:52 | "`CommitSequence` (install and finish hooks)" | it exists only under `not(mvcc)` (`vm/libcalls.rs:1360`); not stated |
| 37 | M03:92 | the default collector for in-place builds is Reference | correct (`DEFAULT_COLLECTOR`), but M03:82 on the same page says "require" |
| 38 | M04:604-626 | "about 595" offset sites | 603 attribute sites (206 non-test); keep the number but cite how it was counted |

### 5.2 Proposed manual structure after consolidation

- **M00 §0.1:** seven rows. Add **Version store**: `VersionStore` trait, `NoVersionStore` /
  `PreImageStore` / `DelayedInstallStore`, selected as `LoggingScheme::VersionStore`. Give
  every row the same columns: trait, identity constant (`KIND`), selected alias, public enum,
  dispatch (build alias, or per-store enum to type for collectors).
- **M00 §0.3:** the compatibility matrix verbatim from `components/compatibility.rs`. Each rule
  names the two facts it combines, for example "in-place homes × MVCC needs
  `VersionStore::SERVES_SNAPSHOTS`". List the setup-boundary rules (`reopen.rs`) and the Cargo
  implications separately.
- **M00 §0.2:** state the cfg policy. A feature may appear only:
  - in a `Selected*` alias;
  - in an `AVAILABLE` constant;
  - on a `mod` declaration of a mode-private module;
  - in `compile_error!`.

  Everything else reads constants. Quote the remaining counts, and the addressing future work.
- **M01:** add the CC facts (`KIND`, `WAITS`, `CERTIFIES_COMMITS`, `VALIDATES_READ_VERSIONS`,
  `READS_EXCLUDE_COMMITTER`) and the visibility facts (`KIND`, `MULTIVERSION`). Say plainly that
  the visibility trait covers reads, and the MVCC commit side is a build-time driver (future
  work: a `CommitDriver` interface).
- **M02:** the trait listing as it is after A5/A6/B2/B3: the constants, `type VersionStore`, the
  full `CommitSequence` (five steps) and `MvccCommitSequence`. Replace "no scheme branches" with
  a statement the code supports, and cite the cfg count.
- **New M02b or M03 §3.x, "Version store":**
  - the `HomeVersionStore` data structure and its two modes;
  - pins (snapshot horizon, GC E pin);
  - the E view;
  - delayed install and the install service;
  - the lock order (`home_versions.rs:22-30`);
  - the TLA+ models;
  - the `VersionStore` facade and derived constants.
- **M03:** collector constants with `MOVING`/`RECOVERY_FORMAT` derived from `Addressing`; the
  `manifest_code` table; the `InPlaceCompact` postmark; in-place collectors (all three
  supported, with the E view through the version store).
- **M04 §4.5:** the addressing trait as sub-traits (or the reordered single trait), a hook table
  generated from the source, and the dead items removed.
- **M05:** the intrinsics table with `__twasm_tx_depth_*`, chunk hint landed, open question 1
  closed.

---

## 6. Recorded future work (deliberately not done)

1. **Both addressing modes in one binary.** M04:614-626 already records this. It needs the
   ~8,400-line alias-typed `impl TransactionState` (`state.rs:1622-10000`) made generic over
   `A`, `vm/table.rs` chosen by `A::KIND`, and the test fixtures parameterised. P14 was
   reverted after 30–45 remaining errors. It accounts for most of the 141 offset statement
   gates (§3.3) and the 263 `gc-offset-moving` gates. The direct-offset work is concluded
   (memory: do not reopen unprompted).
2. **ABI unification (always-`u64` `txref`).** This changes generated code and is deliberately
   not done (M04:625-626). Keep `Tunables::transaction_addressing` as the ABI identity.
3. **A visibility `CommitDriver` interface.** The 143 MVCC statement gates in `state.rs` and
   `vm/libcalls.rs` are the MVCC terminal commit inlined into shared files. Moving them into
   mode modules is large and touches the files 6b/7 edit. B3 covers the in-place part only.
4. **Splitting `HomeVersionStore` per mode.** It is not recommended (§2.7): the TLA+ model maps
   to one structure.
5. **Public enum renames for suffix uniformity** (`…Policy` / `…Mode` / `…Scheme`). Not worth
   the API churn.
6. **Storage as one trait.** The four-layer stack is honest and documented. Unifying the two
   persistence-mode enums (`TMemoryPersistenceMode`, `PersistenceMode`) is a small optional
   tidy.
7. **The pre-existing 34–45 lib warnings per row.** These are not interface problems, but worth
   a clean-up commit before the tag.

---

## Appendix A. Gate counting script

Save it as `cfgscan.py` and run `python3 -I cfgscan.py <repo-root> <feature1,feature2,…>`. It
prints JSON, one entry per attribute or `cfg!` site: file, line, kind, normalised expression,
the following item, and a test flag. Add the filter `re.search(r'\btest\b', expr)` and the
`/benchmark/` and `test_support` path rule to reproduce the "non-test" numbers above.

```python
import os, re, sys, json
root = sys.argv[1]; feats = sys.argv[2].split(',')
out = []; attr_re = re.compile(r'(#!?\[\s*cfg(?:_attr)?\s*\(|cfg!\s*\()')
for dp, dn, fns in os.walk(os.path.join(root, 'crates')):
    if '/target' in dp: continue
    for fn in fns:
        if not fn.endswith('.rs'): continue
        p = os.path.join(dp, fn); rel = os.path.relpath(p, root)
        src = open(p, encoding='utf-8', errors='replace').read()
        test_mod_starts = [m.start() for m in re.finditer(r'#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*mod\s+\w+\s*\{', src)]
        test_file = bool(re.search(r'(^|/)(tests?|[a-z_]*_tests?)(\.rs|/)', rel)) or re.search(r'tests?\.rs$', rel) is not None
        for m in attr_re.finditer(src):
            i = m.end(); depth = 1
            while i < len(src) and depth:
                depth += {'(': 1, ')': -1}.get(src[i], 0); i += 1
            expr = src[m.start():i]
            if not any(f'"{f}"' in expr for f in feats): continue
            after = src[src.find(']', i-1)+1:][:400] if expr.startswith('#') else src[i:i+200]
            item = next((l.strip()[:140] for l in after.split('\n') if l.strip() and not l.strip().startswith(('//', '#['))), '')
            out.append(dict(file=rel, line=src.count('\n', 0, m.start())+1,
                kind='inner' if expr.startswith('#!') else 'cfg_attr' if 'cfg_attr' in expr[:12] else 'cfg!' if expr.startswith('cfg!') else 'cfg',
                expr=re.sub(r'\s+', ' ', expr), item=item,
                test=bool(test_file or any(s < m.start() for s in test_mod_starts) or 'ignore' in expr)))
json.dump(out, sys.stdout, indent=0)
```
