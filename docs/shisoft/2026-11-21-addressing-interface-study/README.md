# The addressing interface: diagnosis, Rust features, and a Virgil counterpart (revision 2)

Date: 2026-11-21. Source read: main line at `0792512e5a` (paths are relative to `crates/wasmtime/src/runtime/` unless they start with a top-level directory). Research only: no runtime code was changed. Examples are beside this file: v1's `rust/` and `virgil/`, plus `rust2/` and `virgil2/` for this revision, each with a run script. Revision 1 is in this file's git history.

> **Implemented** (2026-11-21, branch `refactor/addressing-rehome-2026-11-21`): the re-homing of items 7 and 1.4's
> recovery and GC rows, in the shape chosen by the design review, which supersedes some signatures below. Commit and
> recovery staging are provided types (`Addressing::Commit: CommitStaging<Addressing = Self>`,
> `Addressing::Recovery: RecoveryStaging<Addressing = Self>`, shared `NoCommitStaging<A>` / `NoRecoveryStaging<A>`).
> The staging traits name their mode as an associated type: the `CommitStaging<A>` trait parameter sketched in 1.4
> does not work, since `SelectedCommit::prepare(state)` is ambiguous (E0283) when the state is a projection. The
> extern bridge and homes stay sub-traits (`ExternAddressing`, `HomeAddressing::Key`); `validate_survivor_witness`
> moved to `GcRecordFormat`, `decode_root_slot` to `ReferenceAddressing`. Checked per step by per-function
> disassembly and `.cwasm` of the Zero builds: table builds unchanged; the witness move regrouped two cold offset
> functions (codegen-unit placement), measured on Selene. Component manual M04 4.5 describes the result.

## What changed since v1

1. **Commit staging is reclassified as hot and removed from the pre-freeze list.** v1 called it cold; that was wrong. Every proposed move is now classified from its callers (section 1.5), and the plan is split into "before the freeze" (no generated-code change, checkable by a disassembly diff) and "after the freeze" (needs a Selene A/B).
2. **Everything was re-verified on the project toolchain and on stable.** All examples were rebuilt on the build server with `nightly-2026-07-03` (rustc 1.98.0-nightly), `1.95.0` and `1.100.0` (installed on the build server with `rustup toolchain install 1.100 --profile minimal`).
3. **2026 release notes were checked** for 1.93 to 1.100 and the 1.101 beta on releases.rs. 1.98 contains nothing relevant. Each Part 2 entry is marked with how it was verified.
4. **New evaluations:** `cfg_select!`, the never type, `#[diagnostic::on_unimplemented]` on both selected-only traits, a stable "mode checklist" trait, and a toy proof that moving facts leaves the code unchanged.
5. **`!` is not usable on the project toolchain without a gate.** It is stable on 1.100 but gives E0658 on `nightly-2026-07-03` unless `#![feature(never_type)]` is on.
6. **The Virgil part is rewritten** as a clean interface design, not a mapping onto Wizard (whose transaction code is subject to change). It is one worked component (addressing, two modes, shared null staging, one consumer), built with the local Aeneas, shown side by side with the Rust shape.
7. **v1's open Virgil points are settled:**
   - Virgil has no type aliases or type members.
   - `void` is zero-sized as a field; an empty unboxed variant is not.
   - Aeneas has exactly one inliner, and it runs before specialization. Hooks called through a signature object are direct calls but can never be inlined; hooks called on a component can.
   - The phantom-tag rule holds with 9 hooks and nested generic users.
8. **Recommendations are ranked** by help to the author of a third mode per unit of risk, each with its Virgil counterpart.

## Summary of recommendations

Ranked by how much each helps someone adding a third addressing mode, per unit of risk.

| # | Recommendation | When | Runtime effect | Virgil counterpart, static? |
|---|---|---|---|---|
| 1 | **Mode checklist**: one umbrella trait with a blanket impl and one `const _` assertion per compiled mode; `#[diagnostic::on_unimplemented]` on it and on `ObjectAccessAddressing` and `CommitDriver`, naming the file to implement in | before freeze | none (diagnostics and a const) | `Conformance.v3`: construct the signature object from the selected components; never called, always type-checked. Static, and dead in the binary. |
| 2 | **Ownership table in the manual** (section 1.3): which members are addressing proper, which belong to a neighbour | before freeze | none | same table |
| 3 | **Associated-type bound on the bundle** (`type Addressing: Addressing<Components = Self> + MutatorAddressing`); removes the only `where` on a sub-trait | before freeze | none expected; confirm by diff | field types of the `Bundle` class |
| 4 | **GC record-format facts to a provided type** (`type Gc: GcRecordFormat`, 8 consts); the `cfg!` inside four consts becomes a choice of type | before freeze | none: consts only; toy disassembly identical | `component AddrGc` with `def` fields; folds |
| 5 | **`cfg_select!` for the 19 cfg-gated `Selected*` definitions**, with an explicit `compile_error!` arm; keep the `build.rs` check | before freeze | none (pure cfg) | the file list of the build script; two modes at once is a `TypeRedefined` error |
| 6 | **Delete `Addressing::RefBits`** (zero uses) | before freeze | none | n/a |
| 7 | *(Historical, at `0792512e5a`; implemented, see the **Implemented** note above.)* **Commit staging as a provided protocol with a shared `NoCommitStaging`** (removes about 19 no-op hooks and 4 `= ()` types from each mode without staging) | after freeze | hot: every commit; Selene A/B on Zero | `NoCommitStaging.v3` added to the mode's file set. Static and inlinable. |
| 8 | **Extern bridge, homes, recovery staging as provided protocols** | after freeze | mixed (section 1.5) | one role component each |
| 9 | **Per-mode word newtype (`type Ref`)** | after freeze | hot everywhere; reaches `wasmtime_environ` | `type RefWord(raw: u64) #unboxed`; unboxed |
| 10 | **`!` for the associated types of an uncompiled variant** | after a toolchain bump | none | no never type; `void` covers "stores nothing" only |

