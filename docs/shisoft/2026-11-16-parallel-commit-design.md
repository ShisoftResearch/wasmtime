# Parallel commits without a global lock: design

Date: 2026-11-16. Branch `research/logging-schemes-2026-11-14`. Follows the
commit-overhead and log-retirement work in
[2026-11-15-logging-schemes-results.md](2026-11-15-logging-schemes-results.md).

## Problem

With the per-commit overhead gone, a one-worker commit on Optane takes about
42 µs, or about 24,000 commits per second. Adding workers lowers the total:

| Workers | Per commit | Total commits/s |
|---|---|---|
| 1 | 42 µs | 24,000 |
| 2 | 250 µs | 7,500 |
| 4 | 650 µs | 6,200 |

Commits are serialized, and every lock handoff wakes a sleeping thread. Three
locks serialize every commit. The remaining locks in the table below are short
but still shared.

| Lock | Scope | Held |
|---|---|---|
| Storage operation lock (`shared_allocator_lock_for_storage`) | per log file | every log operation: append, flush, fence, commit marker, retirement |
| `NativeExclusion::state` | per file | every mutation guard (`begin_mutation`) |
| Dirty-line set and allocation journal | per file | every store; every trusted operation |
| `AppendPolicySlot` | per file | every append's policy check (`writer_state`) |
| Runtime `gc_state` and `log_segments` | per runtime | publication setup and stream issuance, once or twice per transaction |
| Benchmark `Mutex<TMemory>` | harness | a worker's reads and its whole commit; the commit takes `&mut TMemory` |

The goal is no lock shared by all workers on the commit path. Workers on
disjoint data then commit in parallel, and only exclusive maintenance (GC
capture, recovery, growth) stops the world, as it already does through
admission.

## Principle: every byte on the commit path has one writer

Each transaction already writes only its own stream: a fresh log block and
fresh image chunks. The serialization comes from what is shared around those
bytes: the allocator, the block table, dirty-line tracking and policy state.
The design gives every one of them an owner.

1. **Allocation arenas.** The block table is divided into arenas of 64 aligned
   blocks (2 KiB of metadata, 32 cache lines, so no line is shared by two
   arenas). A per-file table of atomic owners (`AtomicU64`, 0 for none) says
   which handle may allocate in each arena. A handle allocates only inside its
   own arenas, and claims another with a compare-and-swap when they are full.
   A claim re-reads that arena's 64 durable block entries, so the handle's RAM
   is exact for every block it can allocate or retire. Chunks larger than an
   arena claim consecutive arenas one by one, releasing them all if any claim
   fails. Durable metadata does not change: an arena is RAM-only, and recovery
   still rebuilds from the block table.
2. **Retirement stays in its arena.** A transaction's chunks and log block lie
   in its handle's arenas, so committing, retiring and reusing them touches
   only that handle's state. Freed blocks return to that handle's free set.
3. **Per-handle dirty lines.** Each handle tracks the lines it stored and
   flushes only those. A handle never writes another handle's lines, so
   nothing is lost when two handles flush concurrently. The region header,
   written only at creation and growth, stays under exclusive maintenance.
4. **Policy and exclusion as atomics.** The append path reads a policy
   revision and an epoch, published with an atomic swap of an `Arc`
   (copy-on-write), instead of locking the slot. Mutation guards become an
   atomic counter of active mutators plus an atomic capture flag; capture
   sets the flag and waits for the counter to drain. That is the existing
   protocol, on atomics instead of a mutex.
5. **Exclusive maintenance unchanged.** GC capture, control retirement,
   region growth, recovery and whole-dead-chunk GC already require quiescent
   admission. They run with the world stopped: they rebuild from the image,
   act on any block, and re-seed each handle's arenas. The journal from the
   multi-worker fix becomes unnecessary once allocation is partitioned.
