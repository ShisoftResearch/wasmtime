# Transactional Rust Heap Allocator Design

## Goal

Support native Rust heap types such as `String`, `Vec<T>`, and `Box<T>` in
transactional Rust guests while keeping persistent state backed by transactional
linear memory.

## Chosen Shape

Use a global allocator dispatcher in the guest crate:

```rust
#[global_allocator]
static ALLOC: wasmtime_transaction_sdk::alloc::TxAllocator =
    wasmtime_transaction_sdk::alloc::TxAllocator::new();
```

The allocator routes by SDK transaction state:

- outside `transaction!`: allocate from an ordinary volatile guest heap;
- inside `transaction!`: allocate from the persistent transactional heap.

This keeps native Rust syntax:

```rust
let mut name = String::from("alice");
let mut values = Vec::<i64>::new();
values.push(42);
```

The user does not call a special allocation function for ordinary `String` or
`Vec` construction.

The SDK transaction state is the nesting depth of `transaction!` bodies, kept
in a mutable `tglobal` that the rewriter adds (the SDK reaches it through the
`__twasm_tx_depth_get`/`__twasm_tx_depth_set` intrinsics). A `tfail` or trap
skips the depth guard's destructor; the tglobal rolls back with the
transaction instead, so the depth is zero again afterwards. Until 2026-11-18
the depth was an atomic in ordinary memory: after an aborted transaction it
stayed above zero, and the next allocation outside any transaction went to
the persistent heap and trapped on the tagged pointer
(`rust_allocation_after_an_abort_stays_volatile`). Outside transactional code
a mutable tglobal is inaccessible, and the rewriter makes it read zero, which
is also the right answer there.

## Persistent Representation

Persistent structs may contain native heap types after the SDK provides
`Persist` implementations for those types:

```rust
#[derive(Persist)]
#[repr(C)]
pub struct Profile {
    pub name: String,
    pub scores: Vec<i64>,
}
```

The struct header is stored in `tmemory`. The internal pointer fields in
`String` and `Vec<T>` point at allocations from the persistent transactional
heap, also addressed in `tmemory`.

Initialization must use placement writes, not `&mut` access to a zeroed root.
A zeroed `Vec` or `String` header is not a valid Rust value. The SDK therefore
needs a root write API that stores a freshly constructed value without dropping
an old value.

## Postpass Requirement

Allocator routing alone is not enough. `String` and `Vec<T>` methods access
their buffers through ordinary pointer fields. The postpass must preserve enough
persistent pointer taint for those buffer accesses to become `tload`/`tstore`.

The first implementation may use a conservative taint rule for transaction
guests: an `i32.load` from a tainted persistent address returns a tainted value.
This makes native pointer fields loaded from persistent headers usable as
persistent addresses. If this proves too broad, later work should replace it
with type-aware pointer-field metadata emitted by `Persist`.

## Allocator Metadata

The allocator bumps through per-worker chunks claimed from one persistent
cursor (see Per-Worker Chunks below). It does not reclaim dropped allocations.
Reclamation and durable free-list recovery remain future work tied to the
GC/recovery design.

Persistent root and allocator placement is linker-driven. Guests declare roots
as zero-initialized statics:

```rust
static PROFILE: wasmtime_transaction_sdk::StaticRoot<Profile> =
    wasmtime_transaction_sdk::StaticRoot::new();
```

`StaticRoot<T>` reserves `T`-aligned linker storage, and the rewrite maps its
linked ordinary-memory address to the same offset in transactional memory. The
persistent allocator cursor is another linker symbol, and the persistent heap
starts at the linked `__heap_base`. This prevents roots, allocator metadata, and
heap allocations from overlapping without requiring guest authors to coordinate
numeric offsets. `Root::tmemory_offset` remains available when a guest must
preserve an existing explicit layout ABI.

The linked layout is part of a Wasm artifact's persistence ABI. Replacing an
artifact with one whose static layout changed still requires a data migration or
an explicit compatible root layout; automatic placement removes coordination
within a build, not schema migration across arbitrary rebuilds.