Still not recommended: merging into four traits, specialization, `fn_delegation`, a const-generic mode, and any nightly-only feature whose syntax moved this year (`const trait`, `min_generic_const_args`).

---

## Part 1. Diagnosis

> **Historical.** Sections 1.1 to 1.5 describe the interface at `0792512e5a`, before it was re-homed: see the
> **Implemented** note at the top of this file and component manual M04 4.5 for the interface as it is now. Section
> 1.6 and Parts 2 and 3 are not affected.

### 1.1 What the interface is today

`transaction/addressing.rs` and `addressing/mvcc.rs` declare 8 traits with 14 consts, 11 associated types and 64 functions: 89 members.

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

- **Each sub-trait is a caller's view, and nothing bounds on the split.** The only generic bound on a sub-trait is `state/mutator.rs` (`K::Addressing: MutatorAddressing`).
- **`RefBits` has zero uses.** Hooks take `wasmtime_environ::TransactionRefBits`, a cfg alias (`u64` or `u32`, `crates/environ/src/types.rs`), or a bare `u64`. `Targets`, `PublicationPlan` and `RecoveredInstall` are never named outside the impls.
- **About 35 of the object table's hooks are "nothing here"**:
  - 12 of 14 commit hooks;
  - 5 of 7 MVCC hooks are no-ops and 2 `bail!`;
  - 3 of 4 recovery hooks;
  - 2 of 3 home hooks;
  - 9 of 19 reference hooks.

  Six of its 11 associated types are `()`.
- **The traits do not contain the mode.** `feature = "transaction-address-offset"` appears 460 times under `crates/wasmtime/src` and `SELECTED_IS_OFFSET` 99 times (counted, not classified).
- **There are 28 `Selected*` type definitions, 19 of them cfg-gated.**

### 1.2 Is it a real design problem?

Yes, but the problem is ownership, not the trait count. `Addressing` is documented as "what a persistent reference word denotes and how a read resolves it". In practice it is "everything that differs between a table build and an offset build".

Evidence:
- the no-op count above;
- hooks returning `Option<Self::X>` to say "this mode may have nothing" (`acquire_commit_admission`, `relocation_targets`, `prepare_publication_plan`);
- four GC consts with `cfg!(feature = "transaction-gc-offset-moving")` inside the offset impl, which the manual's cfg policy (0.2) says belongs in a selection.

For the person adding a third mode, this means the types say "implement 59 hooks on one type" and do not say which are about reference words, which may be empty, or where the selected-only ones live.

One wart on the zero-cost claim remains unverified: `StoreOpaque::transaction_state_for_mode_and_object_table_mut::<A>` (`store.rs`) goes through `&mut dyn Any` and `downcast_mut`, and the object table's `publish_relocated` calls it on every commit of a table build. It is very likely folded; the generated code was not checked.

### 1.3 Which members belong where

| Owner | Members today | Count |
|---|---|---|
| **Addressing proper: facts about the word** | `KIND`, `RELOCATION`, `MUTABLE_HOMES`, `OUT_OF_PLACE_HISTORY_IN_RECORDS`, `ROOT_SLOT_BYTES` | 5 consts |
| **Addressing proper: stateless codec** | `classify_ref`, `is_persistent_ref`, `names_no_object`, `encode_volatile`, `encode_extern`, `extern_bridge_handle`, `detached_volatile_handle`, `decode_root_slot`; type `RefBits` | 8 fns, 1 type |
| **Addressing proper: resolving a word against state** | `cached_identity`, `persistent_reference_for_object`, `object_id_for_ref`, `live_ref_value` | 4 fns |
| **Addressing proper: reads and writes through a word** | all of `ObjectAccessAddressing` | 5 fns |
| **Per-mode state** | types `Components`, `Mutator`, `StateExt` | 3 types |
| **Mutator** | `MutatorAddressing` (two of its hooks serve `Visibility::ReadBackoff`) | 12 fns |
| **Commit pipeline: the mode's staging** | all 14 of `CommitAddressing`; types `PreparedCommit`, `CommitAdmission`, `Targets`, `PublicationPlan`; 5 of `MvccAddressing` | 19 fns, 4 types |
| **Store extern bridge and exception payloads** | 8 hooks of `ReferenceAddressing` that take `&mut StoreOpaque`; `EXCEPTION_PAYLOAD_CONVERTS`; 2 of `MvccAddressing` | 10 fns, 1 const |
| **GC durable record format** | 8 `GC_*` / `CONTROL_CLASS_COUNT` consts; type `MovingEpoch`; `validate_survivor_witness` | 8 consts, 1 type, 1 fn |
| **In-place homes** | `HomeAddressing`; type `HomeKey` | 3 fns, 1 type |
| **Recovery staging** | `prepare_recovered_install`, `install_recovered_staging`; type `RecoveredInstall` | 2 fns, 1 type |

