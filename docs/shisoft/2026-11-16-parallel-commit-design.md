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

## Scaling (2026-11-16)

Optane profile (`optane_pmem_multi_worker_commit_profile`), 2,000 commits per
worker on disjoint granules, release test build in measurement mode, Selene
NUMA node 0. Total throughput is workers ÷ mean commit time.

| Step | 1 worker | 2 | 4 | 8 |
|---|---|---|---|---|
| A2 + C as committed | 39 µs (25.6k/s) | 99 µs (20k/s) | 255 µs (16k/s) | livelock |
| Lock-order and stream-collision fixes | 36 µs | 65 µs (31k/s) | 150 µs (27k/s) | 417 µs (19k/s) |
| Lock-free mutation guards, policy snapshot | 36 µs | 65 µs | 137 µs (29k/s) | 360 µs (22k/s) |
| Per-handle references, sharded dirty lines | 36 µs | 55 µs (36k/s) | 96 µs (42k/s) | 170 µs (47k/s) |
| Own-cleanup claims, cached owner claims | 30.5 µs | 49 µs (41k/s) | 70 µs (57k/s) | 145 µs (55k/s) |
| Tail-checked stream changes, per-arena dirty shards | 30.6 µs (32.6k/s) | 45 µs (44k/s) | 63 µs (63k/s) | 104 µs (77k/s) |
| Sharded CC authority, lock-free lease validation | 31.1 µs (32.2k/s) | 42 µs (47–48k/s) | 58–60 µs (67–69k/s) | 74–81 µs (99–108k/s) |
| Striped user permits | 31.3 µs | – | 56–59 µs (68–72k/s) | 73–77 µs (104–109k/s) |
| Padded shared lines, sharded undo cleanup | 31 µs | – | 44.5 µs (90k/s) | 62–66 µs (121–128k/s) |
| Sharded log-segment registry | 31 µs | – | 43 µs (92–94k/s) | 55–60 µs (132–146k/s) |
| Sharded certification latches | 30.7 µs (32.6k/s) | – | 42–45 µs (88–96k/s) | 56–61 µs (132–143k/s) |
| Allocation-free dirty lines and reads, padded policy slot | **28 µs (35.6k/s)** | **33 µs (60.5k/s)** | **38–39 µs (103–105k/s)** | **51–55 µs (146–158k/s)** |

From "Padded shared lines" on, runs use 4,000 commits per worker; earlier
rows use 2,000. Ranges span two or three runs. A dash marks a worker count
not measured at that step.

The file-backed backend (page cache over `/dev/shm`; later runs use an SSD)
had the same shape at every step, so the limits were software, not Optane.

What each step removed (found with `WASMTIME_TX_PROFILE_WAITS=1`, which times
every shared lock and persistence call per thread; perf cannot attach on
Selene without root):

- **Livelock.** Two workers, each holding one arena, took every arena in
  order to verify the append policy. Verification and the stream refresh now
  happen before an arena is taken, the nested scan never takes them all, and
  test builds reject any exclusive acquisition made while holding an arena.
- **Stream-version collisions.** Streams are issued per transaction, so over a
  run the other workers bump most slots, and an untagged table forced a full
  rebuild with every arena held. Slots now carry the bumping stream's id. A
  change to a stream whose tail this handle caches is checked against durable
  tail metadata (a few reads) instead of rebuilding.
- **Mutation-guard mutex.** It was taken 184 times per commit, each time also
  taking the process-wide owner registry. Guards now count on padded
  per-thread stripes, with an exclusion flag that only capture-related lock
  holders raise. Owner checks are cached per thread under an owner epoch that
  moves only when a claim changes the registry.
- **Shared reference counts.** Guards cloned the backing's, the owner's, the
  arena table's and the gate's `Arc`s, which every worker shares. Each handle
  now holds its own reference (`HandleRef`), so the counts stay in its cache.
- **Policy-slot mutex.** It was taken 57 times per commit. A lock-free
  snapshot covers the common state: no policy installed, verified, no
  recovery required.
- **Dirty lines.** They are sharded by address: one shard per arena's 2 KiB of
  block-table entries, below the boundary the region sets, and one per 512 KiB
  block above it.
- **Cross-worker retirement.** Every commit's post-commit sweep retired other
  workers' just-committed undo chunks, locking their arenas once per commit.
  The committing state now claims its own entry until it has tried itself.
