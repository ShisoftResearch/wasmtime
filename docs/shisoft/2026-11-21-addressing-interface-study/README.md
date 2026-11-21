# The addressing interface: diagnosis, Rust features, and other languages

Date: 2026-11-21. Source read: worktree `.worktrees/interface-cons-2026-11-19` at `0792512e5a` (paths are relative to `crates/wasmtime/src/runtime/` unless they start with a top-level directory). Examples are in `rust/` and `virgil/` beside this file, each with a `run.sh`. Research only: no repository code was changed.

**Toolchain caveat.** `nightly-2026-07-03` is not installed on the machine where this was written (`rustup toolchain list` shows `nightly-2026-04-03`, `nightly-2026-09-01`, `nightly-2026-09-02`). Every Rust example was compiled with both `nightly-2026-04-03` (rustc 1.96) and `nightly-2026-09-02` (rustc 1.100), which bracket the project's toolchain; disagreements are noted. No stable toolchain is installed either, so "stable" below means "needs no `#![feature]`", compiled with a nightly compiler.

## Summary of recommendations

1. **The number of traits is not the problem; ownership is.** Only about a third of the 89 members describe what a reference word means. The rest are five other components' protocols that vary with the reference format and were filed under addressing because offset mode needed a hook there. The sub-trait split groups them by caller, and no code relies on the split.
2. **Target shape: addressing provides protocol types, other components consume them**, as `Addressing::MovingEpoch` and `Visibility::State` already do. Addressing proper becomes 4 traits with 32 members; six provided protocols (commit staging, extern bridge, GC record format, homes, recovery staging, mutator) hold the other 63. The declaration count goes from 89 to 95 and the trait count from 8 to 10, so this is not a reduction. What it buys: each trait has one owner and one consumer, a mode with no staging picks a shared `No…` type instead of writing about 35 no-op hooks, and GC code can be generic over a record format alone.
3. **If only three things are done before the freeze**, do these, all cold-path or compile-time only:
   - Move the 8 GC consts, `MovingEpoch` and `validate_survivor_witness` to a `GcRecordFormat` type (`type Gc`).
   - Move commit staging (14 hooks, 4 associated types, 5 MVCC hooks) to `type Commit` with a shared `NoCommitStaging`.
   - Resolve `RefBits`, which has zero uses: delete it or make it the word type the hooks take.

   Leave `ObjectAccessAddressing`, `MutatorAddressing` and `classify_ref` untouched: they are hot, and earlier measurements show codegen there is sensitive to placement.