Addressing proper is about a third of the interface.

### 1.4 Target shape (unchanged from v1)

Addressing keeps the word and names one provided type per neighbouring protocol, as `Addressing::MovingEpoch` and `Visibility::State` already do.

```rust
trait Addressing: 'static + Sized + Send + Sync + Debug {   // 5 consts, 9 types, no fns
    const KIND; const RELOCATION; const MUTABLE_HOMES;
    const OUT_OF_PLACE_HISTORY_IN_RECORDS; const ROOT_SLOT_BYTES;
    type Components: TransactionComponents<Addressing = Self>;
    type Ref: RefWord;                    // was RefBits
    type Mutator: …;  type State: …;
    type Commit:   CommitStaging<Self>;   // commit pipeline
    type Externs:  ExternBridge<Self>;    // Store / durable_ref
    type Gc:       GcRecordFormat;        // gc_control, gc_copy, collector
    type Homes:    HomeFormat<Self>;      // version store
    type Recovery: RecoveryStaging<Self>; // scan recovery
}
```

This is 10 traits and 95 declarations instead of 8 and 89, so it is not a reduction. It gives each trait one owner and one consumer, shared `No…` implementations, and a GC format that is selectable alone. `rust2/27_target_shape.rs` compiles in both modes on `nightly-2026-07-03`, 1.95 and 1.100 with no features.

### 1.5 Every move classified from its callers

"Compile-time" means no function body or instantiation changes. "Hot" means it runs per transaction operation or per commit.

| Move | Class | Callers | What it needs |
|---|---|---|---|
| 8 GC consts to `GcRecordFormat` | **compile-time** | `persist/gc_control.rs` (`SEAL_MAGIC`, `CARRIER_MAGIC`, `DIGEST_DOMAIN`, `CONTROL_CLASS_COUNT`), `persist/gc_copy/certificate.rs`, `persist/gc_copy/publisher.rs`, `components/derived.rs`, `components.rs`, `collector.rs`, `state/control_capture*.rs` | disassembly diff of a Zero build, expected empty |
| Delete `RefBits` | **compile-time** | none | none |
| Bundle bound `+ MutatorAddressing` | **compile-time** (same functions, same instantiations) | `state/mutator.rs` | disassembly diff |
| `on_unimplemented`, checklist trait, `cfg_select!` | **compile-time** | n/a | disassembly diff |
| `validate_survivor_witness` to the format | cold | `transaction/direct_gc.rs` (GC only) | disassembly diff of transaction paths; leave for after the freeze |
| Recovery staging | cold | `store.rs` (open and recovery), `vm/memory/tmemory/recovery.rs` | same; after the freeze |
| **Commit staging** (14 hooks) | **hot** | every commit: `vm/libcalls.rs` (`preserve_commit_stack_roots`, `prepare_commit_with_admission`, `publish_transaction_commit_authority`); `vm/libcalls/single_version_commit.rs` (`validate_pending_commit`, `validate_commit`, `retain_quarantined_admission`); `transaction/state.rs` publish path (`prepare_publication_plan`, `publish_object_publications`, `settle_publication`), `publish_commit_lp_authority`, and the abort paths | **Selene A/B on Zero**, both modes; after the freeze |
| MVCC commit hooks (5) | hot in MVCC builds | `vm/libcalls/mvcc_commit.rs`, `state/mvcc_commit.rs` | A/B if Zero+MVCC is a measured configuration |
| Extern bridge (10) | mixed | per guest operation: `vm/libcalls.rs` (extern conversions, exception payload words), `vm/libcalls/mvcc_commit.rs` (6 sites). Cold: `store.rs` (`register_durable_extern`), `store/gc.rs` (`prune_extern_roots`) | Selene A/B; after the freeze |
| Home hooks (3) | hot under Undo/Redo | `state.rs`, `state/mvcc_commit.rs`, `persist.rs`, `vm/libcalls/single_version_commit.rs`, `vm/libcalls/mvcc_commit/mvcc_commit_sequence.rs` | correctness only for Undo/Redo, but they share codegen units with Zero paths: A/B on Zero |
| Codec and resolution (12) | **hot** | `vm/libcalls.rs` throughout, `state.rs` (`object_id_for_transaction_ref_handle`, `transaction_ref_handle_for_object_id_avoiding`), `promotion.rs` | do not move before the freeze; A/B |
| `ObjectAccessAddressing`, `MutatorAddressing` | **hottest** | `vm/libcalls.rs`, `state.rs`, `state/mutator.rs` | leave as they are |

