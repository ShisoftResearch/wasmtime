# Object identity and lifetimes in transactional Wasmtime

Implementation checkpoint: 2026-10-07.

This document explains how the Rust Wasmtime transactional prototype preserves
object identity and keeps references valid across transaction boundaries. It
addresses the meeting examples involving aliases, caller locals, operands,
detached objects, and movement from transaction-owned to persistent storage.
It is an implementation guide for the project and advisor discussion, not a
claim that every feature in the transaction proposal is implemented.

**The design is stable handles plus typed escape registration.** Stack slots
keep the same reference handle when an object's backing storage changes.
Surviving nonpersistent objects are retained as volatile objects; only graphs
published through supported persistent paths become durable. Permissions are
managed separately from identity and lifetime.

## Four separate questions

For every reference, distinguish these questions:

| Question | Meaning | Mechanism |
| --- | --- | --- |
| Identity | Which logical object is this? | A stable live handle and its backing-object mapping |
| Lifetime | Must the object survive workspace finalization? | Registered escapes and transitive graph retention |
| Persistence | Must the object survive Store destruction and checked reopen? | Persistent publication and durable graph records |
| Permission | May this transaction read or write the object? | Typed none/read/write references and runtime acquisition |

A reference can have an identity and survive commit without being persistent
or carrying read/write permission. Conversely, keeping an object persistent
does not grant every alias permission to access it.

## What an alias actually contains

Assignment copies the reference, not the object:

```kotlin
val alias = x
```

For native Wasm references, the corresponding local assignment is essentially:

```wat
local.get $x
local.set $alias
```

Both variables contain the same handle:

```text
x ------+
        +---- handle H ---- current backing object
alias --+
```

Changing an object through one alias is visible through another alias in the
same transaction. Reassigning a variable or clearing a field changes that
location, not the other locations that previously copied its reference.
Aliases do not imply identical observations across different MVCC snapshots.

The object is not stored in the caller's stack frame. The frame stores a
reference to it. Therefore “move a stack-owned object to storage” describes two
different operations: retain the referenced object and preserve the reference
value held by the frame.

## Live handles and backing object identifiers

The implementation distinguishes a native live reference handle from an
internal `ObjectId` identifying a backing record.

- A fresh aggregate can initially live in the active transaction's local
  object table. Its handle resolves through that table.
- A surviving nonpersistent aggregate is moved into shared volatile storage.
  Its original handle is associated with the retained backing record.
- A persistent publication promotes the reachable graph. Promotion can reserve
  a different backing `ObjectId`, or promote an eligible shared volatile record
  in place. The live handle remains the reference seen by existing aliases.

Conceptually, the transition is:

```text
Before finalization: H -> transaction-local record L
Volatile escape:    H -> retained volatile record V
Durable publication:H -> persistent record D
```

`L`, `V`, and `D` illustrate backing roles, not mandatory distinct identifiers
or memory copies. Persistent objects can also have different payload versions
while keeping one logical identity. Do not equate a handle with a raw address
or with a particular version of an object's fields.

Handle allocation avoids collisions with existing native handles and registered
ordinary-GC bridges. Lookup checks the active local table and the Store's object
table. Missing or aborted identities are rejected rather than interpreted as
another allocation.

### Graph edges still need remapping

Avoiding stack-slot rewriting does **not** mean no rewriting occurs anywhere.
Native struct/array payloads contain backing-object references. When backing
identifiers change, finalization remaps those payload references using the same
source-to-target mapping used for promotion and retention.

The mapping is memoized before following children, so a shared child is not
copied independently for each parent and a cycle does not cause infinite
recursion. If an object is both persistently reachable and a volatile escape,
both routes use the same promoted target rather than creating two identities.
Graph traversal uses staged payloads where present, not stale pretransaction
fields. This matters when a newly attached child is reachable through an
already-existing object.

## Allocation and successful finalization

The following is the conceptual lifecycle, not a replacement for the commit
protocol or its failure handling:

1. Allocate new native structs/arrays in the active workspace and give them
   live handles. Record mutations transactionally.
2. Before an owning boundary finalizes, register supported references that
   must escape the workspace. These are lifetime roots, not durable roots.
3. Process persistent publication through changed `pglobal` roots and
   supported transactional containers, including staged fields of existing
   persistent objects. Promote newly reachable supported graphs transitively.