## Transaction Semantics

`transaction!` enters SDK transaction allocation mode before running the body
and exits it afterward. Allocations created during the transaction are written
through transactional memory operations after postpass rewriting. If the Wasm
transaction aborts, staged heap writes are discarded with the rest of the staged
`tmemory` state.

## First Success Case

The first end-to-end test should:

1. build a Rust guest that uses native `String` and `Vec<i64>`;
2. initialize a persistent root with those native heap values;
3. mutate the `String` and `Vec` inside a transaction;
4. recover file-backed `tmemory`;
5. reopen the guest and read back lengths, bytes, and numeric values through
   real guest Wasm exports.

## Persistent Pointer Tagging

Decided 2026-11-17. Pointer taint does not flow through memory: a persistent
pointer saved to the shadow stack and reloaded is untracked, and its
dereference stays an ordinary load. A persistent address is an offset into a
different memory, so that load silently returned the ordinary memory's bytes
at the same offset. `BTreeMap`, which passes node handles by reference, hit
this (`examples/transaction-rust/kv`).

Every persistent pointer now carries `PERSISTENT_POINTER_TAG` (bit 31), set
where `__twasm_persistent_addr_mut` is lowered and cleared before each
`tload`, `tstore` and `tmemory.copy` operand. Both memories are capped at
2 GiB. An ordinary access through a persistent pointer, or a transactional
access through an ordinary one, is out of bounds and traps. A missed taint is
now a trap, not a wrong value. `rust_untracked_persistent_pointer_traps_*`
checks this. Against the untagged rewriter, the same test reads the sentinel.

Options considered:

- Making all of linear memory transactional was rejected. Shadow-stack and
  static addresses are the same in every instance sharing one `tmemory`, so
  every pair of transactions would conflict.
- A sound pointer analysis through memory alone was rejected. It is not
  achievable for `alloc` code, and each miss is a silent wrong read.
- Keeping Rust at `Vec`/`String`/`Box` was rejected. It gives up the
  Rust-versus-Kotlin application comparison.

Transactional clones and dispatch (also 2026-11-17):

- Every defined function reachable by direct calls from a transaction
  function gets a tfunc clone.
- Transaction functions and clones call each other with `tcall`. Ordinary
  code keeps the originals, whose accesses stay plain, so a tagged pointer
  reaching ordinary code traps.
- Inside tfuncs, an access through a proven persistent pointer is
  transactional. Every other access tests the tag at run time:
  `addr < 0 ? tload : load`, and the same for stores, `memory.copy` and
  `memory.fill`.
- Inferred persistent parameters no longer promote callees to tfuncs.
  Promotion made ordinary callers start transactions, and it gave a callee's
  ordinary-pointer callers static transactional accesses.
- Explicit `mark_persistent_arg` parameters are still trusted, as
  declarations.
- `RewriteReport` counts clones and dispatched accesses. For the release
  guests:

  | Guest | Clones | Static accesses | Dispatched accesses |
  |---|---|---|---|
  | accounts | 15 | 166 | 106 |
  | heap | 15 | 221 | 135 |
  | kv (`BTreeMap`) | 18 | 547 | 453 |

Remaining work:

- Indirect calls (`call_indirect`, `call_ref`) from tfuncs still reach the
  ordinary originals. A tagged argument there traps. Handling them needs a
  parallel table of clones.
- Accesses known to be volatile, such as shadow-stack slots, still dispatch.
  A "proven ordinary" taint value would remove those checks.

Stored pointers are tagged, so images written before this change are not
compatible.

## Per-Worker Chunks

Decided 2026-11-17. With one bump cursor, every allocating transaction wrote
the same word, so concurrent allocating transactions always conflicted. On
`examples/transaction-rust/lanes` (four workers, each pushing a node onto its
own list in its own granule, so the workers share no application data), 800
pushes needed 12,973 conflict retries.