**How "no runtime effect" can be proved before the freeze.** For each compile-time step, build the Zero configurations before and after and compare `objdump -d` output. If the diff is empty there is nothing to measure. If it is not empty, the step is not compile-time-only in practice and goes to the after-freeze list.

The method was tested on a toy only: `rust2/25_const_move.rs` builds a format encoder with the facts on the mode trait, and with `--cfg moved` on a provided format type. The disassembly hashes are identical on `nightly-2026-07-03` and on 1.100. The real crate was not built.

### 1.6 Compared with the alternatives

| Option | Type-level effect | Help to a third-mode author | Risk |
|---|---|---|---|
| Keep the split, better docs | none | medium, if the docs carry table 1.3 | none |
| Merge into four traits | none | low: one trait of about 40 hooks. `ObjectAccessAddressing` cannot merge without stubs, `MvccAddressing` not without `#[cfg]` on methods; realistically 6 traits | touches hot impl blocks |
| **Before-freeze set (items 1 to 6)** | checklist; GC format selectable | high per unit of risk: the compiler says what is missing and where it goes | none expected, checkable by diff |
| Full re-homing (items 7 to 9) | consumers bound on what they use; null impls shared | highest: a mode without staging writes no staging | hot paths; Selene A/B |

`TxDurableLogBackend` (72 methods) probably has the same diagnosis; it was not analysed.

---

## Part 2. Rust language features

### 2.1 Releases checked

Source: releases.rs pages for each version, fetched 2026-11-21. The official blog posts were not read.

| Release | Date | Relevant to this interface |
|---|---|---|
| 1.93 | 2026-01-22 | nothing (`asm_cfg`, s390x features, lints) |
| 1.94 | 2026-03-05 | nothing; impls now inherit the trait's `dead_code` lint level, which may quiet some warnings on unused hook impls |
| 1.95 | 2026-04-16 | **`cfg_select!`**; `if let` guards on match arms |
| 1.96 | 2026-05-28 | nothing (`assert_matches!` is a test convenience) |
| 1.97 | 2026-07-09 | nothing |
| 1.98 | 2026-08-20 | nothing: one unsize-coercion lifetime change, library APIs |
| 1.99 | 2026-10-01 | nothing (C-variadics, `#[my_macro] mod foo;`) |
| 1.100 | 2026-11-12 | **never type stabilized**; custom allocators; `impl AsRef<T> for !` |
| 1.101 (beta) | planned 2026-12-24 | no language features listed |

None of these appears as stabilized in any of those pages: `trait_alias`, `associated_type_defaults`, `impl_trait_in_assoc_type`, `adt_const_params`, `const_trait_impl`, `min_generic_const_args`, specialization, `negative_impls`, `fn_delegation`, contracts.

### 2.2 The constructs the review asked about

**`cfg_select!`** (`rust2/20_cfg_select.rs`).
- **Verified:** compiles without a gate on `nightly-2026-07-03`, 1.95 and 1.100, in item and expression position.
- **Gain:** one block per selection instead of N separately gated aliases. The facts mirror (`SELECTED_IS_OFFSET`, the word width) sits in the same arm as the alias, so they cannot drift.
- **Exclusivity:** first match wins, so two features silently select the first. Keep both guards: `build.rs` `check_transaction_component_selection` as it is, and an explicit first arm `any(all(a, b), …) => { compile_error!(…); }`. With two selected arms the example fails with "select exactly one concurrency-control feature". For the 7 concurrency-control features the pairwise arm is 21 pairs, so `build.rs` stays the real check; `_ => compile_error!` covers "none selected" where there is no default.
- **Zero cost:** it is cfg evaluation; nothing reaches codegen.
- **Virgil:** the counterpart is the file list in the build script. Passing two mode files fails with `TypeRedefined: type "Addr" redefined` (verified), so exclusivity is checked by the compiler.

**Never type `!`** (`rust2/21_never.rs`).
- **Verified on 1.100:** `type Class = !;` in an impl compiles; a local trait can be implemented for `!` itself; `Option<!>` is zero-sized; an enum variant carrying `!` adds no size; `fn key_ordinal(key: !) -> u32 { key }` needs no `match key {}`.
- **Verified on `nightly-2026-07-03`:** E0658 "the `!` type is experimental" without a gate; compiles and runs with `#![feature(never_type)]`. On 1.95: E0658.
- **One limit:** a match may omit the uninhabited variant on an owned value, but not behind a reference (`match *r` gives E0004).
- **Gain:** replaces `enum NoMovingControl {}` and its seven derives with nothing to write.
- **Verdict:** wait for a toolchain bump. Enabling a gate for a cosmetic change is not worth it during the freeze, and an empty enum has the same layout properties.
- **Virgil:** there is no never type. "Stores nothing" is `void` (verified zero-sized). "Cannot be constructed" has no verified counterpart.