4. **Do not merge into four traits.** Because nothing bounds on the sub-traits, the merge is cosmetic. It also cannot reach four without stubs or `cfg` on methods, since `ObjectAccessAddressing` is implemented only for the selected mode and `MvccAddressing` is feature-gated.
5. **Rust features: use the stable ones.** An associated-type bound on the bundle (removes the one `where K::Addressing: MutatorAddressing`), `#[diagnostic::on_unimplemented]` on the selected-only trait, inline `const { assert!(…) }` for rules, and `#[repr(transparent)]` word newtypes. Of the nightly features only `associated_type_defaults` and `impl_trait_in_assoc_type` are low-risk, and both are small conveniences. `const trait` and `min_generic_const_args` would make facts more checkable, but both changed syntax or behaviour between April and September 2026. Avoid specialization, `fn_delegation` and a const-generic mode.
6. **Virgil can express the interface with static dispatch in two ways**, both compiled and inspected here:
   - File-set selection of a same-named `component` (what Wizard's `Target` does).
   - A class of function fields parameterized by the associated types, with one instance per type instantiation.

   The second is signature-checked, but it silently becomes an indirect call when two modes share type arguments; a phantom mode type parameter fixes that. Aeneas did not inline the direct call at `-O2` or `-O3`, so hot hooks need `-inline=`.

---

## Part 1. Diagnosis

### 1.1 What the interface is today

`transaction/addressing.rs` and `addressing/mvcc.rs` declare 8 traits with 14 consts, 11 associated types and 64 functions, 89 members in all.

| Trait | consts | types | fns |
|---|---|---|---|
| `Addressing` | 14 | 11 | 0 |
| `CommitAddressing` | | | 14 |
| `ReferenceAddressing` | | | 19 |
| `MutatorAddressing` | | | 12 |
| `ObjectAccessAddressing` (selected mode only) | | | 5 |
| `RecoveryAddressing` | | | 4 |
| `HomeAddressing` | | | 3 |
| `MvccAddressing: CommitAddressing + ReferenceAddressing` | | | 7 |

Counting call sites of every member by file:

- **Each sub-trait is a caller's view.**
  - `CommitAddressing` is called from `vm/libcalls.rs`, `vm/libcalls/{single_version,mvcc}_commit.rs` and the publish path in `transaction/state.rs`.
  - `MutatorAddressing` is called only from `state/mutator.rs` (10 hooks) and `state.rs` (the two read-backoff hooks).
  - `ObjectAccessAddressing` is called from `vm/libcalls.rs` (4 hooks) and `state.rs` (1).
  - `MvccAddressing` is called from `vm/libcalls/mvcc_commit.rs`, `vm/libcalls.rs` and `state/mvcc_commit.rs`.
- **Nothing depends on the split.** The only generic bound on a sub-trait is `state/mutator.rs` (`K::Addressing: MutatorAddressing`). Other generic uses bound on `Addressing` alone: `survivor_proof<A>`, `Visibility::State<A>`, `MvccState<A>`, `BuildComponents<A>`.
- **Three associated types are never named outside the impls**: `Targets`, `PublicationPlan` and `RecoveredInstall` each pass between two hooks of the same mode. `RefBits` has zero uses anywhere. The hooks take `wasmtime_environ::TransactionRefBits`, a cfg alias (`u64` with `transaction-address-offset`, `u32` without, `crates/environ/src/types.rs`), or a bare `u64`.
- **Most of the object table's implementation is "nothing here".** In `impl … for ObjectTableAddressing`:
  - 12 of 14 commit hooks are `Ok(())` or `Ok(None)`; the other two pass through.
  - 5 of 7 MVCC hooks are no-ops and 2 `bail!`.
  - 3 of 4 recovery hooks are no-op, `bail!` or the default.
  - 2 of 3 home hooks are the default.
  - 9 of 19 reference hooks are constant, no-op or `bail!`.
  - 6 of its 11 associated types are `()`.

  That is about 35 hooks whose only content is "offset mode does something here".
- **The traits do not contain the mode.** `feature = "transaction-address-offset"` appears 460 times under `crates/wasmtime/src` (37 in `transaction/persist.rs`, 25 in `vm/table.rs`, 12 in `vm/libcalls.rs`), and `SELECTED_IS_OFFSET` appears 99 times (16 in `vm/libcalls.rs`, 36 across `persist/gc_copy*`). Many of the 460 are in tests and mode-private modules; they were not classified.

### 1.2 Is it a real design problem?

Yes, but the problem is not the trait count. `Addressing` is defined as "what a persistent reference word denotes and how a read resolves it" (module doc). In practice it is "everything that differs between a table build and an offset build". The evidence is the no-op count above, the hooks that return `Option<Self::X>` to say "this mode may have nothing" (`acquire_commit_admission`, `relocation_targets`, `prepare_publication_plan`), and the consts that are really a product of two choices: `GC_SELECTION_MAGIC` and three others contain `cfg!(feature = "transaction-gc-offset-moving")` inside the offset impl (`addressing/offset.rs`), which the manual's own cfg policy (0.2) says belongs in a `Selected*` alias.

Three consequences for a thesis whose artifact is the interface:

- **The interface has the shape of its second implementation.** A third mode would either inherit hooks named after offset machinery (`after_commit_lp` is "commit the owned direct chain") or add its own, growing every other mode's impl.
- **A reader cannot tell contract from accident.** `extern_ref_value` being `bail!` for the object table is a statement about the extern bridge, not about reference words.
- **Consumers cannot be tested or reasoned about against less than a whole mode.** `persist/gc_control.rs` needs four consts but names `SelectedAddressing`.

One wart touches the zero-cost claim. So that hooks of the unselected mode type-check, `StoreOpaque::transaction_state_for_mode_and_object_table_mut::<A>` (`store.rs`) casts the Store's state through `&mut dyn Any` and `downcast_mut`. The object table's `publish_relocated` calls it on every commit of a table build. It is a `TypeId` comparison that the optimizer very likely folds; the generated code was not checked.

### 1.3 Which members belong where

| Owner | Members today | Count |
|---|---|---|
| **Addressing proper: facts about the word** | `KIND`, `RELOCATION`, `MUTABLE_HOMES`, `OUT_OF_PLACE_HISTORY_IN_RECORDS`, `ROOT_SLOT_BYTES` | 5 consts |
| **Addressing proper: stateless codec of a word** | `classify_ref`, `is_persistent_ref`, `names_no_object`, `encode_volatile`, `encode_extern`, `extern_bridge_handle`, `detached_volatile_handle`, `RecoveryAddressing::decode_root_slot`; type `RefBits` | 8 fns, 1 type |
| **Addressing proper: resolving a word against state** | `cached_identity`, `persistent_reference_for_object`, `object_id_for_ref`, `live_ref_value` | 4 fns |
| **Addressing proper: reads and writes through a word** | all of `ObjectAccessAddressing` | 5 fns |
| **Per-mode state** | types `Components`, `Mutator`, `StateExt` | 3 types |
| **Mutator** (a component of its own; both modes implement it fully) | `MutatorAddressing`; its `take_read_backoff` and `restore_read_backoff` serve `Visibility::ReadBackoff` | 12 fns |
| **Commit pipeline: the mode's staging** | all 14 of `CommitAddressing`; types `PreparedCommit`, `CommitAdmission`, `Targets`, `PublicationPlan`; from `MvccAddressing`: `publishes_native_graph`, `committed_targets`, `rewrite_committed_table_value`, `quarantined_owner`, `stage_native_commit_history` | 19 fns, 4 types |
| **Store extern bridge and native exception payloads** (every hook takes `&mut StoreOpaque`) | `extern_ref_value`, `extern_raw_for_identity`, `refresh_extern_bindings`, `prune_extern_roots`, `extern_native_raw`, `register_durable_extern`, `exception_payload_word`, `exception_payload_ref`; const `EXCEPTION_PAYLOAD_CONVERTS`; from `MvccAddressing`: `extern_durable_identity_for_native`, `extern_native_for_durable_identity` | 10 fns, 1 const |
| **GC durable record format** | `GC_SELECTION_MAGIC`, `GC_CERTIFICATE_MAGIC`, `GC_CLOSURE_TAG`, `CONTROL_CLASS_COUNT`, `GC_WITNESSES_SURVIVORS`, `GC_COPIES_SURVIVORS`, `GC_CHAIN_MEMBERS`, `GC_MOVING_EPOCH`; type `MovingEpoch`; `validate_survivor_witness`; the free fn `survivor_proof` | 8 consts, 1 type, 1 fn |
| **In-place homes** (logging scheme × addressing) | `HomeAddressing` (3); type `HomeKey` | 3 fns, 1 type |
| **Recovery staging** | `prepare_recovered_install`, `install_recovered_staging`; type `RecoveredInstall` | 2 fns, 1 type |

Addressing proper is 5 consts, 17 functions and 1 type, plus the 3 state types. The other 63 members are five neighbours' concerns plus the mutator.

The two extern hooks in `MvccAddressing` mention no MVCC type, only `StoreOpaque` and `DurableExternIdentity`. They are gated because their callers are, and they are the only reason `MvccAddressing` has `ReferenceAddressing` as a supertrait.

### 1.4 Proposed target shape

Addressing keeps the word and names one provided type per neighbouring protocol. Each protocol trait is documented with its consumer.

```rust
// addressing proper
trait Addressing: 'static + Sized + Send + Sync + Debug {   // 5 consts, 9 types, no fns
    const KIND; const RELOCATION; const MUTABLE_HOMES;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS; const ROOT_SLOT_BYTES;
    type Components: TransactionComponents<Addressing = Self>;
    type Ref: RefWord;                    // was RefBits (unused)
    type Mutator: …;  type State: …;      // was StateExt
    // provided protocols, consumed elsewhere
    type Commit:   CommitStaging<Self>;   // commit pipeline
    type Externs:  ExternBridge<Self>;    // Store / durable_ref
    type Gc:       GcRecordFormat;        // gc_control, gc_copy, collector, matrix rule 5
    type Homes:    HomeFormat<Self>;      // version store / in-place logging
    type Recovery: RecoveryStaging<Self>; // scan recovery
}
trait RefWord: Copy + Eq + Debug { type Bits; /* 8 stateless codec fns */ }  // 9
trait ReferenceResolution: Addressing { /* 4 fns over state + object table */ }
trait ObjectAccess: Addressing { /* 5 fns, selected mode only, unchanged */ }
```

| Trait | Members | Implementations |
|---|---|---|
| `Addressing` | 14 | both modes |
| `RefWord` | 9 | `TableRef(u32)`, `OffsetRef(u64)` |
| `ReferenceResolution` | 4 | both modes |
| `ObjectAccess` | 5 | selected mode |
| `MutatorAddressing` (unchanged) | 12 | both modes |
| `CommitStaging<A>`, with cfg extension `MvccCommitStaging<A>` | 18 + 5 | `NoCommitStaging` (shared), `DirectChainStaging` |
| `ExternBridge<A>` | 11 | `RegistryExterns`, `DirectExternBridge` |
| `GcRecordFormat` | 10, plus provided `survivor_proof` | `TableV4`, `OffsetV8Chains`, `OffsetV9Moving` |
| `HomeFormat<A>` | 4 | `IdentityHomes`, `DirectHomes` |
| `RecoveryStaging<A>` | 3 | `NoRecoveryStaging` (shared), `DirectChainInstall` |

Total: 95 declarations (the 89 of today, plus 5 provider types and `RefWord::Bits`).

`rust/14_target_shape.rs` is a miniature of this shape: the bundle back-reference, `NoCommitStaging` implemented once for every `A`, a format consumer generic over `F: GcRecordFormat` only, and cfg selection. It compiles on both nightlies with no features, in both modes. In the table build's assembly (`-O -C codegen-units=1`) no symbol or string of the offset mode appears, and the shared `State::commit` contains one call, the `Vec` growth path; the staging hooks vanished. This shows the pattern is statically dispatched in a toy; it says nothing about codegen-unit effects in the real crate.

**What it buys.**

- **Each trait has one owner and one consumer**, so the manual can state a contract per trait instead of a grouping per caller. "Addressing" becomes explainable in a defence as 32 members about words.
- **Null implementations are written once.** The object table selects `NoCommitStaging` and `NoRecoveryStaging`, which removes about 22 no-op hooks and 5 `= ()` types from its impl. A new mode without staging gets them free. This is the existing `NoMovingEpoch` pattern (`moving_epoch.rs`).
- **The GC format becomes selectable on its own.** The `cfg!(feature = "transaction-gc-offset-moving")` inside four consts turns into a choice between two format types in the offset impl, where `type MovingEpoch` is already chosen by `#[cfg]`. `gc_control.rs` can take `F: GcRecordFormat` and be unit-tested with a toy format.
- **`MvccAddressing` loses its `ReferenceAddressing` supertrait.** The two extern hooks move to `ExternBridge`, ungated.
- **`RefBits` either disappears or becomes real.** With `type Ref` as a per-mode newtype the hooks stop taking a cfg alias. That matters because `ObjectTableAddressing` is compiled into offset builds, where its hooks currently receive `u64` words.

**What it costs.**

- **Churn at about 100 call sites.** `SelectedAddressing::prepare_commit(..)` becomes `SelectedCommit::prepare(..)`, with aliases like the existing `SelectedMovingEpoch`.
- **More names: 10 traits instead of 8, 95 declarations instead of 89.** It delivers "fewer traits under the heading Addressing", not "fewer traits on the reference page".
- **Codegen risk.** Earlier rounds measured +3.4% from `#[inline(always)]` on trait-impl bodies and 3–6% from moving offset read hooks out of line. Moving a hook to a different trait or type can change which codegen unit instantiates it. Keep every `#[inline]` attribute as it is, do not touch `ObjectAccessAddressing`, `MutatorAddressing` or `classify_ref`, and re-measure Zero builds after each step. The consts-only step (`GcRecordFormat`) cannot change generated code.
- **The `Ref` newtype reaches `wasmtime_environ` and the libcall ABI.** It is the most invasive item and can be left out; then just delete `RefBits`.
- **Two real implementations is thin evidence for six protocol boundaries.** The boundaries follow the existing callers and state ownership, but a third mode might cut differently.

### 1.5 Compared with the alternatives

| Option | Effect on the type level | Effect on readers | Risk |
|---|---|---|---|
| **Keep the split, better docs** | none | Good if the docs carry the ownership table of 1.3 and say the sub-traits are views by caller. Does not remove the no-op impls, the format cfgs, or the dead `RefBits`. | none |
| **Merge into four traits** | none (nothing bounds on sub-traits) | Fewer headings, but one trait of about 40 hooks. `ObjectAccessAddressing` cannot merge without stubs for the unselected mode; `MvccAddressing` cannot merge without `#[cfg]` on trait methods, which `addressing/mvcc.rs` exists to avoid. Realistically 6 traits, not 4. | low, but touches hot impl blocks |
| **Re-home by owner (1.4)** | consumers bound on what they use; null impls shared | Addressing is 32 members; the rest sit with their consumers | medium: churn and codegen re-measurement |
| **Minimum version (summary item 3)** | GC format and commit staging become provided types | Removes 27 members and 19 no-op hooks from addressing with cold-path changes only | low |

The same diagnosis probably applies to `TxDurableLogBackend` (`transaction/persist.rs`, 72 methods, 4 implementations including a recording test backend); it was not analysed here.

---

## Part 2. Rust language features

"Compiled" means the file in `rust/` built and ran on both nightlies unless noted. Stability status is from knowledge of the tracking issues as of mid-2026 and was not re-checked online. All features are zero-cost at run time (pure type-level or resolved at monomorphization) except contracts.

| Feature | What it would change here | Example | Status | Verdict |
|---|---|---|---|---|
| **Associated-type bounds are implied** (and `Trait<Assoc: Bound>` sugar) | Put the sub-trait bound on the bundle: `type Addressing: Addressing<Components = Self> + MutatorAddressing`. The one `where K::Addressing: MutatorAddressing` disappears. | `03_implied_bounds.rs`, compiled | stable (sugar since 1.79) | **use** |
| General implied bounds (RFC 2089) | Would let any `where` on the bundle trait carry to users. | `03b_where_not_implied_fail.rs`: a `where` on a projection of `Self` is implied; a `where` on another type (`Facts<Self>: Hooks`) is not, and fails with E0277 under `--cfg not_implied` | not implemented | n/a |
| `trait_alias` | `trait AddressingMode = Addressing + RefCodec + …;` gives one name for a complete mode and a one-line completeness check of the selected mode. | `01_trait_alias.rs`, compiled | unstable, long-standing | skip: a stable blanket-impl trait (`trait Mode: A + B {}` + `impl<T: A + B> Mode for T {}`) gives the same implied supertraits |
| `associated_type_defaults` | `type Prepared = ();` once in the trait instead of in each mode without staging. | `02_assoc_type_defaults.rs`, compiled. `02b_default_body_fail.rs` confirms the known limit: a default method body cannot assume the default type (E0308), so no-op default hooks returning `Self::Prepared` are not possible. | unstable | minor; shared `No…` types do more and are stable |
| GATs | Already used (`Visibility::State<A>`). The protocol traits of 1.4 use a trait parameter (`CommitStaging<A>`) instead, which allows one blanket null impl. | `14_target_shape.rs` | stable since 1.65 | keep |
| `impl_trait_in_assoc_type` | `type Commit = impl CommitSession;` hides the mode's staging type. Combined with a session object whose stages are methods, and `publish(self)` consuming it at the commit point, the 4 staging types become private state of one type and stage order is checked by moves. | `04_commit_session.rs`, compiled; the table session is zero-sized (asserted) | unstable | optional; the session design works on stable with a named type |
| Return-position `impl Trait` in traits | Cannot replace `Targets` or `PublicationPlan`: the value flows into another hook's parameter, and an RPITIT type cannot be named there. | not compiled; reasoning only | stable since 1.75 | not applicable |
| `adt_const_params` | Mode as a const generic of an enum: `State<const M: Mode>`, facts as `const fn` on the enum. Facts of the unselected mode become ordinary values, so the enum mirrors and their const-assert pins go away. | `05_const_mode.rs`, compiled | unstable | **avoid as the main mechanism**: hooks still need a type per mode, and generic code needs `where Sel<M>: Hooks` on every function |
| `generic_const_exprs` / `min_generic_const_args` | (a) `[u64; F::CONTROL_CLASS_COUNT]` in code generic over the format. (b) Bounds on facts: `A: Addressing<MUTABLE_HOMES = true>`, so a hook can demand a fact in its signature. | (b) `07a_assoc_const_bound.rs`: compiled on both, rejected the wrong mode with E0271. (a) `07b_mgca.rs`: compiled on 04-03, **failed on 09-02**; the old `associated_const_equality` gate reports "feature has been removed". | unstable, incomplete, in flux | attractive for checkability, not for a frozen thesis |
| Inline `const { assert!(…) }` | Compatibility rules inside generic code, checked per instantiation. | `07c_inline_const_rule.rs`: compiled; the broken mode fails at compile time with the message | stable since 1.79 | **use** where a rule lives in generic code; item-level const asserts in `addressing.rs` already cover the selected mode |
| `const trait` / `const_trait_impl` | Derived facts as const methods with default bodies (`survivor_proof` becomes a provided method of the format) and rules as `const fn rule<F: [const] GcRecordFormat>()`. | `06_const_trait.rs`: compiled on both with `const impl Trait for T`. The older `impl const Trait for T` spelling compiles on 04-03 and is **rejected on 09-02**. | unstable, syntax changing | skip; a free generic `const fn` over associated consts (as now) is stable and equivalent |
| `min_specialization` | A blanket impl with `default fn` no-ops; a mode overrides only what it stages. | `08_specialization.rs`, compiled | internal to the standard library; full `specialization` is unsound | **avoid**; shared `No…` protocol types reach the same goal on stable |
| `negative_impls` | `impl !ObjectAccess for ObjectTableAddressing {}` in offset builds records "never" in code. | `09_negative_impls.rs`, compiled; misuse gives E0277 | unstable | skip; little over a diagnostic attribute |
| Sealed traits | All traits are `pub(crate)`, so the set of implementors is already closed. | none | stable pattern | no change |
| `#[diagnostic::on_unimplemented]`, `#[diagnostic::do_not_recommend]` | Calling an `ObjectAccess` hook on the unselected mode reports "`Table` is not this build's addressing mode, so it has no object read paths", with a note naming the module to implement it in. | `10_diagnostics.rs`, compiled; custom message confirmed in the error output | stable (1.78, 1.85) | **use** on `ObjectAccessAddressing` and on the protocol traits |
| `fn_delegation` (`reuse`) | The two forwarding layers become one line each: impl bodies that only call `state.direct_*` or `state.table_*`, and the wrappers in `state/mutator.rs`. | `11_delegation.rs`, compiled. Because the targets take `state`, not `self`, reused items are associated functions, not methods. | unstable, incomplete | avoid; not checked whether `#[inline]` can be attached to a `reuse` item |
| `contracts` | `#[requires]`/`#[ensures]` on codec hooks, such as "an encoded volatile word is non-null and not i31-tagged". | `12_contracts.rs` compiled and ran; **not verified that the checks are enforced** (probably needs a `-Z` flag) | experimental | not zero-cost when enabled; skip |
| `#[repr(transparent)]` newtype for the word | `TableRef(u32)` and `OffsetRef(u64)` implementing `RefWord`; a word of one mode cannot be passed to the other's codec. | `13_ref_newtype.rs`, compiled. In its assembly LLVM merged the generic `generic_count::<OffsetRef>` with a hand-written `u64` loop into one function. | stable | **use** if the `Ref` type is adopted |

---

## Part 3. Other languages, especially Virgil

### 3.1 What Virgil offers

**Read.**
- `virgil/doc/tutorial/Typeparams.md`, `ClassTypeParams.md`, `Components.md`, `virgil/doc/claude-guide.md`.
- `virgil/aeneas/src/ir/Reachability.v3`, `Normalization.v3`, `PartialSpecialization.v3`, `virgil/aeneas/src/main/CLOptions.v3`.
- In Wizard: `build.sh`, `src/engine/Tuning.v3`, `src/engine/v3/V3Target.v3`, `src/engine/x86-64/X86_64Target.v3`, `src/engine/Execute.v3`, and `src/engine/transactions/` (`TxnLockBasedCCFactory.v3`, `TxnLockBasedCC.v3`, `TxnBackend.v3`).

**What Virgil has and lacks.**
- Classes and methods with unconstrained type parameters ("any type can be substituted… including tuple types, function types, and even `void`", `Typeparams.md`), ADTs, first-class functions, and singleton `component`s whose fields are initialized at compile time (`Components.md`).
- No traits, type classes or bounded type parameters. `doc/ideas/Traits.v3` sketches `trait<T>` and `adapt`, but neither word occurs in `doc/virgil-grammar.ebnf`, so it is an idea, not a feature.
- Probably no type aliases or type members (not confirmed in the grammar).

**How the compiler specializes.** Aeneas is a whole-program compiler. `ReachabilityAnalyzer` ("performs polymorphic reachability analysis over a program") instantiates each polymorphic method per type-argument tuple (`makeMethod`: "not found; fully specialize and normalize the method"). Polymorphic code is monomorphized, dead classes and methods are dropped, and tuples and small ADTs are flattened. A `PartialSpecialization` mode exists but is off by default (`Compiler.v3`, `flags.get("PartialSpecialization", false)`).

**Selection mechanisms already used in Wizard.**
- **File sets.** `build.sh` passes either `src/engine/v3/*.v3` or `src/engine/x86-64/*.v3`, and both define `component Target`.
- **Compile-time constants.** `component FeatureDisable` and `SpcTuning` in `Tuning.v3` are `def` fields.
- **`-redef-field=`** (`CLOptions.v3`, `test/redef/`).
- **Class hierarchies with a factory.** `TxnLockBasedCCFactory.create` matches on a strategy at run time; `TxnRegionBackend` has several subclasses.

### 3.2 Three encodings, compiled and inspected

Compiler: `bin/stable/x86-64-linux/Aeneas` (III-10.1905); `bin/v3c` in the checkout is a dangling symlink, so the binary was called directly. Optimized SSA was read with `-O2 -print-ssa=…`. Nothing was benchmarked.

**V1. File-set selection of a same-named component.** `virgil/Shared.v3` with `ModeTable.v3` or `ModeOffset.v3`. Shared code calls `Addr.classify(w)` and reads `Addr.ROOT_SLOT_BYTES`; each mode file defines `component Addr` and `type RefWord(raw: …) #unboxed`.
- The hook is a direct call (`CallAddress #&Addr.classify[code]`).
- The fact folded: the `== 16` test is gone and `+1000` is unconditional.
- `Array<RefWord>` is `Array<u64>`.
- With `-inline=Addr.classify` no call remains; at plain `-O2` and `-O3` the call stayed.
- This is the cargo-feature model exactly: one mode per binary, the other is not compiled.
- Weakness: the interface is implicit. Nothing states what a mode file must define, and a missing or mistyped hook is an error only in the configuration that uses it.

**V2. A class of functions parameterized by the associated types.** `virgil/Dict.v3` has `class Addressing<R, M>(rootSlotBytes: int, isPersistent: R -> bool, encodeVolatile: u32 -> R, newMutator: void -> M)`, one instance per mode held in a component `def`, and `class State<R, M>(a: Addressing<R, M>)`. The class is the signature: constructing a mode type-checks every hook against it.
- In `State<u64, MutO>.count` the call through the field became a direct call to `Offset.isPersistent`, and `a.rootSlotBytes == 16` folded: the analysis sees one value for that field across all live objects of that class instantiation.
- With both modes live in one program, the two instantiations (`State<u32, MutT>`, `State<u64, MutO>`) each got direct calls.
- **Where it breaks:** `virgil/Same.v3` gives two modes the same type arguments. `State<void>.count` then calls through a loaded function pointer and keeps the `== 16` comparison. A phantom mode parameter (`Addressing<TableTag>`, `Addressing<OffsetTag>`) restores direct calls and folding. Rule: one dictionary instance per type instantiation; a tag type parameter guarantees it.

**V3. Abstract class with one live subclass.** `virgil/Virt.v3`.
- With one subclass instantiated, virtual calls became direct calls to `OffsetMode.isPersistent`.
- With `-redef-field=Cfg.useOffset=false` the other mode is selected and `-print-dead-code` reports `dead class OffsetMode`.
- A fact written as a virtual method (`rootSlotBytes()`) stayed a call plus a comparison; it did not fold. Facts should be `def` fields.

**Translation table.**

| Rust | Virgil |
|---|---|
| trait with static fns | V1: a component per mode file. V2: a class of function fields, which is signature-checked. |
| associated const | `def` field of the component or of the dictionary object; folded in V1 and V2. Cannot appear in a type (no const generics). |
| associated type | V1: a same-named type in the mode file. V2: a class type parameter threaded through every user (`State<R, M>`), verbose with 9 associated types. |
| zero-sized state for an unselected variant | the type argument `void` (from the tutorial; object layout not inspected) |
| `Selected*` alias chosen by cargo feature | file set (as `build.sh` does) or `-redef-field` |
| provided protocol type with a shared null impl | a second dictionary class (`CommitStaging<Tag, P>`) with one shared "none" instance per tag |

**Where dynamic dispatch creeps in.**
- Two implementations of one class type live in the same binary: a test that compares modes, or run-time selection as in `TxnLockBasedCCFactory`.
- Two dictionary instances with the same type arguments.
- Function values stored in mutable fields or created at run time (expected from the folding rule; not tested).

Even where the dispatch is static, Aeneas left the call un-inlined in these tests, so "zero-cost" in Virgil means "no dispatch" unless hot hooks are listed in `-inline=`.

### 3.3 The language-neutral pattern

A component is a signature (types, constants, operations), an implementation chosen before run time, and clients written against the signature. Zero cost needs four things:

1. the implementation resolved statically;
2. client code specialized per implementation;
3. the implementation's types represented unboxed;
4. inlining across the boundary.

The contracts document's "Rust newtypes, OCaml abstract types, or opaque Virgil handles" covers the third. Apart from Virgil, this table is from general knowledge, not from experiments.

| Language | Expression | What zero cost needs |
|---|---|---|
| Rust | traits with associated types and consts, generics, cfg-selected alias | monomorphization (given); attention to inlining and codegen units, as measured in this project |
| Virgil | V1 or V2 above | whole-program specialization (given); one dictionary instance per instantiation; `-inline=` for hot hooks |
| ML (SML, OCaml) | signature and functor; associated types are type members, facts are values | defunctorization: MLton does it whole-program; OCaml needs flambda with aggressive inlining, otherwise functor application builds a record of closures at run time and calls are indirect |
| C++ | concepts and templates, or policy classes; `static constexpr` facts; nested type aliases | given by templates; concepts add the up-front signature check that plain templates lack |
| Haskell | type classes with associated type families; or Backpack signatures | `SPECIALIZE` and `INLINABLE` across modules; otherwise dictionary passing |
| Go | interfaces with generics | Go generics share code per GC shape and pass dictionaries, so method calls on type parameters are not free; zero cost needs build tags, which is V1 |
| Java | interfaces with generics | erasure; relies on the JIT devirtualizing monomorphic call sites |
| C# | interfaces with generics; static abstract members for facts and static hooks | struct type arguments (`where T : struct, IAddressing`) are specialized by the JIT; class type arguments share code |
| Zig | `comptime` type parameters; a function returning a struct type | given; the signature is duck-typed unless checked by hand with comptime assertions |

Two points transfer directly to the thesis text.

- The provided-protocol shape of 1.4 is the ML reading of the component: a mode is a structure with sub-structures (`Commit`, `Gc`, `Homes`, …), and consumers are functors over the sub-structure they use. That is why it ports to every row of the table, while "one trait with 60 hooks" ports only as one big record.
- Only the languages with nominal signatures check an implementation against the interface before a client is instantiated: Rust traits, ML signatures, C++ concepts, Haskell classes, C# interfaces, and Virgil's V2 class. File-set selection and Zig duck typing do not.

---

## What was not verified

- Nothing was built or measured in the real crate. Every codegen statement about the proposal comes from toy programs.
- The exact project toolchain (`nightly-2026-07-03`) was not available; see the caveat at the top.
- Feature stability statuses and version numbers were not checked online.
- The 460 `cfg` occurrences were counted, not classified.
- Whether the `dyn Any` downcast in `store.rs` is folded in table builds.
- Virgil: no timing; inlining behaviour only through `-O2`, `-O3` and `-inline=`; `void` field layout; absence of type aliases.
- `TxDurableLogBackend` was not analysed.