- **Per-transaction syscalls.** Publication bootstrap re-claimed ownership on
  every transaction: duplicated fds, `statx`, the global registry. It now
  skips the claim when the handle is already bound to an owner that holds
  every region.
- **CC authority.** One mutex guarded every granule's lock state, version
  and the terminal-commit bookkeeping (about 17.5 µs per commit at 8
  workers). It is now 64 granule shards, keyed by a hash of the granule, and
  64 status shards, keyed by transaction id. Acquiring a granule with no
  foreign owner locks its shard only. A foreign owner, which may need to
  abort another transaction, takes every shard in order. Read witnesses
  carry the shard's epoch and a global terminal generation. A panic poisons
  all shards at once. At 8 workers the wait is 0.8 µs per commit.
  Later (2026-11-22) commit, release and version bumps hold the guards of
  the shards they take inline (`ShardGuards`, up to four before spilling)
  instead of in a heap `Vec`, which removed two allocations per Zero cold
  transaction. On Selene, Zero cold transactions became 1.6-2.4% faster and
  scaling was unchanged (8 workers 47.0 vs 46.0 µs, 10 alternating runs).
  Taking a release's shards with try-locks while holding its status shard,
  to save the second status lock, gave no clear win (Zero MVCC warm reads
  4-6% slower from code placement) and is kept on
  `experiment/zero-cc-try-release-2026-11-22` with its TLA+ model.
- **Lease validation.** Each commit validated its append lease 16 times
  under the policy-slot mutex. A plain snapshot whose revision equals the
  lease's is sufficient: plain means no recovery pending, revisions only
  grow, and the scope is fixed once the lease bound it.

- **User admission.** Every transaction took the runtime `gc_state` mutex to
  count itself in and out. Permits now count on 64 padded per-thread stripes,
  each with a `CLOSED` bit. A permit enters lock-free with one
  compare-exchange on its own stripe; a `gc_state` holder that needs an exact
  count freezes every stripe, and closing the admission mirror freezes first.
  Model: `tests/transaction_gc_tla/user_permit_stripes`.
- **Padding and undo cleanup.** The backing's state and journal mutexes, the
  profiling flags and the test-build flush counters shared lines with fields
  every worker reads; each now has its own line. The deferred undo-cleanup
  map, locked seven times per commit, is 64 stream shards with two padded
  counters for the lock-free "anything pending" checks.
- **Log-segment registry.** Each transaction's stream lease, binding and
  release took the runtime `log_segments` mutex seven times. Stream state is
  now 64 shards keyed by stream id, names come from an atomic issuer, and the
  read-mostly cohort authority is served from a per-thread copy validated by
  a process-unique version. Model: `tests/transaction_gc_tla/stream_authority_cache`.
- **Certification latches.** The optimistic certification authority is 64
  granule shards. An acquisition locks its footprint's shards in ascending
  order and waits on the one that blocks it; release notifies only shards
  with waiters. Throughput did not change (the lock was short), but no
  runtime-wide lock remains on the commit path. Model:
  `tests/transaction_gc_tla/certification_shards`.
- **Allocation.** Dirty-line shards were `BTreeMap`s, which free their node
  whenever they empty and allocate it again on the next mark; log-block
  shards are shared by workers, so one worker freed another's node. They are
  now sorted vectors that keep their capacity, and a take returns its ranges
  inline. Block metadata, block magic and the region header are read into
  stack arrays instead of a fresh vector. The policy slot's identity, read on
  every operation, no longer shares a line with its mutex and snapshot. This
  helped every worker count, one worker included (31 to 28 µs).

### Hardware ceiling

Replaying the exact per-commit persistence pattern (10 writes, 6 atomic
words, 15 flushes and 15 fences, recorded with the io trace) on Selene's
fsdax mount with nothing else costs 6–6.7 µs per commit on one thread and
8 µs on eight, whether threads share lines or not. The clock drops from 2.96
to 2.75 GHz with eight busy cores. The earlier reading that Optane bandwidth
took a growing share came from the wait timers, which inflate small costs;
it does not hold. The commit path's cost and its growth with workers are
software.

### Remaining state

At 8 workers no lock wait exceeds about 1.5 µs per commit (arena locks), and
the allocation journal accounts for under 1% of cross-core cache misses.
What remains is a fixed per-commit cost, about a quarter of one worker's
cycles in mutation guards, mapping read locks (about 160 per commit) and
allocation, and cross-thread frees, still the largest single source of
cross-core misses.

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