**`#[diagnostic::on_unimplemented]` on the selected-only traits** (`rust2/22_selected_only_diag.rs`).
- **Verified on all three toolchains.** Calling `ObjectAccessAddressing` on the unselected mode prints "`Table` is not the addressing mode selected for this build" with notes naming `addressing/offset.rs` and `state/table_mutator.rs`. Calling `CommitDriver` on the unselected visibility prints "`Mvcc` has no commit driver in this build" with a note naming `vm/libcalls/single_version_commit.rs` and `vm/libcalls/mvcc_commit.rs`.
- **Gain:** the third-mode author learns where the impl goes from the error.
- **Zero cost:** diagnostics only.
- **Virgil:** no custom text, but the conformance witness gives a located error (section 3.4).

**Mode checklist** (`rust2/28_mode_checklist.rs`).
- A stable replacement for v1's `trait_alias` idea: `trait AddressingMode: Addressing + CommitAddressing + …` with a blanket impl, `const fn assert_mode<A: AddressingMode>()`, and `const _: () = assert_mode::<Offset>();`.
- **Verified on `nightly-2026-07-03` and 1.100.** With one sub-trait impl removed, the build fails with "`Offset` is not a complete addressing mode" and the note listing the sub-traits.
- **Portability:** it relies on a blanket impl, which Virgil lacks; the Virgil counterpart is the witness object.

**Associated-type bound on the bundle** (`rust2/23_bundle_bound.rs`).
- **Verified on all three.** The bound is stated once on `type Addressing` and generic state code needs no `where`.
- v1's `rust/03b` still holds on `nightly-2026-07-03`: a `where` on a projection of `Self` is implied; a `where` on another type is not (E0277).
- **Virgil:** the field types of the `Bundle` class play this role.

**`const { assert!(…) }` rules** (`rust2/24_const_rule.rs`).
- **Verified on all three;** the broken mode fails with the message at compile time.
- The item-level `const _: () = assert!(…)` lines in `addressing.rs` already cover the selected mode. The inline form is for rules inside generic code, where it is a post-monomorphization error.
- **Virgil:** `virgil2/a/Rules.v3` puts the rule in a component initializer, which the compiler executes. A violated rule stops the build with `ExceptionInInitialization` and a trace to the rule's line; the component is reported dead, so it costs nothing at run time (verified both ways).

**`if let` guards (1.95):** usable in `match` over `RefClass`, a readability point only. Not evaluated further.

### 2.3 Feature table, re-verified

"Compiled" means on `nightly-2026-07-03`. "Stable" entries were also built on 1.100. "Online" means absent from, or present in, the releases.rs pages for 1.93 to 1.101. Version numbers older than 1.93 are from memory.

| Feature | Use here | Example and result | Status and how verified | Verdict | Ports to Virgil? |
|---|---|---|---|---|---|
| Associated-type bounds implied | bundle bound | `rust2/23`; compiled, stable | stable (1.79 from memory; builds on 1.95 and 1.100) | **use** | yes: class field types |
| `cfg_select!` | `Selected*` aliases | `rust2/20`; compiled, stable | stable 1.95 (online, and compiled) | **use** | yes: file list |
| `#[diagnostic::on_unimplemented]` / `do_not_recommend` | selected-only traits, checklist | `rust2/22`, `rust2/28`, `rust/10`; compiled, stable | stable (1.78, 1.85 from memory; builds on 1.95 and 1.100) | **use** | partly: located type error, no custom text |
| Inline `const { assert! }` | rules in generic code | `rust2/24`; compiled, stable | stable (1.79 from memory; builds on 1.95 and 1.100) | use where needed | yes: compile-time initializer |
| `#[repr(transparent)]` word newtype | `type Ref` | `rust2/26`; compiled, stable | stable | after freeze | yes: `#unboxed` variant |
| Never type | uncompiled variant's types | `rust2/21`; 1.100 yes, 07-03 only with gate | stable 1.100 (online, and compiled) | after toolchain bump | no |
| GATs | `Visibility::State<A>` | in use | stable (1.65 from memory) | keep | **no**: becomes an extra class type parameter |
| `trait_alias` | name for a complete mode | `rust/01`; compiled | unstable (online: not listed) | skip; `rust2/28` is stable | n/a |
| `associated_type_defaults` | `type Prepared = ();` once | `rust/02` compiled; `02b` fails as expected (a default body cannot assume the default type) | unstable (online) | minor | n/a |
| `impl_trait_in_assoc_type` | hide staging types; commit session | `rust/04`; compiled | unstable (online) | optional | no: Virgil has no opaque types |
| Return-position `impl Trait` in traits | cannot replace `Targets` (reasoning only) | not compiled | stable (1.75 from memory) | not applicable | n/a |
| `adt_const_params` | mode as const generic | `rust/05`; compiled | unstable (online) | avoid | no |
| `min_generic_const_args` | consts in types; bounds on facts | `rust/07a` compiled on all three nightlies; `rust/07b` compiles on 04-03 and 07-03, **fails on 09-02** | unstable, in flux (compiled; online) | not during a freeze | no: Virgil has no consts in types |
| `const_trait_impl` | derived facts as const methods | `rust/06` compiled with `const impl Trait for T`; the `impl const` spelling is **rejected on 07-03** and 09-02 | unstable, syntax moving (compiled; online) | skip | n/a |
| `min_specialization` | default no-op hooks | `rust/08`; compiled | internal; full specialization unsound (memory) | avoid | **no**: relies on coherence |
| `negative_impls` | "never implements" | `rust/09`; compiled | unstable (online) | skip | no |
| `fn_delegation` | forwarding layers | `rust/11`; compiled | unstable, incomplete (online) | avoid | n/a |
| contracts | pre/postconditions on codec hooks | `rust/12` compiled and ran; enforcement **not verified** | experimental (online: not listed) | skip | n/a |

