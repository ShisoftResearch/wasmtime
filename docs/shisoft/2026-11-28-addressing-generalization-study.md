# Addressing interface generalization: study (2026-11-28)

Read-only design study on main line f0ab1d38fb, answering the author's question: can the addressing interface
be more general, so that it does not specialise to other components? No code was changed. The
decision on which steps to take, and when, is the author's.

Base: `research/interface-consolidation-2026-11-19` @ `f0ab1d38fb`. Paths below are relative to `crates/wasmtime/src/runtime/transaction/` unless they say otherwise. Counts are code lines outside `addressing/` with comments excluded, from grep. Where my numbers differ from the brief's I say so.

### Short answer
Yes, the interface can be made more general, and most of the change is cheaper than it looks:
- Every consumer reaches the provided types through `Selected*` aliases. `<_ as Addressing>::{Gc, MovingEpoch, Commit, Recovery}` is named in only 8 places outside the trait and its two impls:
- `gc_format.rs:326`, `moving_epoch.rs:268`, `addressing.rs:1505,1511`;
- `components.rs:60,71`;
- `state/mvcc_commit.rs:118,120`;
- `survivor_proof`, `addressing.rs:1035`.
- So taking those types off `Addressing` is a type-level edit of about 10–30 lines each. The 35 `SelectedCommitStaging` uses (8 files) and the 52 `SelectedGcFormat` uses (25 files) do not change.
- The expensive part is the back-reference. `TransactionStateG<..::Components>` appears in about 102 hook signature lines: addressing.rs 34, offset.rs 33, commit_staging.rs 24, mvcc.rs 9, recovery_staging.rs 2, plus 7 in `state/table_mutator.rs`. Several of those hooks are hot.

One finding reframes the question. The prior study (`docs/shisoft/2026-11-21-addressing-interface-study/README.md` §1.4) chose a hub: "Addressing ... names one provided type per neighbouring protocol, as `Addressing::MovingEpoch` and `Visibility::State` already do". Those are opposite patterns:
- `MovingEpoch` is addressing naming the GC.
- `Visibility::State<A>` (`visibility.rs:211`) is the visibility being parameterised by addressing.

The re-homing put each neighbour's hooks into a type of its own, but left addressing naming every one of those types. The dependency direction never changed.

---

### 1. Usage map

Class: **F** = an addressing fact; **P** = another component's policy expressed in addressing; **M** = a mechanism (no meaning of its own).

**`Addressing` (addressing.rs:348–457)**