4. Retain the remaining escaped graph as volatile storage, including new
   children attached to staged existing volatile owners. Remap graph edges and
   associate existing handles with surviving backing records.
5. Finish the owning transaction and clear its transaction-scoped authority.
   Unretained transaction-local allocations disappear with the workspace.

Checked file storage does not support durable transactional tables yet; their
in-memory runtime behavior must not be presented as a recovered table feature.

`tglobal` is transactional but volatile: assignments roll back on abort and
retain native graphs while the instance is live, without publishing durable
roots. `pglobal` adds persistence with the same permissions, stable handles,
and transactional-global index space. Promotion changes backing storage, not
identity; aliases in `tglobal`, locals, and host roots remain valid. Only
`pglobal` bindings recover. See [the global split](transactional-globals.md).

Three cases make the policy concrete:

| New object at successful finalization | Outcome |
| --- | --- |
| Reachable through a supported persistent publication | Persistent graph, original live identity preserved |
| Not persistently reachable, but reachable through a registered escape | Volatile graph, original live identity preserved |
| Neither persistently reachable nor retained through supported escape traversal | Transaction-local allocation discarded |

An `@TxnClass` Kotlin class is eligible for this lowering; its annotation does
not make every instance a durable root. Initialized `@TxnPersistent` properties
lower to transactional global bindings. No `pglobal` instruction is added.

## Where lifetime roots come from

The implementation registers references where their types and transaction
ownership are known. It does not search arbitrary memory for pointer-like words.

| Location or boundary | Handling |
| --- | --- |
| None-typed locals and parameters in an owning frame | Compiler emits preservation calls before owning finalization |
| Declared block/function results and branch-carried values | Typed result preservation at supported owning exits |
| Fresh references in a caller of a joined helper | Remain in the active caller workspace; the joined helper does not finalize it |
| Native struct fields and array elements | Transitive traversal from escapes/publication and staged volatile owners |
| Defined native ordinary globals | Commit-time enumeration registers their native references as escapes |
| Native parameters entering a host callback | Common trampoline registers them before the callback |
| Native results returned successfully by a host callback | Common trampoline registers them before leaving its GC root scope |
| Known external wrappers containing native identities | Preserve the underlying native identity, with normal GC rooting for the wrapper |

Defined ordinary globals are lifetime roots, not transactional rollback state.
Imported globals owned by another Wasm instance may be found at their defining
instance; host-created/imported-global coverage is not established in general.

Host registration is conservative: a native parameter can be retained even if
the callback does not save it. Arbitrary Rust closure data and opaque external
payloads are not recursively scanned. Numeric copies of handle bits are not
roots. Null and immediate native `ti31` values need no aggregate retention.
Function, exception, and continuation references have different contracts and
are not handled by pretending they are native aggregate objects.

## Transaction ownership across calls

Transactions use flat joining on the covered synchronous routes, not independent
nested source transactions. A function entering with no active transaction can
own a newly started workspace. A function entering under an existing caller's
transaction joins that workspace.

**Only the owner finalizes the workspace.** A joined helper return must not
commit it, null the caller's writable aliases, or discard newly allocated
caller objects. This is why fresh references held only in caller locals or
operands remain valid while joined helpers execute.

Tail calls need an explicit ownership handoff because they remove a frame:

- An owning function transfers finalization responsibility to its tail target.
- Transactional targets claim the handoff; ordinary defined Wasm targets also
  claim it in transaction-enabled builds, including targets in plain modules.
- A nonowning transactional tail joins an active transaction without stealing
  ownership. When no transaction is active, it can request a start.
- An ordinary function that claimed ownership finalizes typed results when it
  returns. A terminal host target uses the corresponding host ownership path.
- A failed target lookup, signature check, or target execution must abort and
  clear pending ownership so the next independent transaction can succeed.

Real tail calls remain tail calls. The implementation does not retain an
otherwise-dead owner frame just to arrange a later commit. Surviving references
must travel through arguments, results, containers, or registered escapes;
locals in an eliminated frame are not live caller roots.

## Identity does not carry permission

For native aggregate references, a none-typed alias remembers the object but
does not authorize field access. Within a transaction, `tref.cast_read` or
`tref.cast_write` obtains the appropriate access, subject to runtime checks.
Allocation initially provides writable access in the allocating transaction;
assigning into a none-typed local retains identity without preserving writable
authority outside that transaction.

