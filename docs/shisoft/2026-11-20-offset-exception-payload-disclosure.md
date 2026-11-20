# Transactional references in exception payloads under offset addressing

Status: implemented on 2026-11-20 (branch `feat/offset-exn-payloads-2026-11-20`),
Option B with one refinement: the payload carries the object-table *handle*,
not the `ObjectId`. "As built" and "Measured" below describe what exists; the
sections after them are the original analysis and estimate, kept for the
record. The former limit (M04 4.9 limit 16) is lifted; what remains is listed
under "Limits".

## As built

### The rule

A transactional `any`-hierarchy field of a native exception object holds the
reference's *object-table name*, a 32-bit word:

| word at `throw` (offset) | payload name | word at catch (offset) |
|---|---|---|
| null | 0 | null |
| i31 | the same odd 32-bit immediate | the same i31 |
| Store extern bridge handle `h` (even, below `0x8000_0000`) | `h` | the same bridge |
| volatile object handle `h` | `h` | `h` while the object is volatile; its record's word once promoted |
| persistent word | the object's transaction ref handle (allocated if it had none) | a word of the object's newest committed record |

That is exactly the word the object-table build stores, so the object table
needs no conversion. No commit, promotion, forward-chain publication or moving
epoch rewrites a name, so the commit's root inventory never has to see inside
an exception object; nothing about the commit path changed.

### Why the handle and not the `ObjectId`

Option B as first written named the object by `ObjectId`. That is unsound for
transaction-local objects: when a commit retains a local object, finalization
installs it as a *new* shared object (a new `ObjectId`) and re-associates the
object's transaction ref handle with it
(`finalize_transaction_local_objects_after_promotion`; the same for workspace
switches). The local `ObjectId` dies with the transaction. The handle is the
name the object table keeps stable: it maps to exactly one live object, it
follows the object through finalization and in-place promotion, a moving
epoch changes neither handles nor identities, and a retired handle is never
reused. It also fits the existing 4-byte payload slot (`byte_size_of_wasm_ty_in_gc_heap`
is 4 for every reference), so exception layouts are unchanged.

### Escape marks