All of these are compile-time constructs except contracts.

---

## Part 3. The same interface in Virgil

Scope: a proposal for a new Virgil implementation, not a description of Wizard's transaction code. Wizard was consulted only for conventions: its build script selects a target by passing a different file list, and both lists define a component of the same name.

### 3.1 What the language gives and lacks

Grounded in `virgil/doc/virgil-grammar.ebnf`, `virgil/doc/tutorial/`, and the Aeneas sources under `virgil/aeneas/src/`.

- **Declarations** (grammar, `ToplevelDecl`): `class`, `component`, variant `type`, `enum`, `layout`, top-level `var` and `def`. Members of a class or component are fields, methods and constructors (`Member ::= DefMember | NewMember | VarMember`).
- **No type aliases and no type members.** `type` declares only a variant. The only aliases are built in (`int`, `long`, `byte`, `string`).
- **No traits or bounded type parameters.** Type parameters are unconstrained ("any type can be substituted… even `void`", `Typeparams.md`). `doc/ideas/Traits.v3` is a sketch; neither `trait` nor `adapt` is in the grammar.
- **Whole-program specialization.** `aeneas/src/ir/Reachability.v3` performs "polymorphic reachability analysis" and instantiates each polymorphic method per type-argument tuple (`makeMethod`: "fully specialize and normalize the method"). Unreached classes and methods are dropped.
- **Compile-time initialization.** Component fields are computed by the compiler's interpreter (`Components.md`), and a field that holds one value in every live object is folded to that value.
- **One inliner, before specialization.** `SsaEarlyInliner` (`aeneas/src/ssa/SsaInliner.v3`, invoked from `Compiler.v3`) considers only `CallMethod`, `CallClassMethod` and `ClassNew`, that is, calls that are direct in the source. It runs when `InlineEarly` is set (level 3 or higher), or when any `-inline=` pattern is given. A method inlines if it matches `-inline=`, carries the `#inline` hint, or is within 5 blocks and 20 instructions. No later inlining pass was found.

### 3.2 The design: role names, file sets, and a signature witness

There are four parts.

1. **Signature classes** (`virgil2/Sig.v3`) state what each component must provide. A type parameter stands for an associated type; an immutable field stands for a fact or a hook. `Bundle<Tag, S, R, Mu, P>` holds one signature object per component.
2. **Each variant is a set of files that define fixed role names.** For addressing these are the types `RefWord`, `Mutator`, `PreparedCommit`, `StateExt` and the components `Addr`, `AddrMutator`, `AddrCommit`, `AddrGc`. A provided protocol is its own role component, so a shared null implementation is a file: `NoCommitStaging.v3` defines `AddrCommit` and `PreparedCommit` and is added to the file set of any mode without staging.
3. **The bundle is the file list.** The table build is `ModeTable.v3 + NoCommitStaging.v3`; the offset build is `ModeOffset.v3`. Shared code (`State.v3`, `Pipeline.v3`) is written once against the role names.
4. **A conformance witness** (`virgil2/a/Conformance.v3`) constructs the `Bundle` from the selected components. It is never called. The compiler type-checks it in every build and then removes it.

```
// Sig.v3 (excerpt)
class AddressingSig<Tag, R>(
	kind: AddressingKind, rootSlotBytes: int, relocation: bool,      // facts
	classify: R -> RefClass, encodeVolatile: u32 -> R, bits: R -> u64) { }   // hooks
class CommitStagingSig<Tag, S, R, P>(
	prepare: S -> P, publish: (S, P, Array<R>) -> void, afterCommitPoint: S -> void) { }
class GcFormatSig<Tag>(selectionMagic: string, controlClassCount: int,
	witnessesSurvivors: bool, copiesSurvivors: bool) { }
class Bundle<Tag, S, R, Mu, P>(addressing: AddressingSig<Tag, R>, mutator: MutatorSig<Tag, S, Mu>,
	commit: CommitStagingSig<Tag, S, R, P>, gc: GcFormatSig<Tag>) { }

// a/Conformance.v3 (excerpt)
component Conformance {
	def bundle = Bundle<SelectedTag, TxnState, RefWord, Mutator, PreparedCommit>.new(
		AddressingSig<SelectedTag, RefWord>.new(Addr.kind, Addr.rootSlotBytes, Addr.relocation,
			Addr.classify, Addr.encodeVolatile, Addr.bits), … );
}
```

### 3.3 Rust and Virgil side by side