At an owning successful boundary, the compiler clears permissioned locals and
preserves none aliases. Later access reacquires permission from the none alias.
Joined helper calls do not prematurely clear the owner's authority. Returning
an object does not return reusable write permission into nontransactional code.
Static validation prevents unsupported permission widening; cleanup and runtime
acquisition provide separate enforcement.

Scalar results are different. A copied integer such as a balance or withdrawal
amount is an ordinary value, not access to the original mutable field. It may
be used after commit without acquiring reference permission.

## Detaching an object without losing it

This excerpt uses the tested bank example's persistent `Node` type and assumes
`x` already refers to a retained node with a child:

```kotlin
val alias = x
var z: Node? = null
var withdrawAmount = 0L

transaction {
    z = x!!.next
    withdrawAmount = z!!.value
    x!!.next = null
}

transaction {
    z!!.value += 1L
}

val observed = transaction { z!!.value }

transaction {
    x!!.next = z
}
```

`z = x.next` copies the child's identity. Clearing `x.next` removes that edge,
not the reference in `z`. The none alias escapes the owning boundary, keeping
the child and its reachable graph available. The next transaction reacquires
access and mutates the same child; `withdrawAmount` remains the earlier scalar
copy. `alias` still identifies `x`, so reattachment through `x` is visible
through `alias`.

If no persistent path reaches this graph, it remains volatile. A later
attachment to a persistent object/root publishes it without replacing its live
identity. Detaching an already durable object does not imply immediate physical
deletion of its old records; lifetime correctness and storage reclamation are
different requirements.