| Member | Used by (component) | Where | Class |
|---|---|---|---|
| `KIND` :357 | build report; codegen ABI; GC recovery identity; host API | components.rs:115, config.rs:2757, collector.rs:209 (`manifest_code`), values.rs:90 | F (identity). values.rs:90 branches on `== PersistentOffset` where the real fact is `TAGS_EXTERN_BRIDGE` |
| (`SELECTED_IS_OFFSET`, derived :1562) | GC copy, guest libcalls, recovery, region install | 93 uses in 23 files: gc_copy/* about 41, vm/libcalls.rs 16, recovery about 14, region_runtime/recovered_install.rs 7 | the coarse escape hatch: an identity branch used instead of a fact. A separate job; see 4 |
| `MUTABLE_HOMES` :370 | compatibility rule 2 (logging) | components.rs:40 → compatibility.rs:78 | F (true for both modes) |
| `OUT_OF_PLACE_HISTORY_IN_RECORDS` :388 | logging × addressing derived facts; promotion/GC rule B; GC seal | derived.rs:38,45; direct_chain/counters.rs:15; asserted equal to `GC_CHAIN_MEMBERS` at :1526. Direct: 6 lines in 3 files; transitively `IMMUTABLE_VERSION_RECORDS` 17 uses in 6 files and `RULE_B` 14 in 4 | F, inherently cross-cutting |
| `ROOT_SLOT_BYTES` :396 | recovery | vm/memory/tmemory/recovery.rs:1427 | F (durable reference codec) |
| `Components` :403 | every state-taking hook signature | bundle.rs:67,120; table_mutator.rs:575–627 | M (back-reference) |
| `Ref` :408 | everyone | `SelectedRef` 47 lines in 12 files | core |
| `Mutator` :415 | the state | state.rs:685 | core-adjacent (the read cache) |
| `StateExt` :421 | offsets' commit staging and extern memo | state.rs:735. Contents (state/direct_refs.rs:11–25): 4 of 5 fields are commit staging (quarantine admission, chain publication, chain bases, source pins); 1 is the exception-payload memo | P (commit + extern) |
| `Commit` :433 | commit pipeline (M02); MVCC state | `SelectedCommitStaging` 35 lines in 8 files: vm/libcalls.rs 10, mvcc_commit.rs 9, state.rs 8, single_version_commit.rs 4, state/mvcc_commit.rs 3. `MvccState<A>` reads `A::Commit::{Prepared, Admission}` (state/mvcc_commit.rs:118,120) | P. The bound `+ VisibilityCommitStaging` is MVCC's requirement placed in addressing |
| `Recovery` :440 | store open (recovery) | `SelectedRecoveryStaging` 5 lines in 3 files (store.rs plus measurement tests) | P |
| `Gc` :448 | persistent GC (M03), compatibility, derived facts | `SelectedGcFormat` 52 lines in 25 files. Reads: `GC_MOVING_EPOCH` 15, `GC_COPIES_SURVIVORS` 9, `survivor_proof` 8, `GC_CHAIN_MEMBERS` 4, the magics/tag/class count 1 each | P (format bytes); the survivor facts are F-derived |
| `MovingEpoch` :456 | GC moving epoch | `SelectedMovingEpoch` 4 lines + `SelectedCaptureMoves` 10 lines in about 6 files (persist/gc_control/moving.rs, state/control_capture*.rs, control_initialization.rs, recovery/control/semantic.rs) | P |

**`RefWord`**

| Member | Used by | Where | Class |
|---|---|---|---|
| `NAMES_PERSISTENT` | MVCC snapshot validation; tests | mvcc/domains.rs:1676 | F |
| `TAGS_EXTERN_BRIDGE` | MVCC; guest libcalls | domains.rs:1677, vm/libcalls.rs:8340 | F |

**`ReferenceAddressing` (:489)** is all core:
- The codec: `classify_ref` (libcalls 3, promotion.rs 3, mvcc/domains.rs 1, mvcc_commit.rs 2), `encode_volatile` (state.rs, libcalls), `encode_extern` / `extern_bridge_handle` (store.rs), `detached_volatile_handle` (libcalls), `decode_root_slot` (recovery.rs ×2, nonobject_metadata/validation.rs), `is_persistent_ref` (libcalls), `names_no_object` (durable_ref.rs).
- Resolution: `cached_identity` (state.rs ×2, persist/direct_address.rs ×2), `persistent_reference_for_object` and `object_id_for_ref` (state.rs), `live_ref_value` (libcalls).
- One wart: `decode_root_slot` returns the offset-only `PersistentDirectRef` (:615). That is why recovery.rs:1429 branches on `SELECTED_IS_OFFSET` and decodes table slots inline (`raw - 1`) instead of calling the hook.

**`ExternAddressing` (:689)** is the Store's and guest interface's policy for a representation fact (a bridge word of its own). By hook:
- `extern_ref_value`: snapshot values in libcalls (logging/MVCC snapshots).
- `extern_raw_for_identity`: libcalls ×3 (MVCC snapshot materialization).
- `refresh_extern_bindings`: libcalls (persistent table snapshot).
- `prune_extern_roots`: store/gc.rs (the Store's volatile GC).
- `extern_native_raw`: libcalls ×2, mvcc_commit.rs ×2.
- `register_durable_extern`: store.rs (public API).
- `exception_payload_word` / `exception_payload_ref`: libcalls (guest exceptions).
- `EXCEPTION_PAYLOAD_CONVERTS`: tests plus the environ mirror. It is F, implied by `NAMES_PERSISTENT`.
- `MvccExternAddressing` (mvcc.rs:124): mvcc_commit.rs ×6, libcalls ×5. This is MVCC × Store.

**`MutatorAddressing` (:813)** is a core cache whose lifecycle events come from other components:
- `set_mutator_enabled`, through the state/mutator.rs wrappers: func.rs 5, fiber.rs 4, store.rs 2, libcalls 5, traphandlers.rs 1. These are guest boundaries.
- `suppress_mutator`: commit begin (state.rs, libcalls).
- `suspend` / `retain` / `resume`: the libcalls poll (guest safepoints).
- `invalidate`: region runtime or log install, `clear_active`.
- `bump` / `reset`: the workspace lifecycle.
- `take_read_backoff` / `restore_read_backoff` (state.rs:10115,10147) are P (visibility's `READ_WITNESSES`). The table's cache already names `SelectedVisibility` directly (table_mutator.rs:38).
- The table's hooks touch only `mutator`, `active`, `terminal_commit_active` and `shared_region_runtime` (table_mutator.rs:157–252). The offsets' also touch `durable_log` (direct_mutator.rs:1145–1181).

**`ObjectAccessAddressing` (:946)** is core: the libcalls builtins, plus `read_cached_object` from `read_object_request` in state.rs. A live leak is in flight: `feat/zero-offset-gate-2026-11-28` adds `read_durable_object`. Its offset body tests `SelectedVisibility::MULTIVERSION` and `SelectedLoggingScheme::IN_PLACE_OBJECTS`, which is visibility × logging policy inside an addressing impl.

**`HomeAddressing` (:1070)**

| Member | Used by | Where | Class |
|---|---|---|---|
| `Key` | version store | home_versions.rs:819 | F (what stably names a home) |
| `writes_home_in_place` | logging | state.rs, state/mvcc_commit.rs | P conditioned on a fact |
| `validate_home_frame` | in-place logging's storage check | persist.rs | P |
| `finalize_home_updates` | logging | single_version_commit.rs, mvcc_commit_sequence.rs | P (durable reference encoding for a commit artefact) |

**Staging and format traits** (`addressing/*.rs`) are wholly P:
- `CommitStaging`: 14 hooks plus 4 types.
- `MvccCommitStaging`: 5 hooks.
- `RecoveryStaging`: 2 hooks plus 1 type.
- `GcRecordFormat`: 8 consts plus 1 fn.

They use `Self::Addressing` only to name the state type (commit_staging.rs and recovery_staging.rs have no other use). Every offset hook body is a one-line delegation to a `TransactionState` method in `state/direct_*`, so the trait impls are a dispatch shell and the mode code would not move.

---

### 2. The core

```rust
/// What a persistent reference word names in one mode, the layout facts other
/// components may read, and the mode's per-Store read cache. Names no other
/// component. A component that behaves per mode keys its own trait on the mode
/// type (`impl GcFormatOf for M`) or takes the mode as a parameter
/// (`Visibility::State<A>`).
pub(crate) trait Addressing: 'static + Sized + Send + Sync + Debug {
  /// Identity; mirrored by `TransactionAddressingMode`.
  const KIND: TransactionAddressingMode;
  /// Fact: a published record may be an object's home and be overwritten in place.
  const MUTABLE_HOMES: bool;
  /// Fact: a version published out of place leaves the version it replaces as
  /// an addressable record (words name records, not identities).
  const OUT_OF_PLACE_HISTORY_IN_RECORDS: bool;
  /// Fact of the durable reference codec: width of one durable root slot.
  const ROOT_SLOT_BYTES: usize;
  /// The reference word: its ABI bits and the facts `NAMES_PERSISTENT`, `TAGS_EXTERN_BRIDGE`.
  type Ref: RefWord;
  /// What stably names an object's home location (`ObjectId`, `DirectHomeKey`).
  /// Plain bounds: the version store implements `HomeKey` for it.
  type HomeName: Copy + Eq + Ord + core::hash::Hash + Debug + Send + Sync + 'static;
  /// The per-Store cache of resolution and read facts.
  type Mutator: Default + Send + Debug;
}

/// Representation, classification and resolution of words (unchanged members).
pub(crate) trait ReferenceAddressing: Addressing {
  fn classify_ref(raw: Self::Ref) -> Result<RefClass>;
  /* is_persistent_ref, names_no_object (provided); encode_volatile, encode_extern,
     extern_bridge_handle, detached_volatile_handle, decode_root_slot */
  /// Resolution against the transaction state.
  fn object_id_for_ref(state: &TransactionState, objects: &ObjectTable, raw: Self::Ref) -> Result<ObjectId>;
  /* cached_identity, persistent_reference_for_object, live_ref_value (provided when !NAMES_PERSISTENT) */
}