| Concept | Rust (recommended shape) | Virgil (this design) | Static in Virgil? |
|---|---|---|---|
| Component interface | trait with static fns, consts, associated types | signature class; type parameters, immutable fields | n/a (a specification) |
| Variant | type implementing the trait | file defining the role components and types | yes |
| Fact | associated `const` | `def` field of a role component | yes; folds |
| Associated type | `type Ref`, `type Mutator`, … | role-named type declared by the variant's file | yes; `#unboxed` variants are flattened |
| Hook | `A::classify_ref(raw)` | `Addr.classify(w)` | yes; direct and inlinable |
| Bundle | `TransactionComponents` with associated types | the file list; `Bundle` class as its type | yes |
| Selection | cfg-gated alias, or `cfg_select!` | file list in the build script | yes; two modes is `TypeRedefined` |
| Provided protocol with shared null impl | `type Commit = NoCommitStaging` | add `NoCommitStaging.v3` to the file set | yes |
| "What must a mode provide" | checklist trait and `const _` assertion; `on_unimplemented` | `Conformance.v3` | yes; dead in the binary |
| Selected-only trait | `ObjectAccessAddressing` for the selected mode only | every role component is selected-only; the witness lists what shared code may call | yes |
| Per-variant state, zero-sized when unused | `Visibility::State<A>`, `()` | state inside the variant's own class; or a type parameter instantiated with `void` | yes |
| Compatibility rule | `const _: () = assert!(…)` | component initializer that traps (`Rules.v3`) | yes; dead in the binary |
| Both modes type-checked in one build | yes (object table compiled into offset builds) | **no** in this design; only in design B (3.5) | |

### 3.4 Evidence for the worked component

Compiler: `virgil/bin/stable/x86-64-linux/Aeneas` (III-10.1905); `bin/v3c` in the checkout is a dangling symlink, so the binary is called directly. `virgil2/run.sh` reruns everything:

```sh
V=<virgil checkout>/bin/stable/x86-64-linux/Aeneas
SHARED="Sig.v3 a/State.v3 a/Pipeline.v3 a/Conformance.v3 a/Main.v3"
$V -run $SHARED a/ModeTable.v3 a/NoCommitStaging.v3 5          # exit 65
$V -run $SHARED a/ModeOffset.v3 5                              # exit 80
$V -target=x86-64-linux -O2 -output=$OUT -print-ssa=CommitPipeline.commit $SHARED a/ModeOffset.v3
$V -target=x86-64-linux -O2 -inline='Addr*.*' -output=$OUT -print-ssa=CommitPipeline.commit $SHARED a/ModeOffset.v3
$V -target=x86-64-linux -O2 -output=$OUT -print-dead-code $SHARED a/ModeTable.v3 a/NoCommitStaging.v3
```

Both exit codes match the hand-computed results (65, and 1104 mod 256 = 80).

**Calls in the optimized SSA of `CommitPipeline.commit`** (the shared consumer of codec, mutator and commit staging):

| Options | Table build | Offset build |
|---|---|---|
| `-O2` | 5 direct calls: `Addr.classify`, `AddrCommit.prepare`, `.publish`, `.afterCommitPoint`, `AddrMutator.invalidate` | the same 5, direct |
| `-O3` | 1 direct call (`AddrCommit.publish`) | 2 direct calls (`Addr.classify`, `AddrCommit.publish`) |
| `-O2 -inline=Addr*.*` | no calls | no calls |

There is no indirect call in any configuration.

**Facts fold.**
- `GcControl.sealBytes` compiles to `ret #104` in the offset build.
- `GcControl.proofIsCopy` compiles to `ret #false`.
- The `if (Addr.rootSlotBytes == 16)` branch is gone in both builds. The offset build adds 1000 unconditionally; the table build has no such instruction.

**The unselected mode is not in the build**, because it is not in the file set. The table build's dead-code report also lists `Conformance`, every signature class and `SelectedTag` as dead: the witness costs nothing.

**The witness catches mistakes.**
- Changing `Addr.bits` to return `u32` gives `[a/Conformance.v3 @ 7:61] TypeError: expected RefWord -> u64 in call, got RefWord -> u32`.
- Removing `encodeVolatile` gives `UnresolvedMember: type Addr has no such member "encodeVolatile"`, also at the witness line.

**Inlining.** `#inline` on a method is accepted by this compiler. It has no effect at plain `-O2`; with `-O3` or `-O2 -opt=InlineEarly` the call disappears.

**Layout** (`virgil2/Layout.v3`, `-print-mach-fields`).
- `Holder<void>` has no slot for the `void` field: `before` is at offset 4 and `after` at offset 8.
- `Holder<Nothing>`, where `Nothing` is an empty `#unboxed` variant, keeps a 4-byte slot.
- So zero-sized per-variant state needs `void` through a type parameter, or the state must live in a class the variant owns (as `Mutator` does in the example). A role-named empty type is not free.

### 3.5 The alternative: a bundle value with a phantom tag (design B)

`virgil2/b/` passes the `Bundle` as a value to `class TxnStateG<Tag, R, Mu, P>` and to generic consumers. Both modes live in one program. This is the form to use when one binary must hold two variants, such as a test that compares them.

