# Transactional references in exception payloads under offset addressing

Status: design note and estimate only (2026-11-20). Nothing here is
implemented. The current behaviour is a documented limit (M04 4.9, limit 16;
M05 5.8; M00 0.5).

## The limit today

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
