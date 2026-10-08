# Meeting-driven correctness coverage

## Current priority

Close the semantic and feature-coverage gaps from the meetings before further
profiling, optimization, larger benchmarks, or hardware crash experiments.
Existing benchmark artifacts remain available, but are not the next work item.
Passing a broad suite does not by itself prove every meeting example works.

The current representation, retention, permission, and boundary design is
explained in [Object identity and lifetimes](transaction-object-identity-and-lifetimes.md).

The gate is: a meeting requirement has an explicit source-language contract,
agrees with the proposal where applicable, and has a named positive and/or
negative executable test at the layer where it is promised. Runtime-only
coverage must not be presented as Kotlin or live-reopen coverage.

## Sources and interpretation

Existing captions under `/mnt/nas-storage/Footages/` supply these anchors:

| Meeting | Relevant discussion |
| --- | --- |
| `2026-09-03 20-07-04.srt`, 27:24–30:10 | Explain transactional Kotlin semantics; do not equate every allocated transactional object with durable state |
| `2026-09-09 13-02-50.srt`, 04:19–04:53 | Identify persistent roots |
| Same meeting, 12:49–13:18 | Discuss possible persistent tables; a design possibility, not an implemented table-recovery contract |
| Same meeting, 18:44–30:34 | Promote reachable new objects through changed roots **and existing persistent objects**, transitively |
| `2026-09-10 20-09-38.srt`, 43:26–51:22 | Preserve references in locals, the working stack, and other live locations when object representation changes |
| Same meeting, 47:20–50:12 | Outer locals retain identity with no permission; a later transaction reacquires access; permissioned locals need cleanup |
| `2026-09-16 15-47-34.srt`, 41:25–41:52 | `z = x.next; x.next = null` copies a reference, not the object; clearing the field does not clear `z` |
| Same meeting, 43:07–54:39 | Allocation, permission subtyping/casts, the `$tmp` alias, and transaction-boundary cleanup |
| Same meeting, 59:13–1:01:40 | Local types do not change; permission aliases are differently typed locals holding the same identity |
| Same meeting, 1:12:23–1:13:58 | Straightforward per-access casts are acceptable; avoid investing in optimization yet |

These are automatically generated captions. Words such as “right/write” and
“route/root” need interpretation against the proposal and the written code
example, not literal treatment as instruction names. The September 2 transcript
also supplies concurrency/serialization context; the September 3 afternoon
transcript is not the source of the permission code example.

The proposal used by the test harness is
`../wasm-persistence/proposals/simple-transactions/MVP.md`, with fixtures under
`../wasm-persistence/test/core/simple-transactions/` and `tsimd/`. In particular,
its **Locals** section requires nulling permissioned locals on success but does
not prescribe restoring them on failure. Wasmtime restores entry locals;
Kotlin explicitly promises local-assignment rollback. These are not identical
levels of guarantee.

`2026-09-17 20-16-28.mp4` is present, but no corresponding SRT was found. No
requirement is attributed to that untranscribed recording in this audit. This
document is not a claim to have covered every recording on the NAS.

## Coverage map

“Covered” below means the named scenarios have executable evidence, not a
universal proof. “Partial” and “deferred” are deliberately not called complete.