- **All calls direct** with 9 hooks, a generic method calling another generic method (`commit` calls `countPersistent<Tag, R>` and `GcControlG.sealBytes<Tag>`), and a generic null staging (`NoCommitStaging.prepare<S>`). No indirect call in either instantiation.
- **Facts fold** through two levels: `s.k.gc.controlClassCount` gives `ret #64` and `ret #104`, and `s.k.addressing.rootSlotBytes == 16` leaves no comparison.
- **The phantom tag is required.** v1's `virgil/Same.v3` showed that two signature objects with the same type arguments become an indirect call and an unfolded fact. A distinct `Tag` per variant restores both. The rule is one signature object per type instantiation.
- **Hooks cannot be inlined here.** With `-inline=*Mode.*,NoCommitStaging.*` the directly called generic helper was inlined, but every hook reached through a signature field stayed a call. The reason is in 3.1: the call becomes direct only after specialization, and the inliner has already run.
- **An offset-only program** reports `TableMode`, `TableTag`, `TableMutator` and `NoCommitStaging` as dead.
- **Cost in source:** every associated type is a type parameter on every user (`TxnStateG<OffsetTag, u64, DirectMutator, PreparedDirect>` is written out eight times in `b/Modes.v3`), because there are no aliases.

**Recommendation for Virgil:** design A (role names, file sets, witness) for the engine, because hot hooks must inline. Design B only where two variants must coexist.

### 3.6 What Virgil cannot express, and the workaround

| Rust feature the interface relies on | Virgil workaround | Cost |
|---|---|---|
| Traits as checked signatures | signature class and conformance witness | one witness file per bundle; the error has no custom text |
| Associated types (`A::Ref`) | role-named types in the variant's file (A); type parameters (B) | A: one variant per build. B: parameters on every user |
| Type aliases (`SelectedAddressing`) | the role name is the alias; a class can be "aliased" by a subclass (not tested) | none in A |
| Associated-type projections in signatures (`TransactionStateG<Self::Components>`) | shared state class named directly (A); state type as a parameter `S` (B) | B: recursive type arguments written out |
| GATs (`Visibility::State<A>`) | an extra class type parameter | verbosity |
| Blanket impls and coherence (`impl<A> CommitStaging<A> for NoCommitStaging`, the checklist trait) | a file reused across file sets (A); generic component methods (B, verified) | none at run time |
| Consts in types (`[u64; CONTROL_CLASS_COUNT]`) | arrays are sized at run time; the fact folds as a value | array length is a run-time field and accesses are bounds-checked unless the compiler removes the check |
| Bounded generics (`K: TransactionComponents`) | unconstrained parameters and the signature object | errors appear at the use, not at the bound |
| Both variants type-checked in every build | CI builds every file set; or design B | build matrix |
| Per-item inlining control (`#[inline]`, `#[inline(always)]`) | `#inline` hint, `-inline=` patterns, `-O3` | only source-direct calls inline |
| Uninhabited types (`!`, empty enums) | none verified | "cannot exist" is not expressible; `void` covers "stores nothing" |
| Compile-time assertions | component initializer that traps | no custom message; a stack trace to the rule |

### 3.7 Other languages

From general knowledge, not experiments. Zero cost needs static resolution, per-implementation specialization, unboxed implementation types, and inlining across the boundary.

- **Given by the language:** Rust, C++ templates, Zig comptime.
- **Depends on the optimizer:** OCaml functors (flambda), Haskell classes (`SPECIALIZE`).
- **Not given:** Go generics (dictionaries per GC shape), Java (erasure). C# specializes struct type arguments.

Virgil sits in the first group for dispatch and in the second for inlining.

The provided-protocol shape of 1.4 is the ML reading of the component: a mode is a structure with sub-structures (`Commit`, `Gc`, `Homes`, …), and consumers are functors over the sub-structure they use. That is why it ports to every row above, while "one trait with 60 hooks" ports only as one big record. Only languages with nominal signatures check an implementation against the interface before a client is instantiated: Rust traits, ML signatures, C++ concepts, Haskell classes, C# interfaces, and Virgil's signature class with a conformance witness. File-set selection alone and Zig duck typing do not.

---

## What was and was not verified

**Verified by compiling or running**
- Every Rust example on `nightly-2026-07-03`; every stable-claimed one also on 1.95 and 1.100 (`rust2/remote_run.sh` is the script run on the build server).
- The toy const-move disassembly identity on `nightly-2026-07-03` and 1.100.
- Every Virgil claim in 3.4 and 3.5, with the stable Aeneas binary (`virgil2/run.sh`); rerun independently when this revision was saved.

**Verified online**
- The release contents of 1.93 to 1.101, from releases.rs only.

**Not verified**
- Nothing was built or measured in the real crate. The disassembly-diff method is proposed, not run.
- Version numbers of stabilizations before 1.93 are from memory.
- Whether contracts are enforced; whether `#[inline]` attaches to a `reuse` item.
- Whether the `dyn Any` downcast in `store.rs` is folded in table builds.
- Virgil: no timing of any kind; the subclass-as-alias idea; a later Aeneas than the stable binary (the checkout's sources contain the same single inliner); a way to express an uninhabited type.
- The 460 `cfg` occurrences are counted, not classified. `TxDurableLogBackend` was not analysed.