The executable source is
[successfulDetachExample](../../examples/transaction-kotlin/bank/src/wasmWasiMain/kotlin/Main.kt#L187).

## Reclaiming volatile transactional objects

Native transactional structs and arrays are managed by the transactional GC,
not by the ordinary WasmGC object allocator. Escaping a transaction is not a
permanent pin: an unreachable, nonpersistent object can now be reclaimed while
the Store remains alive.

`Store::transaction_gc()` collects at a quiescent host boundary and returns a
`TransactionGcReport`. `Store::gc(None)` also attempts this collection before
its ordinary WasmGC work, including when the Store has no ordinary GC heap.
Native allocations do not yet trigger automatic collection. Hosts should call
one of these methods between guest calls to bound volatile storage use.

The collector traces native fields and array elements from these roots:

- Live host rooting scopes and independently owned native host references.
- Native references in Store globals, tables, and passive element segments.
- Persistent root identities and all currently loaded persistent objects.
- Registered ordinary-GC bridge identities, conservatively pinned.

Tracing handles cycles and shared children. A committed detach can make a
volatile subtree collectible; an aborted detach must preserve the previous
edges. Before sweeping, all reachable graph traversal and replacement record
construction must succeed. Invalid reachable edges fail collection instead of
silently deleting objects.

Sweeping removes unreachable nonpersistent slots and their live-handle
associations. Record compaction copies each surviving current RAM record into a
fresh allocator, drops obsolete records, and replaces the old RAM region. The
live native handle and backing `ObjectId` do not change; only internal record
handles change. Empty volatile heaps release their entire record allocator.
Retired native handle intervals remain compactly recorded to prevent stale
handles from becoming different objects after allocation churn.

Mapped persistent descriptors can be compacted without rewriting their durable
file records. This volatile pass does not delete persistent objects or perform
durable file reclamation; those remain the existing persistent collector's
responsibility.

### Host references need explicit rooting lifetimes

A copied `TransactionAnyRef` is rooted in its current Store, Caller, or
`RootScope`, rather than in every Rust variable containing the copy. A reference
saved from a host callback must be converted to `OwnedTransactionAnyRef` before
the callback exits. Arbitrary Rust closure or Store data is not scanned.

For an exported `make(i32) -> TransactionAnyRef` and `read(TransactionAnyRef) ->
i32`, the host pattern is:

```rust
let kept = {
    let mut scope = RootScope::new(&mut store);
    make.call(&mut scope, 10)?.to_owned_rooted(&mut scope)?
};
store.transaction_gc()?;
{
    let mut scope = RootScope::new(&mut store);
    let reference = kept.to_rooted(&mut scope)?;
    assert_eq!(read.call(&mut scope, reference)?, 10);
}
drop(kept);
let report = store.transaction_gc()?;
```

Clones of an owned reference share a pin until the last clone is dropped.
Converting it back to a scoped reference creates a scope pin; dropping the
owned value does not override a still-live scope pin. References materialized
directly in the outer Store scope remain rooted until Store destruction, just
like ordinary `Rooted` values. Use bounded `RootScope`s for temporary values.
Expired scopes reject host access rather than resurrecting reclaimed objects.

The known wrapper created by `textern.convert_tany` carries an owned native pin
in its WasmGC-managed host data. Ordinary WasmGC controls the wrapper's lifetime;
transactional GC controls its native target. Releasing the last ordinary GC root
permits WasmGC to destroy the wrapper and release that pin. Since `Store::gc`
attempts native collection first, a later native collection may be needed to
reclaim a target whose wrapper was destroyed in that GC cycle.

### Collection requires a safe execution boundary

Collection reports `deferred: true` while a Wasm frame, local transaction,
suspended transaction, or pending local finalization work is live. Stores with
allocated continuations or concurrent-enabled component instances are also
conservatively deferred. No native machine-frame root walker or frame identity
rewrite is introduced. Deferral preserves native references held in frames that
the current root enumerator cannot safely inspect.

The volatile pass uses the same shared admission policy as persistent GC. In
MVCC builds it first obtains the GC barrier and rebases historical versions into
current state. A foreign active snapshot or pending shared commit can make
collection return an error without sweeping; callers may retry after that work
finishes. Old versions cannot be compacted while another snapshot needs them.

## Abort and failed publication

Abort discards staged mutations and removes new transaction allocations.
Previously retained/persistent objects keep their identities and prior visible
state, according to the configured concurrency policy. A newly allocated
object captured by a host callback is invalid after abort, even if Rust still
holds the copied reference value.

An aborted handle must not later become a valid reference to a different object
through allocation churn. Current typed host calls reject a stale native
identity with `unknown transaction object reference handle`, including when it
is supplied as an argument to an equality function.

For supported `tblock` failure handlers, Wasmtime restores the entry local
snapshots. Kotlin additionally promises rollback of supported captured local
assignments. Neither mechanism rolls back arbitrary ordinary heap mutations,
host side effects, or values that a callback saved in Rust. Such saved values
may consequently contain invalidated identities.

Failure before commit must not be confused with an error during cleanup after
the commit publication point. The commit/recovery machinery tracks whether
publication happened; a committed durable change is not undone merely because
later cleanup reports an error. Detailed durability failure handling is beyond
this reference-lifetime guide.

## Checked reopen and identity scope

Live handles are Store-bound. They are not a serialization format and cannot
be carried into another Store, including a newly reopened one.

Checked storage uses durable graph references and module/layout metadata. Reopen
validates the module bytes, restores objects, binds layouts to the new Engine's
types, and reconnects roots. Reading the same recovered object through several
paths must yield aliases again; cycles and shared children must remain intact.
This preserves durable graph identity relationships, not the old process's raw
handle numbers or ordinary-GC addresses.

The public research-branch entry points are `Store::create_transaction_storage`
and `Store::open_transaction_storage`, with exact module bytes retained through
`Config::retain_wasm_bytecode(true)`.

Transaction-enabled compiled-artifact metadata was advanced to version 1 for
the ordinary-tail ownership fix, and the version participates in cache keys.
Old precompiled artifacts must be rebuilt. This does not change the durable
object storage format.

## Why there is no stack frame rewriting sweep

The meeting concern is valid: changing a reference representation without fixing
all aliases can leave caller locals, operands, or host values dangling. Our
implementation avoids changing the live handle representation during promotion.
It updates the handle's backing association instead.

That solves the representation problem, but not lifetime by itself. Typed exit
registration and ownership rules establish which objects must survive. Native
graph payloads are remapped, permissioned locals are cleared, and ordinary GC
wrappers still need normal rooting. These operations are not a general scan of
all machine stack frames.

For the tested synchronous paths, no stack-frame identification and identity
rewriting sweep is implemented or required. A supported boundary that finalizes
an active workspace while another live frame holds unregistered fresh objects
would still require explicit registration or a new typed root-walking design.
Selected host commits, exceptions, and suspended frames are not certified by
the current synchronous evidence.

## Verification and remaining limits

At the earlier 2026-10-04 checkpoint, 58 selected transaction integration tests
passed in each of
the default and MVCC debug profiles. The ten call-frame/lifetime-stress tests
also pass in release builds using the narrower compiler/GC feature set.
Evidence includes both collectors and memory/checked-file storage:

- 96 seeded graph histories per profile, with 6,144 generated operations,
  independent value/edge/root/identity checks, GC after every operation, and
  three Cranelift optimization settings.
- 96 fresh-engine reopen rounds per profile, followed by abort and commit.
- 768 aborted captured identities per profile checked under allocation churn.
- Wide frames with 192 none aliases, 192 permissioned locals, and 96 operands
  live across publication/abort and host GC.
- Ordinary/transactional direct, indirect, reference, and tail-call matrices,
  including 448 failed-call scenarios per profile with exact trap assertions.
- A 10,000-step mixed proper-tail chain on a 32 KiB Wasm stack.
- Compiled Kotlin detach, scalar readout, later mutation, and reattachment.

This is substantial scenario evidence, not a universal proof or complete
proposal conformance. Known qualifications remain:

- Ordinary tables of native aggregate references have a known compiler panic
  and need fail-closed handling. Checked durable transactional tables are not
  supported.
- General mixed ordinary-GC/native aggregate graphs are not supported.
- Host-created/imported-global enumeration and selected host commits while
  Wasm frames are live need further boundary verification.
- Exception payload lifetime, suspended continuations, async cancellation, and
  Kotlin async behavior do not have a complete supported contract here.
- Workspace escape retention is conservative, not last-use reclamation. The
  quiescent transactional collector now reclaims unreachable volatile native
  objects, but persistent slots and ordinary-GC bridge identities remain pinned.
- Native allocation inside one long-running guest call is not yet bounded by
  allocation-triggered collection. Live-frame and suspended execution collection
  remain deferred until a supported safe boundary is available.

## Implementation map and related documents

- [Handle allocation and lookup](../../crates/wasmtime/src/runtime/transaction/state.rs#L2278)
  and [shared associations](../../crates/wasmtime/src/runtime/transaction/object_table.rs#L1177).
- [Escape registration and volatile finalization](../../crates/wasmtime/src/runtime/transaction/state.rs#L2401).
- [Graph promotion](../../crates/wasmtime/src/runtime/transaction/promotion.rs#L152)
  and [persistent publication traversal](../../crates/wasmtime/src/runtime/transaction/promotion.rs#L616).
- [Compiler local preservation](../../crates/cranelift/src/func_environ.rs#L5751),
  [permission cleanup](../../crates/cranelift/src/func_environ.rs#L5781), and
  [tail ownership lowering](../../crates/cranelift/src/func_environ.rs#L5204).
- [Host parameter and result preservation](../../crates/wasmtime/src/runtime/func.rs#L2547),
  [defined-global enumeration](../../crates/wasmtime/src/runtime/vm/libcalls.rs#L1015),
  and [abort allocation cleanup](../../crates/wasmtime/src/runtime/transaction/state.rs#L2649).
- [Recovered layout binding](../../crates/wasmtime/src/runtime/transaction/reopen.rs#L191).
- [Native collection entry points](../../crates/wasmtime/src/runtime/store/gc.rs),
  [volatile sweep](../../crates/wasmtime/src/runtime/transaction/object_table.rs),
  and [host rooting](../../crates/wasmtime/src/runtime/values.rs).
- [Transactional GC regression tests](../../tests/transaction_gc.rs).
- [Transactional GC verification ledger](../../reports/findings/2026-10-07-transactional-gc.md).
- [Meeting requirement coverage](2026-10-04-meeting-correctness-coverage.md).
- [Call-frame findings and regressions](../../reports/findings/2026-10-04-transaction-call-frames.md).
- [Additional lifetime stress verification](../../reports/findings/2026-10-04-transaction-lifetime-stress.md).

The transaction proposal used by this branch is the local
`../wasm-persistence/proposals/simple-transactions/MVP.md`. The stable-handle
representation and checked persistence machinery described here are runtime
design choices, not additional proposal instructions.