| Requirement | Evidence | Status / remaining boundary |
| --- | --- | --- |
| Initialized, typed persistent global declarations | `kotlin_annotated_global_initialization_is_atomic_and_idempotent`; bank/reopen fixtures use `@TxnPersistent` | Covered for supported Kotlin object roots; checked storage rejects scalar/imported roots |
| Reachability through newly changed persistent fields, without replacing the global root | `meeting_attach_detach_aliases_and_permissions_survive_live_reopen`; `transaction_local_commit_persists_only_root_reachable_graph` | Combined live-reopen scenario added; full reachability universality is not inferred from one graph |
| Shared identity and cycles across allocation/promotion | `transaction_local_object_promotion_preserves_cycles`; `transaction_materialized_promotion_preserves_shared_graph_identity`; meeting contract test | Covered scenarios include shared children, cycles, and both GC collectors |
| Escaping a transaction without persistent reachability must not cause persistence | `meeting_local_only_escape_is_volatile_until_root_attachment`; `transaction_escape_retention_preserves_only_live_cyclic_array_graphs`; compiled Kotlin detach test | Local/result preservation records escape roots, not durable roots; volatile graphs survive, later publish with the same identity, and do not create durable object records merely through retention |
| None/read/write subtyping and explicit acquisition | `transaction_permission_validation_rejects_access_without_authority`; `transaction_permission_validation_rejects_array_access_and_widening` | Invalid access and widening rejected; `local.tee` into a none local cannot retain a write-typed stack result |
| `$tmp` writable alias is cleared; outer none alias survives | `transaction_tblock_clears_permissioned_locals_on_successful_exits`; `transaction_permission_identity_lifecycle_matrix`; meeting contract test | Covered success exits include branches and returns; meeting test checks cleanup immediately after allocation and detachment |
| Detached `z` survives and obtains fresh access later | Meeting contract test; `successfulDetachExample`; `kotlin_successful_detach_preserves_identity_and_scalar_readout` | Exact successful detach now runs in compiled Kotlin with later mutation, reattachment, alias equality, and unchanged scalar readout; both collectors and memory/file-backed modes |
| Scalar assignment readout, transaction results, nullable/reference/Unit results | `kotlin_inline_transactions_publish_locals_and_restore_them_on_abort`; `kotlin_checked_results_box_and_unbox_scalars_without_leaking_permissions`; Kotlin `valueExample` | Covered compiled Kotlin cases; copied scalars do not export mutable reference authority |
| Explicit abort including code zero; object/array/root/local rollback | `kotlin_checked_transaction_end_distinguishes_commit_from_zero_code_abort`; lifecycle matrix; checked reopen abort tests | Covered source contract; arbitrary ordinary heap/host effects are not rolled back |
| Every live reference location is accounted for during representation changes | `meeting_native_caller_and_operand_aliases_survive_helper_promotion`; native ordinary-global, local, result, externalized operand-stack/GC tests; lifecycle matrix | Caller parameters/locals, operand aliases, ordinary globals, nested helper results, and regular/tail-call entry paths now tested together across promotion, abort zero, and GC; exceptional exits and other call forms still need the same audit |
| Ordinary allocation becomes transactional without explicit conversion syntax | `rewrite_implicitly_accepts_ordinary_ref_passed_to_persistent_constructor_field` and other implicit-conversion tests; actual Kotlin bank | Covered supported capture/copyable paths; unsupported mixed heaps and external references reject rather than silently persist |
| Structs, arrays, primitive values, strings, runtime metadata, and function/type identity | Native proposal corpus; Kotlin bulk-array/results tests; checked type rebinding and recovered interface dispatch | Covered selected native and Kotlin paths; imported/host function codecs and general external-reference persistence remain unsupported |
| Reopen restores actual live roots and execution continues | `checked_module_reopen_preserves_live_graph_and_subsequent_commits`; `kotlin_bank_reopens_live_roots_and_continues_transactions`; public storage tests | Covered exact-module, single-instance topology; no schema upgrade or general multi-module contract |
| Transactional globals/tables/linear memory and segments at the Wasm layer | Proposal corpus; MVCC global/table/segment runtime tests | Lower-layer execution coverage exists; this is not Kotlin persistent-table or certified persistent-linear-memory support |
| Visibility/conflicts preserve the selected concurrency semantics | Snapshot/certification/runtime tests and labelled MVCC conflict fixture | Single-version and MVCC are distinct profiles; adapted MVCC expectations are not unmodified proposal conformance |
| Nested blocks, helpers, exceptions, and unsupported control flow | Joined-`tblock` runtime test; native exception/call corpus; Kotlin rewriter rejection tests | Joined blocks are not independent nested transactions; arbitrary Kotlin catches/escaping returns and asynchronous cancellation are not claimed supported |

The stable-handle implementation need not numerically rewrite every reference
just because a payload moves. The meeting's observable requirement is that no
live alias becomes stale, identity is preserved, and authority does not escape.
Root enumeration/rebinding and permission cleanup still need tests; stable IDs
alone are not a proof that every live location was found.