6. **Per-transaction runtime state.** Stream issuance and admission counters
   become atomics (`fetch_add` on the issuer, `fetch_add` and `fetch_sub` on
   active user commits, checked against a GC epoch), so beginning and ending a
   transaction takes no shared mutex.
7. **TMemory.** Linear memory shared by several workers needs a thread-safe
   `TMemory`: per-granule version and owner state as atomics, and stores into
   the mapping by granule. Lock-based concurrency control already gives each
   granule one writer at a time. The benchmark's `Mutex<TMemory>` then goes.
   This is the largest change and comes last.

## As built (stage A2)

The implementation differs from the plan above in four ways. The full suites
found the gaps that the last three close.

- **Arenas are locked, not owned.** Each arena has a reentrant lock (holder =
  the handle) and a version that moves on every block-table write. Affinity is
  advisory: a handle prefers its own arenas, claims one more only when they are
  full, and as a last resort scans every arena. Under an arena's lock, a handle
  whose last-seen version differs re-reads that arena's durable entries.
  So a stale handle catches up and allocates around live chunks; it no longer
  refuses (the stale-allocation tests now check this).
- **Stream versions.** Arena resync refreshes block entries, not a handle's
  cached stream states (tail chunk, sequence numbers). Commits no longer
  refresh per operation, so a handle could append after another handle had
  retired and reused its tail chunk, or extended the same stream. Each file now
  has 4,096 lock-free stream-version slots (streams hash into them). Every
  block-table write bumps the old and new owners' slots, and every chunk or
  log-block header write bumps its stream's slot. Before an append, a commit
  marker or a log retirement, a handle compares one slot with its snapshot. If
  another handle moved it, the handle refreshes, holding every arena, and
  snapshots again. A collision costs only a spurious refresh. The terminal-tail
  guard stays behind this as a second check.
- **Commit gate.** Maintenance (control capture, the shared issuer, GC steps)
  used to exclude commits through the storage operation lock, and its
  quiescence checks (`active == 0`) began failing once commits ran without
  that lock. A commit operation now registers on one of 64 padded per-thread
  stripes. Maintenance raises a drain flag and waits for the stripes to empty,
  excluding its own thread's admissions, and new commit operations wait while
  the flag is up. Waiting is bounded (30 s); after that, maintenance proceeds,
  and its own checks report the conflict as before.
- **Failed writes invalidate.** If a block-table write or an allocation fails
  part way, RAM and durable state can differ. The arenas involved get a new
  version, and this handle marks them unseen, so every handle re-reads them.
  A block retired without an acknowledged fence stays used in its handle's
  RAM. The test-only check therefore rejects only the unsafe direction: RAM
  believing a live block free.

Remaining shared state on the commit path, in order of cost: the
`NativeExclusion::state` mutex per mutation guard, the runtime `lock_authority`
for concurrency control, the dirty-line and journal mutexes, and the direct
object-append path, which still takes the storage lock.

## What does not change

- The durable formats, the logging schemes, recovery and the model-checked
  retirement guards. Retirement already acts per stream, and the per-store
  keep-newest rule is per handle.
- Crash consistency. Each handle orders its own flushes and fences exactly as
  today. A commit point covers only its own stream's data. Two handles never
  write the same line, so neither can make the other's data durable early or
  late.

## Plan and checks

| Step | Change | Check |
|---|---|---|
| A | Arenas and per-handle dirty lines; append, flush, fence, commit point and retirement leave the storage operation lock | Full suites; cut tests; multi-worker profile with stores on disjoint granules |
| B | Policy, exclusion and runtime admission on atomics | Full suites, including the capture and GC suites in Zero builds |
| C | Thread-safe TMemory; drop the benchmark mutex | Full suites; benchmark scaling over 1, 2, 4 and 8 workers |

After each step, test builds verify partitioning: before each allocation, the
claimed arena's RAM entries must equal the durable block table. This replaces
the rebuild-and-compare check.