The heap is now a sequence of chunks claimed from the global cursor, which has
a granule to itself. A chunk's first granule is its header `[bump, end]`.
Each worker instance keeps the base of its current chunk in a mutable
`tglobal` that the rewriter adds (the SDK reads and writes it through the
`__twasm_chunk_hint_get`/`__twasm_chunk_hint_set` intrinsics), so steady-state
allocation reads and writes only its own chunk header.

- **Claims.** A block that doesn't fit claims `ceil((64 + size) / chunk)`
  chunks at the cursor. A one-chunk claim becomes the worker's chunk; a larger
  claim holds one large block and leaves the current chunk alone.
- **The hint rolls back with its transaction.** A tglobal commits and aborts
  with the transaction that set it, so only a committed one-chunk claim sets a
  hint, and committed claims take distinct chunks: no two workers allocate
  from one chunk. Until 2026-11-18 the hint was ordinary memory and survived
  an abort. The loser of a cursor race then kept the winner's chunk as its
  hint and bumped the same header; under MVCC certification it could lose
  hundreds of times in a row. Outside a transaction the hint reads as zero (a
  mutable tglobal is only accessible in one), and a hinted header that reads
  as zero is still never initialized in place, as defense in depth.
- **Restart.** Hints start at zero, so each worker claims a fresh chunk. The
  unused tails of the chunks held before the restart are lost, at most one
  chunk per worker per restart.
- **Growth in place.** `realloc` extends the block when it is the last one
  bumped from the current chunk and the chunk has room, which is the common
  case for a growing `Vec`. A shrinking `realloc` keeps the block.
- **Chunk size.** 16 KiB by default; `TWASM_ALLOC_CHUNK_BYTES` overrides it at
  guest build time (a multiple of 64, at least 128).
- **Model.** `tests/transaction_gc_tla/rust_alloc_chunks` checks with TLC that
  no two objects, or an object and a header, overlap, that a hint never names
  object bytes, and that no two workers share a chunk (`NoSharedChunk`). Its
  negative controls show that initializing a hinted zero header in place,
  hinting into a large claim, or keeping the hint across an abort breaks the
  invariants.
  It assumes the concurrency control gives each transaction, aborted ones
  included, a consistent snapshot. The Rust path needs that anyway, since a
  doomed transaction reading inconsistent data can make wild ordinary stores.

Result, `rust_lane_workers_allocate_from_separate_chunks` (1 KiB chunks so
each worker claims four times; three runs): no conflicts on pushes that bump a
worker's own chunk. The 9 to 42 retries per worker all came on pushes that
claimed a chunk. The test also checks that the lists survive recovery, and
that the first push after a restart claims past every earlier chunk.

With the hint in a tglobal (2026-11-18, six MVCC and two lock-based runs),
every worker claims exactly four chunks and the four final chunks are
distinct; under MVCC a run takes about 15 s instead of hitting the
1000-retry bound. Lock-based runs still see no conflicts on pushes that bump a
worker's own chunk. MVCC runs see 0 to 3 per 800 pushes, all "granule is
owned by another transaction": a claimer that read a stale cursor from its
snapshot takes write ownership of a chunk header another worker already
claimed, before it fails certification, and the owner retries once. That is
interference from a doomed claim, not sharing; the test bounds it and checks
its kind.

The chunk format keeps the cursor's meaning (everything below it is in use),
and the first claim rounds it up to a granule, so a single-cursor heap can be
continued. That is untested, and pre-tagging images are incompatible anyway.

## Known Limits

- The allocator is append-only.
- Chunk claims still serialize on the global cursor, once per chunk.
- The allocator doesn't grow tmemory; an allocation past its end traps.
- Calls through tables or function references from transactional code reach
  ordinary functions, which trap on persistent pointers.
- Deallocation is a no-op for persistent allocations.
- Persistent allocator metadata is minimal and may be rebuilt or replaced later.
- This does not implement persistent GC for Wasm GC objects.
