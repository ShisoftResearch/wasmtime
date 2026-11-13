# Direct-offset barrier: current integration constraints

Source inspection at `3b0d1d7de9`, 2026-11-13. These notes map existing code;
they do not implement or measure the proposed redesign. The architecture and
bounded model evidence belong in
[Astra's redesign](2026-11-13-direct-offset-barrier-redesign.md).

## What is shared with object-table reads

`crates/cranelift/src/func_environ.rs`:

- `translate_transaction_tstruct_get` and `translate_transaction_tarray_get`
  perform the null check, call a builtin, and extract a typed value through
  `translate_transaction_object_value_from_abi_pointer`.
- The scratch result is a native 24-byte `ObjectValueAbi`: tag at 0, low at 8,
  high at 16. Generated code loads/checks its tag and high word before extracting
  the requested Wasm value.
- Both addressing policies use this wrapper. Removing it only for offsets
  changes the comparison; report that separately from addressing cost.

`crates/wasmtime/src/runtime/vm/libcalls.rs`:

- `transaction_tstruct_get` / `transaction_tarray_get` wrap the implementation
  in `begin_transaction_constructor_boundary` / `finish_...`, then store the
  result into State scratch. Within an existing transaction these do not begin
  and commit another transaction, but the checks and error cleanup still run.
- The implementations flush a pending tmemory store, ensure an active
  transaction, and then branch by addressing policy. This flush is usually an
  empty check; it cannot be removed without accounting for mixed tmemory/object
  accesses and staged-value visibility.
- Offset reads try `read_direct_reference_value`; volatile/staged cases retain
  the ordinary object-value route. Offset reference results can already carry a
  live ABI value, avoiding a second conversion.

These common wrappers cannot by themselves explain the observed table/offset
gap. Do not claim a cycle breakdown from source inspection.

## What the offset path currently adds

`runtime/transaction/state/direct_chain_read.rs` has a managed path with an
eight-receiver cache and a leased slow traversal. A warm managed field read:

1. Checks transaction/thread/snapshot context, staged priority, read permission,
   cache selection key, and actual source admission.
2. Projects through a cold-certified `DirectBorrowedView`.
3. In single-version mode, accepts the owned decode result only after validating
   an authority witness or canonically certifying this exact selected version.
   Decoder errors are also held until that decision.
4. For a returned reference, checks embedded identity against cached target facts
   or resolves the target cold, inserting facts after the parent callback ends.

It does **not** walk the chain on every warm scalar read. A redesign should remove
the expensive receiver/view setup on first encounter and simplify common
addressing work, while retaining the semantic obligations or replacing them
with an explicitly checked protocol.

The raw persistent word in `runtime/transaction/direct_address.rs` contains a
13-bit generation, a 49-bit four-byte-aligned byte-offset field, and low tag `10`.
The greatest byte offset is `(1 << 51) - 4`. Decode classifies low bits first;
high generation bits overlap volatile/extern tags. Offset words are meaningful
only in their admitted backing. Null, i31, volatile and extern cases need a
separate dispatch before persistent-memory access.

The mapped value representation is currently 20 encoded bytes per slot;
`ObjectValueAbi` is a separate 24-byte live representation. A table MVCC cache
can instead project an already decoded Rust `ObjectPayload`. Measure equivalent
representations to isolate barrier work, plus the actual end-to-end paths.

## Mapping lifetime and atomic access

`runtime/vm/memory/tmemory/block_region/immutable_read.rs` provides an independently
owned read-only `MAP_SHARED` alias of a file prefix. Its lifetime is independent
of writer remapping. `ImmutableMappedRange` acquires an `Arc<ReadOnlyMapping>`
cold; warm bounded decoding borrows it without an Arc increment or mutex.

This is the natural existing primitive to generalize to a **segment-owned
mapping generation**, with raw bounds-checked addresses for individual objects.
Do not create another per-object mapping pin. A generation covers only its
captured prefix: growth beyond that prefix must refresh/reenter a segment or
take a slow path. Existing captured bytes remain mapped through growth.

The writer's ordinary mapping is unsafe to borrow across calls. In
`block_region.rs`, `remap_len` can replace the mapping, including a fixed-window
Linux path that maps the whole prefix with `MAP_FIXED`. An old base cannot be
made safe merely by putting an epoch number beside it. Mapping generations and
storage reuse exclusion solve different lifetime problems.

`with_atomic_forward_cell` currently holds the backing byte-access read lock
and mapping read lock, then obtains an aligned `AtomicU64`. Its Acquire load,
AcqRel CAS and Release initialization operations are genuinely atomic, but their
current access wrapper is not a cheap inline load.

Replacing that wrapper requires a stable **atomic** alias contract, not widening
`ImmutableMappedRange` to contain mutable bytes. No Rust `&[u8]` or broad
non-atomic copy may overlap a concurrently modified forwarding cell. Live
scanners, copying/checksum code, publishers and recovery access must agree on
this separation. Recovery can use an exclusive phase. Current generation
ownership alone does not prevent truncation, reuse or other aliases' writes.

`persist/direct_chain_format.rs` places the forward cell in the aligned final
window of an 80-byte auxiliary frame after the variable-length object frame.
The first 64 auxiliary bytes are immutable certificate data; the final 16 are
reserved for the cell/alignment. An O(1) direct-header load therefore needs
either a derived offset from an authenticated header or an intentional new
offset-only record layout. Specify which, rather than drawing an imaginary
forwarding word at the raw object offset.

## Existing boundaries and compiler hooks

`state/mutator.rs` selects the addressing-specific admission implementation.
`state/direct_mutator.rs` owns segment suspend/resume, cache invalidation and
workspace revision changes. The shared lifecycle must continue to invalidate
derived native addresses before admission is released.

`FuncEnvironment::transaction_mutator_poll` already emits a no-argument builtin
at entry/loop/control-flow checks. A check covers at most 256 source operators;
the shared budget is 64 checks per segment. This bounds guest work, not libcall
duration or wall-clock pause time. Existing independent 64-bit transaction
stack maps spill/reload raw transactional references at the stopped handoff.
They do not make an arbitrary derived native pointer a registered root.

`crates/environ/src/vmtypes.rs` generates `VMStoreContext` layout/accessors;
`runtime/vm/vmcontext.rs` initializes it. The existing mutator budget is stored
there. A JIT-visible segment descriptor belongs behind this generated layout,
with changes to initialization, alias-region metadata and layout validation.
Do not add hardcoded compiler offsets. Derived payload pointers cannot remain
live across calls that can poll, host-call, reenter, stage writes, trap, abort,
commit, or switch mapping generations.

Permission casts already call `acquire_tref_read_for_transaction_ref_handle` /
the write counterpart through their runtime builtins. This is a candidate point
for binding permission/selection to the current context. Such a binding must
expire across transaction and workspace changes; a copied raw offset alone
does not prove permission. Staged writes must still shadow persistent versions.

## Reclamation and recovery constraints

An epoch/segment protects an in-flight dereference. It does not prove that a
future reader cannot load an old offset from an unvisited heap edge, a persistent
global, a suspended stack, a host root, a staged publication, retained E, or an
active MVCC snapshot. The architecture must pair segment quiescence with the
existing offset normalization/retirement protocol, including durable evidence
before reuse and recovery reconstruction of forwarding links.

The existing explicit moving route is a concrete conservative discharge point:
`state/direct_moving_gc.rs::begin_direct_moving_gc_admission` requires no active
or suspended transactions and obtains exclusive relocation admission. MVCC also
takes its GC barrier and performs a full rebase. The producer normalizes both
current and retained-E graph roles and persistent roots before installation.
`region_runtime/direct_chain_install.rs` requires exclusive pending relocation,
one attached Store and no active user commits for normalization capture and
normalized-source retirement. Reusing that route preserves its restrictions;
it is not a claim of concurrent physical reuse or a wall-clock pause bound.

Object-table reads must keep their current addressing semantics and must not
gain an offset forwarding chain or an obligatory offset relocation routine.
Use an addressing-specific optional capability behind the common GC lifecycle.

## Implementation review gates

- First exercise the new segment/mapping/atomic protocol under a runtime helper;
  prove mechanism counters contain no per-object acquisition on its intended
  path. Then introduce the JIT fast path with the same slow-path semantics.
- Test first encounter, warm reads, aliases/cycles, permission changes, own
  writes, non-MVCC certification, old snapshots, movement, mapping growth,
  host/reentry/trap/poll, and future stale references after reuse/recovery.
- Cover all three collectors and feature-selected addressing, visibility,
  concurrency, logging and storage variants. Existing passes are baseline
  evidence, not validation of unimplemented code.
- Compare against the current optimized table and offset baselines. Separate
  addressing/barrier microbenchmarks, equal-representation reads, actual Wasm
  field reads, update cost, GC progress, recovery, and storage retention. Report
  slow-path rates and total work; a cheap load that indefinitely pins storage
  does not satisfy the system requirement.

No production code was changed for this source map.

## Questions raised during the design review

The draft/model review raised the following obligations. The final design and
model report must identify their treatment; this list is not a test-pass claim.

- **Terminal outcomes:** a helper named `committed_visible` must not hide the
  current `DirectChain::outcome` mutex/registry lookup on every field read.
  Specify a direct outcome observation and its publication ordering, mapping
  bounds, physical lifetime, GC retention and crash reconstruction.
- **Warm selection:** following an arbitrarily long chain cannot have the same
  bounded addressing cost as a cached table selection. Evaluate a small
  segment-local selection memo without per-object ownership, plus safe chain
  shortening. Measure long-chain cost separately from the common case.
- **Permission ordering:** metadata identity may be read under source admission
  before a payload permission is known. Only then check staged priority and
  the correct object's permission; raw bits confer no permission.
- **Idle caches:** absence of an in-flight decoder is weaker than segment
  quiescence. An idle transaction can still hold a selected old offset. Retire
  only after draining its segment and invalidating every such memo/native
  pointer; registered MVCC snapshots independently retain historical values.
- **Bounds precede dereference:** a newly followed target's header and outcome
  descriptor need mapping checks before access, as does the requested payload.
- **Model epochs:** the writer and canonical-recertification actions must use
  one monotonic authority epoch. Hardcoded writer epoch numbers can accidentally
  resurrect an older witness after unrelated authority operations.
- **Honest coverage:** a single abstract handoff action is not separate evidence
  for every host/poll/trap implementation. Strong normalization admission is an
  imported implementation contract unless represented by model state. Safe
  models need non-vacuous witnesses and discriminating broken variants.

## Final review disposition

The final design addresses the review questions with a directly addressed,
shared per-publication decision record; a plain eight-entry segment memo;
identity-before-permission ordering; segment registration distinct from both
decoder activity and snapshot registration; bounds checks before metadata
access; and monotonic authority epochs. All-member route coverage is a separate
invariant. The finite model uses one abstract handoff and imports the stronger
existing moving-admission contract explicitly.

The decision record introduces an additional physical metadata dependency.
The design requires retaining it while referenced, or folding its committed
meaning into a certified normalized copy. Independently allocated decision
record reclamation is not proved by the finite model. Arbitrary chain
shortening also retains its existing separate proof/native-test obligations.
These remain concrete implementation gates.

Independent parent verification of
[`run-006/checks.json`](../../tests/transaction_gc_tla/offset_direct_barrier/evidence/run-006/checks.json)
confirmed 48 expected outcomes: six exhaustive safe cases, 24 exact negative
controls and 18 reachability witnesses. The six safe configurations visited
3,752,211 distinct states in aggregate and left zero queued states. The final
receipt SHA-256 is
`ee3dadd81d442559311162e2c05f67d8c8cb6c5a63ff00e239781b9ebce0e403`.

The verification recomputed all 51 current input hashes, the frozen input
snapshots of all six historical runs, all 111 historical raw-log hashes and
their exact parser contracts, the TLC jar hash and all 2,349 production-file
hashes. The production diff from the baseline is empty. Historical development
failures remain recorded and are excluded from the final 48 outcomes.

This approves the design for a staged implementation experiment. It establishes
neither native memory safety nor performance parity. The runtime helper,
backend/alias audit, actual component qualification and matched benchmarks come
next, followed by any JIT specialization.