A commit retains a transaction-local object only if something marks it as
escaping. The `throw_ref` libcall, through which every `throw` and
`throw_ref` passes, reads the payload's transactional fields and marks the
local objects they name (`preserve_exception_payload_objects`,
`vm/libcalls.rs`; `TransactionState::preserve_local_object_for_handle`). This
is shared by both modes, because both store handles: the object-table build
had the same gap (an exception kept by `catch_all_ref` across its
transaction's commit lost a local payload object: "unknown transaction object
ref handle"), and it is fixed without changing object-table generated code.
Only local objects are marked; a local object reachable from a shared one got
there through a staged write, which finalization traverses anyway. Without a
local object (every throw outside a transaction) the cost is one check.

### Interface items

- `Addressing::EXCEPTION_PAYLOAD_CONVERTS: bool` (fact): false for
  `ObjectTableAddressing`, true for `PersistentOffset`. Mirror for codegen:
  `wasmtime_environ::TransactionAddressing::exception_payload_converts()`;
  const assertions in `addressing.rs` tie both to `KIND`
  (`TransactionAddressingMode::reference_abi`).
- `ReferenceAddressing::exception_payload_word(store, raw) -> u32` and
  `exception_payload_ref(store, word) -> TransactionRefBits` (hook pair):
  identity for the object table; for offsets
  `TransactionState::direct_exception_payload_word` / `_ref`
  (`state/direct_refs.rs`).
- Builtins `transaction_exception_payload_word(vmctx, txref) -> u64` and
  `transaction_exception_payload_ref(vmctx, u32) -> u64` (u64::MAX traps).
  Codegen (`func_environ/gc.rs`) calls them only when the fact is true: per
  transactional `any` field before `alloc_exn` in `translate_exn_new`, and per
  field after all loads in `translate_exn_unbox` (the result is declared for
  the transaction stack map). Object-table code is byte-for-byte unchanged.
- `DurableReferenceRegistry::names_registered_live_ref` (refactor of the
  existing collision check, used by the hooks and the libcalls).
- The compile-time refusals (`module_environ.rs`, both tag paths) and the
  host `ExnType` refusal (`types.rs`) are removed.

### Fast paths (offset)

- Catch of a name whose object is not persistent returns `Volatile(name)`
  without the handle-materialisation path.
- Throw of a persistent word remembers the word's identity
  (`DirectStateExt::exception_payload_identities`, at most 1024 entries). A
  word `(offset, generation)` names one immutable record for the life of the
  image (records are never rewritten; a reused chunk takes a new generation,
  and generations never wrap), so an identity resolved once under source
  admission stays the word's identity.
- A catch of a persistent object still resolves its newest record under
  source admission when no mutator segment is admitted (outside a
  transaction), as any out-of-segment persistent read does.

### Correctness by event

- **Commit, promotion, relocation.** The payload holds a handle; the commit's
  relocation rewrites root words only, and finalization re-associates handles
  of retained local objects. Test: `finally_commit` (Kotlin's `finally`
  shape: `catch_all_ref`, a body that commits and promotes the payload object
  while the frame's word is rewritten, then `throw_ref`).
- **Forward-chain publication.** A catch names the newest committed record;
  `tref.eq` compares identities. Test: new version while held.
- **Moving epoch.** Identities and handles survive relocation; the catch
  produces the post-move word (asserted different under
  `transaction-gc-offset-moving`).
- **MVCC.** The catch uses the materialisation MVCC pglobal reads use, so a
  snapshot reads through the word exactly as through a pglobal read.
- **Abort / restart.** An aborted transaction's local object is gone; its
  reserved handle is never reused. Catching still works; using the reference
  fails with "unknown transaction object ref handle".
- **`throw_ref` of an exception caught in an earlier transaction.** The name
  resolves against the current object table: test `hold_fresh` / `caught_*`.
- **Crash / recovery.** Exceptions are volatile and nothing about them is
  durable; an escape mark only keeps a volatile object alive past its commit,
  it does not publish it.

No TLA+ model was added: there is no new concurrent interleaving. Conversion
at throw and catch, escape marking, commit finalisation and every collector
step run on the Store's thread under its exclusive borrow, and the collectors
that move or reclaim run only at quiescent boundaries (no Wasm frames). A
payload handle is Store-local and cannot cross Stores.

### Tests

`crates/wasmtime/src/runtime/transaction/exception_payload_tests.rs` (11
tests, every build), `transaction_native_exception_payloads_are_not_gc_pointers`
(now runs in every build), the Kotlin integration tests (the 6 skips of
`75ca2f51fc` and the 4 `ignore`s of `10fb8ef3a8` in
`tests/transaction_kotlin_apps.rs` are removed), and the ignored measurement
`crates/wasmtime/tests/transaction_exception_payload_cost.rs`.

### Limits

- A payload name is not a root for the collectors that run at quiescent
  boundaries (`transaction_gc`, persistent GC). An object named only by an
  exception held across such a call (in a global, a table, the host or the
  Store's pending exception) can be collected; a later catch then yields a
  stale handle that fails on use and names no other object. Same in both
  modes. Tests `exception_payload_is_not_a_*_gc_root_and_fails_closed`.
- Transactional `extern`-hierarchy payload fields (`textern`) hold native
  externrefs as untraced words in both modes (pre-existing): the native
  collector does not keep or move them. Not changed here.
- The host cannot read a transactional payload field ("ordinary GC fields
  cannot contain transactional references"), in both modes, as before.
- An exception that unwinds past the frame owning a transaction is still not
  designed (M05 5.8).

## Measured

Genoa (2x AMD EPYC 9654, 192 cores, NVMe disk under `TMPDIR`, not tmpfs), nightly-2026-07-03,
release, `crates/wasmtime/tests/transaction_exception_payload_cost.rs`
(200,000 throw+catch per run, best of 7; file-backed storage). Each row throws
a tag with `n` fields from an ordinary function (no transaction, as most
Kotlin throws) and catches it with `catch`. Base is `0687b02723`; "new" is
`1c2ebee842` with the fast paths.

ns per throw+catch (one session, final code, except the "base, offset" column):

| n | kind | base, object table | new, object table | base, offset | new, offset | new, offset+MVCC |
|---|---|---|---|---|---|---|
| 0 | i32 | 221 | 200 | 200 | 200 | 202 |
| 1 | i32 | 218 | 196 | 199 | 210 | 200 |
| 1 | volatile | 221 | 198 | refused | 235 | 237 |
| 1 | persistent | 223 | 199 | refused | 988 | 1010 |
| 4 | volatile | 220 | 199 | refused | 308 | 344 |
| 4 | persistent | 222 | 196 | refused | 3016 | 3064 |
| 8 | volatile | 220 | 198 | refused | 415 | 423 |
| 8 | persistent | 219 | 200 | refused | 5713 | 5781 |

("base, offset" comes from an earlier session; base refuses every module
with reference fields at compile time.)

- Object table: unchanged. The precompiled `.cwasm` of every row is
  byte-identical between base and new (`Engine::precompile_module`, compared
  whole), so the hooks cost nothing in generated code; the `throw_ref` escape
  check is one test outside a transaction. The base/new gap is in the
  opposite direction and is binary-layout noise between the two trees.
- Offset, volatile references (Kotlin's case: a `Throwable` is allocated just
  before it is thrown): about 26 ns per field for the two libcalls (about
  50 ns per field before the catch fast path).
- Offset, persistent references: about 690 ns per field (about 1,330 ns
  before the identity memo). The rest is the catch resolving the object's
  newest record under source admission outside a mutator segment
  (`SourceLeaseRegistry::acquire`, mapped block-metadata and header reads in
  `perf`), the cost any out-of-segment persistent resolution pays. A
  catch-side memo would need invalidation at every moving epoch and chunk
  retirement (a moved object can land at its old offset in a reused chunk
  with a new generation), so it was not added.
- MVCC adds nothing measurable.
- Commits pay nothing: the root inventory is unchanged.

Kotlin apps (`tests/transaction_kotlin_apps.rs`, release, prebuilt Gradle
artifacts from Selene, real disk, best of 3 runs, seconds per test including
module compilation):

| test | base, object table | new, object table | new, offset |
|---|---|---|---|
| `kotlin_accounts_aborts_roll_back_and_recover` | 1.198 | 1.222 | 1.553 |
| `kotlin_production_accounts_aborts_roll_back_and_recover` | 0.431 | 0.494 | 0.664 |
| `kotlin_kv_aborts_roll_back_and_recover` | 9.697 | 9.774 | 18.471 |
| `kotlin_production_kv_aborts_roll_back_and_recover` | 8.081 | 8.126 | 16.799 |

Under offset none of these ran before. A `perf` profile of the offset
production kv test (38K samples) has no sample in the payload conversions,
`preserve_exception_payload_objects` or `throw_ref`: the exception path is
below 0.003 % of the run. The offset/object-table gap is the offset runtime's
general cost in this workload (mapped record reads, `crossbeam_epoch`, kernel
time), not this change. The object-table base/new differences are within run
noise (the generated code is identical).

## The limit before this change

Under `transaction-address-offset`, a module is rejected at compile time if
one of its exception tags (imported or defined) has a transactional-reference
parameter: "direct-offset transactional references in native exception
payloads require heap root disclosure and are not supported"
(`crates/environ/src/compile/module_environ.rs`, both tag paths;
`ExnType::_new` in `crates/wasmtime/src/runtime/types.rs` refuses the same
for host-defined exception types). The lib test
`transaction_native_exception_payloads_are_not_gc_pointers` checks the error
in offset builds and runs a throw/catch round trip in object-table builds.

Kotlin is the guest that hits it. The Kotlin rewriter converts the Kotlin
runtime layouts to `tstruct`s, `Throwable` included, so the single tag
`(tag (param (ref null $kotlin.Throwable)))` gets a `tref` payload. Every
rewritten Kotlin module is rejected, whether or not it throws inside a
transaction. That is 6 root integration tests (1 in
`transaction_kotlin_collections.rs`, 5 in `transaction_kotlin_toolset.rs`);
they now check this error under offset and skip.

## Why the word cannot simply be stored

An object-table reference is a stable name: an exception object can hold it
as a plain non-GC word (which is what the object-table build does), and it
stays valid. An offset word is not stable for the lifetime of an exception
object:

- at an object-publishing commit, volatile words of newly promoted objects
  are rewritten to their persistent records (`publish_transaction_commit_authority`
  → `publish_direct_reference_relocation_admitted`);
- with `transaction-gc-offset-moving`, a moving cycle relocates persistent
  words;
- the commit's escape pass (`preserve_commit_stack_roots`) keeps a volatile
  object only if some root names it.

All three use one inventory: Wasm frame slots from the transaction stack
maps, host roots, and active and suspended workspaces
(`store/transaction_stack_roots.rs`, `transaction_host_roots.rs`). An exception
object lives on the ordinary GC heap and none of these sees into it. A word
copied into its payload would go stale at the next commit or move, and a
volatile object named only by it would be dropped. That is the "heap root
disclosure" the message refers to.

Kotlin does keep exception objects across arbitrary code. The bank example
module has 14 `try_table`s, 14 `catch_all_ref`s, 9 `throw_ref`s and 212
`throw`s; the collections example 5, 4, 3 and 178. `finally` is lowered as
`catch_all_ref`, the `finally` body, then `throw_ref`, so an `exnref` sits in
a local while the `finally` body runs, and that body may `tcall` and commit.
A narrow rule such as "no `exnref` live across a commit" would therefore still
reject Kotlin.

## Option A: disclose exception objects to the commit inventory

At each inventory, also collect the payload words of exception objects that
have transactional fields, from:

1. the Store's pending exception (`gc_data.pending_exception`);
2. `exnref` slots in Wasm frames, from the ordinary GC stack maps (the same
   walk as `trace_wasm_stack_roots`);
3. `exnref` globals and table elements;
4. host-rooted `ExnRef`s (the Store's GC root lists).

The collected slots are addresses of payload fields inside the GC heap. They
stay valid for the safepoint, because no GC runs while the mutator is
stopped. They join the existing fixup plan (prepare, validate, publish,
apply) and the escape pass. An `exnref` stored in a struct or array field
would need a full heap trace. Reject such types at module validation in
offset builds instead, as the continuation payload case does today
("transaction stack roots deferred: untyped continuation arguments or
payloads").

Cost: every object-publishing commit walks the GC stack maps as well. A
module without a transactional tag can skip that walk.

## Option B (recommended): exception payloads carry identities

Keep a stable name in the payload, as the object-table build does, and
convert at the boundary:

- at `throw`, each `tref` argument becomes its `ObjectId` word. If it names
  a volatile object, the object is marked escaped
  (`preserve_transaction_object`), so finalization keeps it;
- at catch payload extraction (`try_table` `catch` / `catch_ref` landing
  pads, and host `ExnRef` field reads), each identity becomes the current
  word through the materialization that MVCC pglobals already use
  (`transaction_ref_handle_for_object_id_avoiding`);
- `throw_ref` passes the object through unchanged.

No inventory change is needed. Commits, moves and `exnref`s stored anywhere
(heap, globals, tables, host) are covered, because nothing in the payload
ever needs rewriting. This is the same identity-in-history, word-at-read rule
that MVCC pglobal and ttable versions follow (M04 4.5, contracts).

Under the interface rule this becomes an `Addressing` fact and a hook pair,
not a `cfg` combination. A constant such as `EXCEPTION_PAYLOAD_BY_IDENTITY`
would be true for offsets. `exception_payload_word` / `exception_payload_ref`
would be the identity for `ObjectTableAddressing` and the
`ObjectId` encode / materialize pair for `PersistentOffset`. Codegen asks
the tunables' addressing mode, as `translate_ref_eq` already does for
`transaction_ref_eq`.

Cost: two libcalls per transactional payload field, one at throw and one at
catch. Commits pay nothing.

Open points:

- the lifetime of an escape mark taken outside a transaction
  (`preserve_transaction_object` requires an active transaction today). Most
  Kotlin throws are outside transactions;
- an aborted transaction's volatile object named by an in-flight payload. It
  should fail on use like any stale volatile handle; this needs a test.

## Estimate

| Work | A | B |
|---|---|---|
| Lift the compile-time rejection; add validation (A: no `exnref` in heap fields) | 0.5 d | 0.5 d |
| Inventory sources 1–4 (A) / throw and catch lowering plus libcalls (B) | 3 d | 3 d |
| Escape pass, offset-moving relocation (A) / escape marks and host `ExnRef` access (B) | 1.5 d | 1.5 d |
| Lib tests: commit inside `finally` with a live `exnref`, promotion of a volatile payload, moving GC, abort, offset and offset+MVCC | 2–3 d | 2–3 d |
| Turn on the 6 Kotlin tests under offset and fix what they expose | unknown, 1–3 d | unknown, 1–3 d |
| Manuals (M04, M05, M00), golden facts | 0.5 d | 0.5 d |
| Total | about 9–12 working days | about 9–12 working days |

The two totals are similar. B is recommended because it has no per-commit
cost, no restriction on where an `exnref` may be stored, and it reuses an
existing rule instead of widening the root inventory. The largest unknown is
the last code row. Kotlin guests have never run under offset addressing, so
other offset limits may appear, for example the one-attached-Store relocation
rule (M04 4.9, limit 12) or durable funcref registration. Under the code
freeze this is future work.