/// The cache's lifecycle, on only what it reads.
pub(crate) struct MutatorCx<'a, M> {
  pub mutator: &'a std::sync::Mutex<M>,
  pub transaction_active: bool,
  pub terminal_commit_active: bool,
  pub region: Option<&'a TransactionRegionRuntime>,
  pub log: &'a TxDurableLog, // offsets: direct_user_address_space
}
pub(crate) trait MutatorAddressing: Addressing {
  fn set_mutator_enabled(cx: MutatorCx<'_, Self::Mutator>, enabled: bool) -> bool;
  /* suppress, suspend/retain/resume segment, invalidate, bump/reset workspace, 2 test hooks */
}

/// Object bytes at a resolved location (selected mode only; unchanged members).
pub(crate) trait ObjectAccessAddressing: ReferenceAddressing {
  fn read_field(state: &mut TransactionState, objects: &mut ObjectTable, raw: Self::Ref, read: ObjectRead) -> Result<ObjectFieldRead>;
  /* prepare_write_source, read_array_len, copy_array_range, read_cached_object */
}
```

What leaves the core: `Components`, `StateExt`, `Commit`, `Recovery`, `Gc`, `MovingEpoch`, all of `ExternAddressing`, `HomeAddressing` (apart from its key, which becomes `HomeName`), the read back-off, and both `Visibility*` cfg aliases.

---

### 3. Moving the rest out

**(a) `VisibilityAddressing` / `VisibilityCommitStaging`** (the cfg_select at addressing.rs:72–152, 81 lines)
- Delete them. Drop them from the `Commit` bound (:433) and from `CompleteAddressing` (:1159).
- In addressing/mvcc.rs, which is compiled only in MVCC builds, add `const _: () = assert_mvcc_hooks::<ObjectTableAddressing>()`, the same for the selected mode, and the same for `SelectedCommitStaging`.
- Nothing generic relies on the bound: MVCC calls `SelectedCommitStaging::committed_targets` etc. on a concrete type, and `vm/libcalls/mvcc_commit.rs` is `#[cfg(feature = "transaction-mvcc")]` (libcalls.rs:62).
- Bounds only, so no codegen change, and no new cfg.

**(b) GC format and moving epoch: a keyed trait owned by the GC.**
- `trait GcFormatOf: Addressing { type Format: GcRecordFormat; type MovingEpoch: GcMovingEpoch; }`, with `impl GcFormatOf for ObjectTableAddressing` in gc_format.rs and the offsets' impl in offset.rs.
- `SelectedGcFormat` and `SelectedMovingEpoch` become projections of it; `survivor_proof<A: GcFormatOf>`; the mirrors at components.rs:60,71 change.
- Why a keyed trait and not `type Format<A>`: the GC has no build-selected type to hang a generic associated type on (`PersistentCollector` is chosen per store at run time). A generic associated type fits only where the component has its own variant and uses `A` generically, as `MvccState<A>` does.
- Several survivor facts are F-derived and can be pinned as such: `GC_CHAIN_MEMBERS == OUT_OF_PLACE_HISTORY_IN_RECORDS` (already asserted at :1526), and `GC_COPIES_SURVIVORS ⇒ !NAMES_PERSISTENT` (new assert). `GC_MOVING_EPOCH` is GC policy and stays the GC's.
- The magics are per-mode format identifiers and stay in the format.

**(c) Commit and recovery staging: one keyed trait owned by publication (M02).**
- `trait PublicationStaging: Addressing { type Commit: CommitStaging; type Recovery: RecoveryStaging; }`. One trait suffices because recovery staging rebuilds the chain index that commit staging maintains.
- The aliases become projections of it.
- `MvccState<A>` reads `<A as PublicationStaging>::Commit`, and the generic associated type bound becomes `type State<A: PublicationStaging>`. That keeps the generic arguments, so mangled names do not change.
- Later, and more precisely: `type State<S: CommitStaging>`, so visibility depends on staging rather than on addressing. This changes the MVCC symbols.
- Later still: hooks take `&mut TransactionState` instead of the projection. `NoCommitStaging<A>` then loses its parameter, and `StateExt` becomes `CommitStaging::State`.
- Not a fact switch: the staging is offset-specific code forced by the layout (newly published objects get physical words). A per-(component, mode) impl is the honest end state.

**(d) Extern bridge: `ExternBridge: ReferenceAddressing`, owned by the Store / guest interface (M05).**
- It takes the 8 `&mut StoreOpaque` hooks and the two MVCC ones (`MvccExternBridge`); impls stay where they are.
- `EXCEPTION_PAYLOAD_CONVERTS` stays on it, because codegen mirrors it. Add `assert!(NAMES_PERSISTENT ⇒ EXCEPTION_PAYLOAD_CONVERTS)`.
- It is not exactly derivable: the reason is "the payload holds a stable 32-bit name". A 64-bit non-relocating word would also convert.
- `encode_extern` and `extern_bridge_handle` stay in the core codec.

**(e) Homes.**
- `Key` moves to the core as `HomeName` with plain bounds. `HomeKey` impls already live in home_versions.rs:188,247.
- The 3 hooks become `InPlaceHomes: Addressing`, owned by logging / the version store (M02/M06).
- `writes_home_in_place` is inherent coupling: whether a home after-image can name an object published in the same commit depends on whether the mode can finalize images. Keep it a hook; a fact would be contrived.

**(f) The back-reference.** `Components` exists so that the object table's hooks type-check in offset builds. `TransactionStateG<K>` is generic in name only: 3 generic impl blocks (state.rs:1135, state/mutator.rs:6, state/table_mutator.rs:140) against 30 concrete `impl TransactionState` blocks.

Hooks that touch only shared state can take the concrete `TransactionState`. The table's non-trivial body is `object_id_for_volatile_handle`, which is generic over K; the rest are provided no-ops. Hooks that touch the mode's own fields (the mutator) are why the bundle is needed.

With `MutatorCx<Self::Mutator>` plus concrete `TransactionState`, the following go away:
- `type Components`;
- the `Addressing<Components = Self>` equality loop (bundle.rs:67,120);
- `ReadBackoffOf<Self::Components>`.

The bundle keeps `Addressing + MutatorAddressing`. Caveat: a concrete alias in trait signatures removes the `TransactionComponents` edge from the figure, but the hooks still see the whole state. Only `MutatorCx` is a real narrowing, so I would not claim more than that.

Rejected alternative: hooks generic over `K: TransactionComponents<Addressing = Self>`. The offsets' bodies call `TransactionState`-only methods, and generic bodies would be instantiated in callers' codegen units.

**Orphan rule, coherence and recursion**
- Everything is in one crate, so the orphan rule does not apply.
- Avoid blanket default impls (`impl<A> GcFormatOf for A`): they need specialization. Write the 2 impls per keyed trait.
- Removing `Components` removes the only mutual recursion.
- One thing to check with a toy first (I believe it is fine but have not verified it): `&mut TransactionState` inside the `CommitStaging` signatures while the bundle requires `PublicationStaging`. Well-formedness would be proved for concrete types, and no struct holds itself.

**Codegen**
- (a), (b) and the alias form of (c) change no function bodies or mono items. Consts fold the same, and the zero-sized types (`!`, `NoCommitStaging`, `()`) are unchanged.
- Renaming or moving a trait changes mangled symbol paths. That can perturb function order, and M04 records a 6–8% Selene loss from a layout shift (04-storage-and-addressing.md:1150–1160).
- So: keep trait names and modules for the pre-freeze steps and move ownership in the reference only, by editing `GROUPS` in scripts/interface-reference/common.py:106–147. Membership there is a list of names, not a file path. Verify each step with the per-function disassembly comparison the re-homing used.
- `MutatorCx` changes the hook ABI on every host↔Wasm boundary, so it needs a Selene A/B on Zero.

---

### 4. Feasibility and cost (line counts are estimates)

| Step | Files | Lines | Risk | When |
|---|---|---|---|---|
| 1. (a) MVCC hooks off addressing | addressing.rs, mvcc.rs, M04/M00, common.py, build.sh `TRAITS` (−2) | about −80 net | none (bounds) | pre-freeze |
| 2. (b) `GcFormatOf` | gc_format.rs, moving_epoch.rs, addressing.rs, offset.rs, components.rs, compatibility/tests.rs | about 60 | none expected; diff | pre-freeze |
| 3. (c) `PublicationStaging`, alias form | addressing.rs, offset.rs, bundle.rs, visibility.rs, mvcc/visibility.rs, single_version.rs, state/mvcc_commit.rs | about 50 | none expected; diff the MVCC builds | pre-freeze, after offset.rs settles |
| 4. Fact fixes: values.rs:90 → `TAGS_EXTERN_BRIDGE`; `read_durable_object`'s condition → caller | values.rs, state.rs, offset.rs | about 20 | consts; fold identically | with or after the gate merge |
| 5. (d) `ExternBridge` | addressing.rs, offset.rs, mvcc.rs, 5 caller files | about 80 | symbol renames → layout | post-freeze |
| 6. (e) `InPlaceHomes` + `HomeName` | addressing.rs, offset.rs, home_versions.rs, 6 caller files | about 60 | symbol renames; Undo/Redo | post-freeze |
| 7. (f) `MutatorCx`, concrete state, drop `Components` | addressing.rs, offset.rs, commit_staging.rs, recovery_staging.rs, mvcc.rs, state/mutator.rs, table_mutator.rs, direct_mutator.rs, bundle.rs | about 250 (102 signature lines) | hot path; A/B | post-freeze |
| 8. `StateExt` → `CommitStaging::State`; `decode_root_slot` mode-neutral so recovery.rs:1429 loses its branch | state.rs, direct_refs.rs (23 `.ext.` uses), recovery.rs | about 60 | offset layout; recovery codegen in table builds | post-freeze, optional |

Each step compiles and tests alone, in this order.

**Leave as is, and why:**
- The read back-off inside the table cache. It is checked in `eligible()` (table_mutator.rs:94) on the warm table read path, so moving it costs hot-path risk for little gain.
- The three bailing stubs, for the layout reason recorded in M04.
- The 93 `SELECTED_IS_OFFSET` branches and 442 `transaction-address-offset` gates (111 files). Turning those into facts is a separate, larger project that this trait refactor does not touch.

**Where the coupling is inherent, so a fact is the end state:**
- `OUT_OF_PLACE_HISTORY_IN_RECORDS`: MVCC history location, GC chain members, rule B.
- `NAMES_PERSISTENT`: GC cannot copy survivors; payload conversion.
- `MUTABLE_HOMES`.
- `HomeName`.
- `components/derived.rs` already shows the right pattern: components combine their own facts with addressing facts.

**Where it is inherent but code-shaped, so a per-(component, mode) impl is the end state:** commit and recovery staging, the extern bridge and the home hooks.

Minor finding: `TransactionAddressingMode::out_of_place_history_in_records()` has no reader except its assertion (addressing.rs:1521).

---

### 5. Thesis framing

The generator draws edges from supertraits, associated-type bounds, generic-associated-type bounds and trait bounds in fn signatures (gen_graphs.py:300–318). The whole-state parameter is invisible to it because it is a struct.

- **Today:** Addressing points outward to `GcMovingEpoch`, `HomeKey` and `TransactionComponents`, and `Visibility` names it. Commit and recovery staging and the GC format sit inside the Addressing component (15 traits, common.py:126–129), so the figure hides the coupling.
- **After steps 1–3:**
- `CommitStaging`, `MvccCommitStaging`, `RecoveryStaging` and `PublicationStaging` join "log".
- `GcRecordFormat` and `GcFormatOf` join "gc" or "move".
- The Addressing "Connects to" band shows only incoming dashed edges ("used as supertrait by" `GcFormatOf`, `PublicationStaging`; "used as Addressing by" `TransactionComponents`; "bound of State<A> by" `Visibility`), plus `HomeKey` until step 6.
- **After steps 5–7:** no outgoing edges at all.
- Trait count: steps 1–3 are net 0 (−2 `Visibility*`, +2 keyed traits), staying at 42.
- What a reviewer sees: addressing is a leaf of a dependency graph with no cycles. Each component owns its per-mode protocol and is keyed by the mode, and the checklist (`CompleteMode`, in components/) lives at the composition root, where naming every component is legitimate.

---

### 6. Recommendation
Do it partially:
- **Before the freeze:** steps 1–3, after the gate, MVCC-coordinator and record-batch branches merge. `feat/zero-offset-gate-2026-11-28` touches offset.rs (+47 lines around `DirectCommitStaging` and `ObjectAccessAddressing`), state/direct_refs.rs (+131) and table_mutator.rs. These steps are type-level, need no A/B if the disassembly diff is empty, and remove the clearest "addressing knows component X" members.
- **When that branch lands:** step 4.
- **After the freeze, each with a disassembly diff and a Selene A/B on Zero:** steps 5–7. One caveat: under the 2026-11-24 reduction rule (M00 0.8), the author accepted layout shifts without an A/B. You need to decide whether that rule or "Zero must not get slower" governs here.
- Step 8 is optional. The rest stays as listed in 4.

**Things I did not verify:**
- That rustc accepts concrete `TransactionState` in the staging signatures under the new bundle bound (build a toy first).
- Whether moving a trait definition changes function order in the binary.

### Critical files for implementation
- crates/wasmtime/src/runtime/transaction/addressing.rs
- crates/wasmtime/src/runtime/transaction/addressing/offset.rs
- crates/wasmtime/src/runtime/transaction/addressing/commit_staging.rs
- crates/wasmtime/src/runtime/transaction/addressing/gc_format.rs
- crates/wasmtime/src/runtime/transaction/components/bundle.rs
- also: crates/wasmtime/src/runtime/transaction/state/mvcc_commit.rs, crates/wasmtime/src/runtime/transaction/visibility.rs, scripts/interface-reference/common.py
