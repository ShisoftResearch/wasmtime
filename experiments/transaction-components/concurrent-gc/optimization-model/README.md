# Completed-mark read optimization: design handoff

**Go for two separately measured, private caller-scoped cache iterations.**
Keep `PagedDurableGc::next_live`, `contains_live`, `LiveCursor` (including
`Clone + Copy + Debug + Default`), and `GcPageStore` unchanged. Use a private
`CompletedMarkReads<'a, Store>` that borrows `&'a PagedDurableGc` and
`&'a mut Store` for **one host slice**, retaining one validated decoded leaf
or a full 256-bit membership mask. First use it in F Gather; independently
use it for membership queries in resident cleanup and whole-dead/mixed
reclamation. Runtime and benchmarks belong to the parent task.

Design inspected against **55385dd8b2247f8e52d760063022f60b5ec0c3a0**.
Only this model directory was edited by this task. Runtime files may change
concurrently under the parent. No commits or external publications were made.

## Findings and decision

At the inspected baseline, every `next_live` performs `seek` and `read_leaf`
again, and `contains_live` performs `load_leaf` again. A mark leaf covers 256
IDs under fourteen radix-index levels. Dense marks therefore repeat the same
validation/path reads for successive IDs. `Phase::Gather` already creates one
reader per call and iterates `config.slice_work` times, an ideal cache scope.
`Phase::Reconcile` currently processes only one object per step.

The parent's measurements, **reported in conversation, not reproduced here**:

| Workload / step | Before | After / implication |
|---|---:|---:|
| Alias final blackout | ~0.36 s | ~0.32 s reclaim, ~57k mapped reads |
| 1024-distinct-child final pause | ~3.34 s | ~3.0 s reclaim, ~400k mapped reads |
| Distinct F seal, iteration 1 | 161,722 reads / ~0.30 s | 54,622 reads / ~0.067 s |

This supports keeping iteration 1 and measuring membership caching next.
The seal measurement includes more than the cache itself; do not attribute
all closing or capture work to successor lookup. Reclaim remains dominant.
The original repeated-alias benchmark alone did not expose dense mark scans.

## Iteration 1: F Gather session

Suggested internal shape (a design sketch, not a runtime patch):

```rust
struct CompletedMarkReads<'a, S> {
    gc: &'a PagedDurableGc,
    store: &'a mut S,
    leaf: Option<CachedLeaf>, // key plus decoded leaf OR full [u64; 4] mask
}
// next_live(&mut self, cursor: &mut LiveCursor) -> Result<Option<u64>>
// contains_live(&mut self, id: u64) -> Result<bool>
```

Construct after `ready()` and durable completion checks. Preserve checks at
method entry or establish them for the entire immutable borrow. The exact
committed root/link, manifest, and reader backing remain fixed for the borrow.
Do not identify stores by stack address, root offset, epoch alone, or a null
`manifest_ref` (payload recovery can legitimately have no manifest reference).
Do not let a session escape the host call or expose its mutable store.

For `next_live`:

1. Read the caller's `next`; `None` returns `None` without a page read, after
   the usual readiness/completion checks.
2. Use cache **only when its leaf key equals `start >> 8`**. Return the first
   set bit at or beyond the low-byte offset. Keep the mask intact.
3. If that exact cached leaf has no successor, seek from its next leaf key.
   At `MAX_KEY`, finish without incrementing. If a different leaf is cached,
   seek from the original start, even when the cached key is larger.
4. On miss use the existing `seek`/`read_leaf` validation, including reference,
   checksum, coverage, flags, and summary/count checks. Publish the cached
   leaf only after validation succeeds. A decoded leaf with no qualifying
   later bit requires advancing the *temporary search key*, not the public
   cursor, and continuing the search.
5. Change `cursor.next` only on a successful result: `id.checked_add(1)` for
   `Some(id)`, `None` for exhausted search. Errors discard cache/session and
   preserve the entry cursor, including errors after skipping a leaf.

Keep one item per existing `slice_work` unit and retain the same report and
slice accounting. Destroy the session on return, before Reconcile, any
mutation, flush, context change, recovery selection, or reader replacement.
The existing `LiveCursor` alone persists across calls. The generic public
methods remain the reference behavior and retain their existing error checks.