### Why native promotion does not require rewriting stack slots

A native Wasm `tref` contains a process-local handle, not the backing storage
`ObjectId` or payload address. Promotion may allocate a different backing
`ObjectId`; `finalize_transaction_local_objects_after_promotion` rebinds the
original handle to that persistent object in the shared object table. Workspace
materialization similarly preserves raw handles while changing their targets.
For escaped-only objects, finalization instead binds the handle to volatile
shared storage; this does not write a durable object record. Both paths follow
the current graph and preserve aliases rather than copying per local variable.
Every existing stack/local alias containing that handle therefore continues to
resolve without visiting and rewriting its slot.

That is an alternative to the meeting's direct-ID stack sweep, not a relaxation
of its identity contract. If references instead embed IDs or addresses that
change, every live occurrence must be rewritten or use a forwarding mechanism.
Ordinary moving-GC reference tracing, permission-local cleanup, and retaining
escaped transaction-owned objects remain separate correctness obligations.
Stable handles alone do not establish complete tracing coverage or safe future
reclamation.

## New combined regression

`tests/transaction_meeting_contract.rs` combines the meeting examples rather
than testing them only in isolation:

1. Start with an already committed root.
2. Allocate a cyclic child graph, retain the same object in none and write
   locals using the valid `local.tee $writer; local.set $x` ordering, and attach
   it through fields of that root without replacing the root itself.
3. Check read/write local cleanup and collect ordinary GC.
4. Copy `x.next` into `z` and its scalar field into an outer scalar; clear
   `x.next`, check permission cleanup again, and collect GC while `z` survives.
5. Reacquire write access in another transaction, mutate `z`, and reattach it
   through a different field. The copied scalar remains its earlier value.
6. Check aliases/cycles and live data after another GC, then reopen using the
   public API in a fresh Engine with perturbed type registration.
7. Check the recovered graph and acquire fresh write permission for another
   committed update.

The matrix runs in memory and with checked file-backed storage, with both
copying and deferred-reference-counting GC. The test does not claim that a
detached local becomes a durable root: it explicitly reattaches `z` before the
Store is closed. The separate reachability unit test covers discarded garbage.

`meeting_native_caller_and_operand_aliases_survive_helper_promotion` keeps the
same native reference in caller locals, an ordinary global, an operand-stack
slot, and helper parameters/results. A callee publishes it and triggers GC
before returning. Both ordinary and tail-call entry paths run, followed by an
aborted mutation/root replacement with code zero and another GC while the
operand alias remains live. Permission locals must be null at the boundaries;
the durable root must still reopen with value 42. Both collectors and storage
modes run. This is a targeted cross-frame proof, not a universal stack-sweep
or exception-coverage claim.

The compiled Kotlin `successfulDetachExample` executes the exact successful
`z = x.next; x.next = null` sequence, retains identity outside the transaction,
mutates `z` in another transaction, and reattaches it. The integration test
checks native transactional reads/writes reachable from the exported function
(including the compiler's export wrapper), then executes it repeatedly with
both collectors and storage modes. Checked file-backed execution uses normal
public storage/instantiation APIs; the in-memory fixture explicitly registers
the module's durable function identities using the existing test helper.

## Correctness-first continuation

1. Complete the **native live-location matrix** beyond the newly combined
   caller/operand/helper tests: exceptional exits, indirect/reference calls,
   and permission-bearing call boundaries. First identify existing tests; add
   only missing positive and negative combinations.
2. Keep the **exact successful detach example in compiled Kotlin** as a
   regression. It now checks source behavior, lowered native operations, and
   execution; exceptional/control-flow cases remain a separate coverage task.
3. Close **type/operation and rejection coverage** for supported fields, arrays,
   initialization, helper/dispatch calls, and frontend control flow. Clearly
   separate native Wasm support from Kotlin support and persistence support.
4. Keep the matrix and the semantics document synchronized. Only mark a feature
   complete at the promised layer after its tests run, including negative cases.

Do not introduce `pglobal`: it is absent from the proposal we use, and the user
explicitly excluded it. Permission-shadow optimization is optional, not a
correctness prerequisite. Persistent tables, general mixed-heap tracing,
cross-module schema evolution, arbitrary effect rollback, and independent
nested transactions need separate approved contracts, not silent expansion of
the current Kotlin model.

## Validation on 2026-10-04

- The six targeted integration suites passed **43 tests per profile**, using
  `transaction` and `transaction,transaction-mvcc`. These include the new meeting
  regression, public storage/reopen/boundary tests, persistence fixtures, and
  all 13 Kotlin toolset tests. The actual Kotlin Gradle build ran successfully;
  this was not an environment-skipped Kotlin run.
- The transaction proposal corpus passed **173 tests per profile**. The MVCC
  run uses its labelled conflict expectation adaptation; it is not a claim of
  unmodified proposal conformance.
- Wasmtime library tests passed **1,211** in the default profile and **1,342**
  with `transaction-mvcc`, with eight existing ignored tests in each run.
- The full transaction-tools package passed **143 tests**, with no failures.
- `git diff --check` and the new regression's targeted `rustfmt --check` passed.

Green suites establish the tested contracts, not universal feature coverage.
The partial and unsupported entries above remain explicit follow-up work.

The follow-up added one Kotlin and one native meeting test. All **14 Kotlin
toolset tests** and both native meeting tests passed in both profiles, with the
real Gradle build. The new native test covers
regular/tail-call paths repeatedly in each collector/storage combination.

The escape-retention correction was reproduced first: a local-only cyclic graph
increased durable object winners from one to three. After the fix, retention,
mutation, graph growth, and explicit abort leave one winner; successful root
attachment creates three and the graph reopens with its latest values. A
discarded allocation, a host-held reference result, and the superseded volatile
child are not published. The host-held result remains usable after GC and after
the separate graph is attached; aborting attachment does not publish the graph.

The corrected suites pass **46 targeted integration tests per profile**,
including **14 real Kotlin toolset tests** and **three meeting regressions**.
The proposal corpus passes **173 per profile**, with the same MVCC adaptation
qualification. Library suites pass **1,212 / 1,343**, respectively, with eight
existing ignored tests each. Prepared-retention failure/abort and cyclic
struct/array identity have dedicated unit coverage. The previous bank test no
longer requires incidental durable function records from unrooted runtime
objects; any present identities are still validated, and actual recovered
interface dispatch remains tested by the checked Kotlin reopen fixture.
The full transaction-tools package also passes **143 tests**, and targeted
formatting and `git diff --check` pass. These results do not certify general
mixed-heap tracing, all exceptional live locations, or physical power loss.

## Reference escape route audit

This inventories the storage and control-flow route classes exposed by the
current core Wasm/runtime API, not every possible program or future proposal.
An escape is a reference that must remain meaningful after the owning workspace
is finalized. Persistence, permission cleanup, and ordinary GC tracing are
different obligations. Native handles intentionally do not appear as ordinary
GC pointers in the existing GC stack maps.

### Route inventory and solutions

| Route | Current evidence/status | Solution or remaining proof |
| --- | --- | --- |
| Current-frame none locals/parameters, assignment, `local.tee` | Compiler `translate_transaction_preserve_locals` registers none locals at owning structured exits; lifecycle matrix covers aliases and branch exits | Keep typed escape registration, not durable promotion; test nullable/non-null, repeated overwrite, and read/write cleanup independently |
| Block/function results and operand-stack values | Owning block exits and tfunc returns register declared native results; multi-result/branch tests exist | Test each transfer form with a freshly allocated graph, not only an already retained/persistent object; determine whether each live operand is a result, an argument, or a caller-owned value |
| Caller frames and direct helper calls | `caller_frames_preserve_volatile_graphs_and_transaction_authority` covers caller-only fresh locals/operands, owned/joined callees, commit/abort, and GC | Joined callees leave the caller's workspace and authority active; owning exits register surviving typed results/locals. Selected host commits and suspended/exceptional frames remain outside this evidence |
| Indirect calls and `call_ref`/`tcall_ref` | New call-frame matrix passes native graph arguments/results and caller aliases through ordinary and transactional dispatch, including both dispatch-frame kinds | Ordinary function tables are reached through ordinary bridges when the caller is a tfunc; actual transactional-table routes are memory-only. This is not coverage of aggregate-reference ordinary tables or every invalid target |
| Direct, indirect, and reference tail calls | New call-frame matrix, host-tail results, cross-module ordinary target, and 10,000-step mixed proper-tail chain | Ordinary targets now claim transferred ownership; joined transactional targets no longer reject the active caller transaction. Arguments/results preserve graph identity without retaining dead tail frames |
| Defined ordinary globals | `transaction_preserve_global_refs` visits defined native globals across instances | Keep them volatile escape roots. Test nulling, overwrite, and exact external wrappers. Ordinary assignments are not transactional rollback effects |
| Imported/host-created ordinary globals | Commit enumeration skips imports with no defined-global index; an imported global owned by another Wasm instance may still be visited there | Audit host-created global ownership explicitly. Enumerate unique underlying native global storage, including imports, or register its native identity on writes. Do not infer coverage from defined-global tests |
| Ordinary tables containing native aggregate references | **Confirmed compiler panic** on the probe below; no equivalent ordinary-table escape enumeration was found | First reject unsupported native aggregate table types with a normal compilation error, including unused/null-only declarations. Full support later requires raw-handle-safe get/set/init/fill/grow/copy, segment/import handling, host API rooting, and table-cell escape enumeration |
| Transactional tables/elements | Commit promotion examines staged transactional table elements; typed transactional indirect-call tests exist | Audit operation/type support separately from ordinary tables. Keep checked durable table storage unsupported until its codec/recovery contract exists; do not use a table panic fix to silently promise persistent Kotlin tables |
| Native struct fields and array elements | Finalization follows escape roots and staged volatile owners, using current staged payloads; selective cyclic struct/array tests pass | Preserve one mapping across shared children, cycles, array bulk operations, and simultaneous durable/volatile reachability; retain late-attached children without publishing the volatile owner |
| Ordinary GC structs/arrays holding native references | The prototype explicitly rejects mixed native fields at compilation/host allocation boundaries | Keep fail-closed behavior until a mixed-heap tracing contract is approved; do not scan arbitrary ordinary object bytes for native-looking integers |
| Wasm-to-host parameters captured during an active transaction | The reproduced dangling handle is fixed by registering native parameter identities at the common host-call trampoline before the callback runs; successful callback results are now registered there too, covering fresh reentrant allocations returned to a tail caller | Keep host visibility separate from persistence and authority; typed/dynamic regressions cover capture and host-tail results. Registration retains graphs as volatile on success, while newly allocated captured identities are invalidated on abort |
| Host-held committed results, opaque host data, extern wrappers | Post-commit holder coverage remains; new typed/dynamic callback tests retain exact externalized native identities using owned GC roots, including nulls, i31, opaque host values, and abort | Only the known native wrapper payload is interpreted; arbitrary Rust/extern host data is not traversed or made durable automatically. Embedders must still retain ordinary GC references with the normal owned-root API |
| Host reentrancy and host-selected commit/workspace switching | Spectest workspace switching materializes local objects and carries workspace state; selected commit APIs bypass compiler-owned structured exits | Distinguish test/scheduler APIs from supported application calls. Prove caller-root availability before a selected commit, or restrict such commits while Wasm frames are active; keep independent source nesting unsupported |
| Exception payloads, `throw`, `throw_ref`, and caught unwinding | Native payloads are not GC pointers; current test throws an already-existing global reference. Uncaught host-boundary errors perform object-aware abort cleanup | Settle the boundary contract first, then register successful-escape payload roots before cleanup. Test catches inside/outside tblocks, propagation across tfuncs, fresh versus existing objects, rethrow, abort, and permission cleanup. Payload encoding alone does not prove lifetime |
| Startup, const/static references, constructors outside an explicit source transaction | Startup root binding/initializer tests and constructor-boundary helpers exist | Audit startup/constructor ownership and the returned object separately; prove that initialization does not make unrelated allocations durable and that failure cannot leak handles |
| Suspended continuations, stack switching, async cancellation | General Wasm stack-switching paths exist; no combined transaction-native-reference lifetime contract is established. Kotlin async control flow is unsupported | Reject unsupported combinations at the earliest supported boundary until continuation-frame roots, transaction ownership, abort/cancellation, and resume permissions have an approved contract |
| Linear-memory bytes, numeric IDs, host serialization, cross-Store transfer | Native live handles are Store-bound; durable graph records use backing `ObjectId`s. Scalar copies are ordinary values | Never treat numeric words as roots by resemblance. Require explicit validated codecs for serialization; continue rejecting cross-Store/stale identities and unsupported persistent external references |

Nulls and immediate `ti31` values need no aggregate retention. Native function
references, exact external wrappers, and native aggregate handles require
different treatment; exercise these type classes rather than assuming one
generic raw-reference strategy. Kotlin captures/closures represented by native
structs use the native graph route, whereas host closures use the host route.

### Confirmed diagnostic findings

Two temporary probes were run against the current default transaction build.
They were removed afterward rather than leaving failing or incorrect-behavior
assertions in the normal test suite. Their output is in
`/tmp/txn-route-probe.log`; neither route was fixed as part of the initial audit.
The host-capture finding is now fixed by the follow-up below; the ordinary-table
panic remains open.

1. A `tfunc` passes `tstruct.new Foo(42)` directly to an imported host `tfunc`
   whose parameter is `tref tany`. The callback stores its `TransactionAnyRef`
   in Store data and returns no reference. After the owning tfunc commits,
   reading the captured reference in another transaction returns
   `unknown transaction object reference handle`. The earlier host-holder test
   does not cover this, because it captures a reference returned after commit.
2. An ordinary table declared as `(table $saved 1 (tref null $Foo))` receives
   a freshly allocated native object through `table.set` inside a `tblock`;
   another block reads it through `table.get`. Compilation reaches the copying
   collector's ordinary GC read path and panics on `ty.is_vmgcref_type()`.
   This is a rejection/barrier problem before table retention can even be
   certified. Do not describe ordinary native aggregate tables as supported.

Imported globals, exceptional boundary crossing, and suspended continuations
are audit gaps, not reproduced defects in this diagnostic run. The proposal's
exception section explicitly says detailed integration is unfinished and
discusses alternatives; choose and document a supported contract before adding
new transaction exception semantics. Do not invent new proposal instructions.

### Recommended implementation order

1. **Close the remaining demonstrated hole.** Host-parameter escape
   registration and its regression matrix are implemented below. Make ordinary
   native aggregate table types fail closed next. On abort, do not promise
   rollback of arbitrary host effects; captured new identities must be safely
   invalidated unless a separate contract preserves them.
2. **Close global/host ownership enumeration.** Test imports owned by another
   Wasm instance and by the host, deduplicating underlying storage. Verify both
   opaque holder capture timings and exact wrapper identities.
3. **Complete the typed control-flow matrix.** Cover block results/operands,
   caller frames, every call/tail-call form, owner versus joined execution, and
   all branch/return exits with newly allocated nonpersistent graphs. Keep
   static none/read/write rules and transaction-end cleanup independent.
4. **Decide exceptional and suspended-boundary contracts.** Add explicit
   rejection where support is absent. Implement exceptional root handoff only
   for agreed semantics; defer asynchronous/continuation expansion otherwise.

The preferred design remains stable handles plus typed boundary-root collection.
Normalize known escapes through the existing workspace escape-root set; then
run persistent reachability and volatile retention once at finalization. Use
compiler registration where references and ownership are statically known, and
host/container registration where they are opaque to the compiler. Introduce a
distinct typed transaction stack-map/root walker only if the caller-frame audit
demonstrates a supported boundary that cannot be covered by these mechanisms.
Never reuse ordinary GC pointer maps for raw native transaction handles, and
never solve missing roots by persisting every transaction allocation.

### Host-capture lifetime fix

The common `HostFunc::array_call_trampoline` inspects the registered parameter
types before invoking the callback while a transaction is active. It registers
native `tany` handles and the native identities inside exact external wrappers
with the existing workspace escape-root set. Scalars, function references,
ordinary GC objects, and arbitrary host data are not treated as native object
roots. The shared trampoline covers typed, dynamic, and unchecked host callbacks;
the new regressions exercise the typed and dynamic APIs.

Successful finalization retains the captured object's reachable graph in
volatile storage using the original handles. Capturing a reference alone writes
no durable root or object record. A later `tglobal` attachment promotes the
graph without changing those handles. Abort still invalidates new captured
allocations and rolls back mutations of previously retained objects; it does
not undo the host's saved value or other host effects. No stack-frame rewriting
or general stack walker is added.

Registration is conservative: passing a native reference to a host callback
retains it on successful finalization even if the callback does not save it.
This does not add last-host-use reclamation for retained native objects.

Named regressions in `tests/transaction_reference_boundaries.rs`:

- `host_callback_capture_retains_fresh_graph_without_persisting_it` covers
  typed/dynamic callbacks, joined reentrant reads, both collectors, GC inside
  and after the callback, transitive child retention, trap/explicit-`tfail`
  abort, rollback of an existing captured object, no incidental durable records,
  later root publication, continued use of the original reference, and a fresh
  engine's checked reopen.
- `host_callback_capture_retains_externalized_native_identity` covers
  typed/dynamic exact external wrappers with owned GC roots, both collectors,
  null and `ti31` values, unrelated opaque host values, GC, abort, and absence of
  durable publication.

Validation after this fix: all 48 transaction integration tests pass in each of
the default and MVCC profiles. The filtered Wasmtime library transaction suites
pass 786 tests by default and 915 with MVCC, with three existing ignored tests
in each run. Targeted formatting and `git diff --check` also pass. These results
do not close the remaining ordinary-table or caller-frame audit gaps.

### Caller-frame and tail-boundary follow-up

The agreed four work items are implemented for the supported synchronous call
and structured-exit paths: caller-only references, call/tail-call variants,
identity and authority assertions, and fixes for reproduced boundary defects.
The executable matrix is in `tests/transaction_call_frames.rs`; detailed
reproductions and logs are indexed by
`reports/findings/2026-10-04-transaction-call-frames.md`.

Three defects were demonstrated before their fixes:

1. An ordinary helper's transactional tail call rejected an active caller
   transaction. `request_tfunc_tail_start` now requests a new transaction only
   when none is active, and otherwise joins without taking ownership.
2. An owning transactional function's ordinary tail call discarded the owner
   frame without transferring finalization responsibility. Ordinary defined
   Wasm functions now claim pending tail ownership at entry and finalize their
   typed results on return if they own it. Normal direct, indirect, and reference
   tails transfer ownership before eliminating the frame. Joined helpers do
   not finalize or downgrade their caller's transaction.
3. A host tail target returned a newly allocated reference from a reentrant,
   joined Wasm call, but terminal finalization discarded the object. The common
   host trampoline now registers initialized successful results as well as
   parameters while the transaction is active, before leaving its GC root
   scope. Typed and dynamic host callbacks exercise this route.

This does **not** require stack-frame identification or rewriting for the
covered routes. The value carried in a local/operand remains a stable handle;
finalization updates the handle's backing storage rather than the stack slot.
Lifetime is separate: owning exits register none locals and declared results,
host boundaries register native parameters/results, and reachable native
containers retain their graphs. A joined callee cannot finalize the workspace
holding fresh caller references. Tail-eliminated frames have no surviving
locals; the surviving graph must travel through arguments, results, containers,
or registered escapes. Live structured-exit operands travel as typed block or
branch results. Read/write authority is still cleared at the owning boundary,
not at a joined helper return, and a none alias must reacquire access later.

New regression coverage includes:

- Fresh references held only in caller locals or on the operand stack, plus
  shared/cyclic native struct-and-array graphs passed as arguments or returned.
  None of these successful caller/result cases uses a host capture or durable
  root to accidentally keep the graph alive.
- Twelve ordinary/transactional direct, indirect, reference, and tail routes,
  ordinary and transactional dispatch frames, both collectors, memory and
  checked-file storage, and repeated owned/joined commit/abort execution. Two
  additional actual transactional-table routes run in memory storage only.
  The matrix makes 832 scenario calls per feature profile. Abort-only host
  witnesses confirm that newly allocated identities become invalid.
- Eight structured-exit forms, including taken/untaken branches, branch-table
  destinations, outer branches, and returns. Surviving read/write locals are
  cleared; returned identities can be used in a later transaction after GC.
- Rejected permission-result widening, joined helper permission parameters,
  explicit reacquisition, stale nullable read/write aliases trapping, and
  successful use again after those traps.
- Typed/dynamic host-tail results from joined reentrant allocation, with GC,
  both collectors/backends, and no durable object records.
- An ordinary scalar-only module receiving tail ownership from another module
  in memory storage. A later independent abort cannot roll back the earlier
  committed root. Checked cross-module storage is not promised by this test.
- A 10,000-step mixed ordinary/transactional proper-tail chain on a 32 KiB Wasm
  stack, in owning and joined execution. Real tail calls remain tail calls.

Claiming ownership at ordinary function entry is enabled only in transaction
builds. It also applies to modules without native declarations because such a
module may be a cross-module tail target. This adds entry-boundary work; no
performance optimization claim is made. Transaction-enabled serialized engine
metadata is now version 1, and its version participates in compile-cache keys.
Recompile old precompiled modules/caches; a regression rejects version-0
transaction artifacts. **The durable object/storage format is unchanged.**

Validation at this checkpoint:

- All 54 selected transaction integration tests pass in each profile, including
  the six new call-frame tests. The expanded typed/dynamic host matrix also
  passes in the final standalone run of all six tests in each profile.
- Complete Wasmtime library suites pass 1,214 tests by default and 1,345 with
  MVCC, with eight existing ignored tests each. Filtered transaction counts are
  788 and 917, with three ignored each.
- Proposal corpus: 173 passing configurations per profile, with the existing
  MVCC conflict-fixture adaptation. Standard cross-module tail-call corpus:
  two passing configurations per profile.
- Feature-off `std,runtime,cranelift` check succeeds with warnings. Targeted
  formatting and `git diff --check` pass.

These results close the tested synchronous caller/tail gaps, not every escape
route. Ordinary native aggregate tables still need fail-closed handling;
host-created/imported globals, selected host commits, exceptional payloads,
and suspended continuations retain the audit qualifications above. No general
transaction stack walker, mixed-heap tracing contract, or new proposal
instruction is introduced.

### Additional lifetime stress verification

Four additional regressions strengthen the synchronous lifetime/identity gate:

- `tests/transaction_lifetime_stress.rs` runs eight seeded graph histories
  through both collectors/backends and three Cranelift optimization settings.
  An independent model checks every value, edge, root, and pairwise identity
  after every mutation and GC: 6,144 generated operations per profile, plus
  96 fresh-engine reopen rounds with subsequent abort/commit verification.
- Allocation churn retains 768 aborted host-captured references per profile,
  testing zero-code failure, nonzero failure, and traps. Fresh allocation and
  GC must never resurrect an invalidated identity or alter the original root.
- Wide guest frames keep 192 none aliases and 192 read/write locals, with 96
  native operands live across a helper's publication/abort and host GC. All
  aliases and self-cycles survive, authority is cleared, and checked storage
  contains only the one successfully published object.
- The call-frame suite adds 448 owned/joined failed-call scenarios per profile:
  target traps, null targets, indirect signature mismatch, and out-of-bounds
  lookup. Exact traps, rollback, aborted graph invalidation, and a subsequent
  independent commit are asserted.

All 58 selected transaction integration tests pass in each debug profile.
The ten call-frame/stress tests also pass in release for default transactions
and MVCC with the narrower `cranelift,wat,gc-copying,gc-drc` feature set.
Targeted formatting and `git diff --check` pass. No new runtime defect was
demonstrated, and no additional runtime change or frame walker was needed.

Details and reproducible commands:
`reports/findings/2026-10-04-transaction-lifetime-stress.md`. This evidence does
not close the exceptional, suspended, imported-global, selected-commit, or
unsupported ordinary-table qualifications above, nor prove last-use native
object reclamation.