This scope binds identity **by ownership**, rather than introducing a new
identity hook in `GcPageStore`. A generic mutable store can still hide interior
mutation; the private fast path is only for the native reader under existing
source-retirement authority. Rust borrows do not stop external processes from
corrupting backing files. Such mutation is outside this cache contract.

Expected cost: N dense IDs need roughly one tree/leaf load per intersected
leaf per host slice rather than per ID. Each load still has the existing
bounded radix traversal; sparse searches can visit multiple index branches.
For 1024 leaf-aligned dense IDs in 256-ID slices, four leaf loads replace
1024, excluding terminal successor searches. This is an operation-count
illustration, not a predicted end-to-end speedup. With `slice_work = 1`,
there is no cross-call cache reuse.

## Iteration 2: postmark membership sessions

Use the same reviewed cache contract in one-slice native-reader scopes for
resident cleanup, whole-dead retirement checks, and mixed cleaner selection.
Do not carry it across collector writes, installation, flush, or changes to
reader backing. If a path must mutate/reclaim that backing within the loop,
end the session first; reconstruct it under the newly validated authority.
Source immutability/retention must cover cached reads until the borrow ends.

`contains_live(id)` loads the exact leaf on a miss and tests its full mask.
A validated null tree path may cache an all-zero mask for that requested leaf;
an unreadable referenced page is an error, never an empty leaf. Same-leaf
misses and absent IDs are useful cache hits. One leaf gives bounded storage
and helps clustered object IDs; arbitrary physical-order scans can thrash.
Measure hit rate/read counts in the actual reclaim ordering before expanding
cache size. Do not sort cleaner work or alter its authority protocol as part
of this iteration.

A membership lookup may cache a later leaf before a successor call. The
finite model catches the resulting skipped-ID bug if successor code uses
`start_key <= cached_key`. Consuming returned bits instead of preserving the
full mask also fails membership equivalence. Separate consumers may share
this implementation, but neither may assume the other's query order.

Local recovery loops can opt in later while borrowing one stable reader.
Do not remove whole-tree validation, recovered mark counts, winner validation,
or missing-page rejection. These checks certify different obligations.

## Iteration 3: bounded F reconciliation batching

Keep exclusive F admission and the exact ordered `closing.keep` traversal.
Process several small records in one Reconcile step under a count cap and,
if cheaply available, a conservative record-byte/work cap. Permit a record
larger than that cap only as the first and sole item in a batch. Advance
`closing.reconciled` only after both source materialization and directory
installation succeed; on error, retain fences and publish no new authority.
Earlier successful installs need not be rolled back. Preserve the existing
uncertain-error reconstruction rule; do not add blind retries.

`ReconcileBatch.tla` checks this ordered-prefix/budget contract with costs
`<<1,1,5,1>>`, batch budget/count `(3,3)` and singleton `(1,1)`, and one failure.
It includes a large singleton and a failed item followed by abstract recovery.
It does **not** check native materialization/installation atomicity, cost
estimation, partial installation side effects, or any F seal. F sealing stays
outside this model and cannot be inferred from `Done`.

This is a useful next experiment before an interface extension if repeated
host steps or fixed reconciliation overhead are measurable. It cannot remove
per-object validation cost, and batching can increase the longest individual
step even if it reduces total F blackout. Byte/count caps are not hard time
limits. Compare total blackout, longest step, step count, reads, and bytes;
retain only if it helps the intended latency metric.

## Other small candidates and capture limits

Joined-mark import coalescing is independent: sorted worker marks can update
one dirty leaf in place, reducing repeated dirty-vector searches, whole-leaf
clones, and the double committed-tree load on first insertion. At baseline,
subsequent IDs on an already dirty leaf do **not** each reread the tree; avoid
claiming that saving. Respect `needs_flush`, exact `work`/`discovered` counts,
per-call `slice_work`, existing dirty-page limits, idempotent replay, and
completion only after the entire joined result is imported. This import
optimization has **not** been checked by these models.

Worker child publication batching is another possible independent experiment,
but must flush every local child before decrementing active work and handle
cancellation/join correctly. The alias worker already suppresses repeated
adjacent targets; do not assume batching helps that fixture. It is not modeled
here and is lower priority than the measured closing/reclaim bottleneck.

E capture and F capture still synchronously scan/encode inventory and merge
layouts. These changes do not bound or eliminate that work. A safe small
capture experiment could reuse decoded metadata within a single immutable
capture invocation or avoid duplicate allocation/copy, after profiling and
without skipping validation. No cross-admission reuse is implied.

## Larger capability boundary

Candidate: prepare maintenance work across admitted transactions, then install
or reclaim in separately bounded exclusive intervals using exact epoch/source
validation. The existing GC remains the default working fallback. Add only
internal prepared-work state first; if callers need control, minimally expose
an opt-in prepare/apply budget or status while preserving existing defaults,
collector selection and durable formats.

This exceeds both checked models. New proof obligations include: exact E/F
and application-frontier binding; provenance of references acquired while
admitted; pin lifetime and generation/ABA protection; stale-work detection at
apply; changes to object versions/roots and new allocations; monotone progress
under invalidation; atomic installation prefixes; crash selection and replay
of unsealed preparation; no retirement before durable authority; reader and
host-handle protection between intervals; and meaningful cancellation/error
semantics. A cache keyed by epoch alone proves none of these. Before admitting
transactions during F or reclaim, extend the parent lifecycle model and run
fault cases for each validation/pinning/seal omission. This capability is not
required for the three local experiments above.

## Evidence and proof limits

See [RESULTS.md](RESULTS.md), [CompletedMarkReads.tla](CompletedMarkReads.tla),
[ReconcileBatch.tla](ReconcileBatch.tla), and
[evidence-reviewed/report.json](evidence-reviewed/report.json).

The cache model compares each returned successor/member result against an
independent set oracle and checks cursor/error contracts, complete/unpoisoned
authority, exact scope tags, and a full non-destructive leaf cache. Stable
operations are atomic validated page loads; boundary actions end the session.
Mutation of dirty state never changes committed marks. A manifest-only change
with the same root also preserves marks. Root publication, flush, or store
replacement can select another image. The `revision` tag is a **ghost session
identity**, not a proposed runtime counter or durable format field.

Finite abstraction: three slots per leaf, ID range 0..23, live IDs chosen
from `{0,1,6,7,22,23}`; arbitrary membership queries across all 24 IDs. It
covers empty/full fixture masks, sparse gaps, absent leaves, zero and a
maximum-ID representative. It does **not** execute 64-bit arithmetic or all
256-bit patterns. Native tests must cover actual `0`, `255`, `256`, sparse
high keys, `u64::MAX-1`, and `u64::MAX` with `checked_add` and `MAX_KEY` guards.
One configuration checks all 64 initial and replacement subsets, one boundary
and one query; another combines one boundary, one failed read and two queries
on seven representative images. See per-config constants for exact bounds.
No state constraints or symmetry reduction truncate these spaces.

No temporal liveness, arbitrary concurrency, real GC reachability, crash/disk
atomicity, CRC implementation, memory ordering, native decoder equivalence,
feature-matrix compatibility, or measured speed is proved here. Failure means
an abstract read/validation error before cache publication; faults occurring
inside a native decoder remain native-test obligations. Scope-change faults
for unchanged dirty/context/slice boundaries demonstrate violation of the
chosen session contract, not necessarily an incorrect answer on unchanged
bytes. Root/store/flush result faults additionally demonstrate wrong answers.

The parent lifecycle's E/F proof is reused as an assumption, not rerun or
extended. Preserve admission, root capture, delta retention, supported
algorithms, durable readers, recovery and feature selection. No new authority
is introduced by a cache hit, enumeration completion, or batch completion.

Native acceptance should compare cached and generic APIs on mixed queries,
empty/sparse/high-ID leaves, actual max-ID termination, failed read after
partial traversal, dirty/flush/reopen/swap boundaries, incomplete/poisoned
collectors, and source protection through reclaim. Check read reduction on
same-leaf workloads, and separately run existing relevant collector/addressing/
SV/MVCC/recovery tests under the parent's normal validation workflow.
