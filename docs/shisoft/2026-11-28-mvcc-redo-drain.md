# MVCC Redo drain: visit only home-store shards with pending work (2026-11-28)

Branch `fix/mvcc-redo-drain-2026-11-28` from `783d4572e9` (main line of
`research/interface-consolidation-2026-11-19`). The MVCC domains round
(`2026-11-28-mvcc-domains.md`) left MVCC Redo object commits scaling 3.9x
(table) and 4.7x (offset) from 1 to 16 workers, against 5.4-6.6x for MVCC
Zero/Undo, and named the cause: every drain of the home version store
read-locks all 64 store shards twice.

## 1. Attribution

Wait timers (`WASMTIME_TX_PROFILE_WAITS=1`, `wait_timer` in
`block_region.rs`) and the cost probe on `logging_cost_object_commit_profile`
(one region, one Store per worker, disjoint one-object read-modify-writes,
2000 commits per worker after 200 warmup), release `--lib` binaries with
`transaction-storage-optane`, main line `783d4572e9`, 16 workers, µs per
commit (`waits.txt`):

| site | MVCC table Redo | MVCC offset Redo | MVCC table Undo | MVCC offset Undo |
|---|---|---|---|---|
| `w_home_shard_read@home_versions.rs:1914` (`advance_all_inner`) | 24.72 (63.6 locks) | 39.38 (63.4) | 3.79 (64.0) | 3.40 (64.0) |
| `w_home_shard_read@home_versions.rs:2817` (`collapsed_chain_candidates`) | 15.54 (63.6) | 25.84 (63.4) | - | - |
| `w_home_shard_write@home_versions.rs:1961` (`advance_key`) | 3.85 | 6.88 | 1.05 | - |
| `io_flush` (for scale) | 22.05 | 24.71 | 6.75 | 8.97 |
| mean commit latency (probe on) | 230.9 | 307.7 | 99.1 | 162.4 |

Confirmed: the two sweeps are the largest wait of an MVCC Redo commit, 40 µs
(table) and 65 µs (offset) per commit at 16 workers, each one lock
acquisition per shard per call. Why every commit pays both:

- An MVCC Redo commit cannot install its own image: its own snapshot is
  still registered when it publishes (`mvcc_commit_sequence/redo.rs`), so
  the install is deferred. The snapshot's finish (`finish_snapshot` ->
  `advance_in_place` -> `DelayedInstallStore::advance`) requests the
  install service, and the transaction end that sees the request
  (`state.rs`, `service_home_installs`) drains the store
  (`drain_installs_with` -> `advance_all_inner`) and then runs the release
  scan (`release_collapsed_in_place_chains_of` ->
  `collapsed_chain_candidates`). Each sweep read-locks shards 0..63 in turn.
- The read locks wait behind write sections of other committers, and an
  install holds its shard's write lock across the home write and its flush
  (`install_images`, by design: the write and the flip are one step). With
  16 workers, some shard is almost always being written.
- MVCC Undo pays the first sweep once per transaction too:
  `finish_snapshot` -> `advance_in_place(64)` -> `advance_all` (3.4-3.8 µs).

The probe shows the drain inside `lp.image_chunk_cleanup` (95 / 121 µs per
commit for table / offset Redo against 8 µs for Undo at 8 workers in the
domains round), since the Redo chunk cleanup runs when the deferred install
completes.

## 2. Design

The store keeps two 64-bit masks (`PendingShards`, one bit per shard):

- `advance`: the shard may hold a chain with more than one entry (an
  `advance_all` candidate: an image to install, a pre-image to drop);
- `release`: the shard may hold a chain with exactly one entry (a
  `collapsed_chain_candidates` candidate).

Every write section names the work it may leave (`ShardWork`, a required
argument of `write_shard`): registrations (`register_pre_image_at`,
`register_after_image_at`, `register_out_of_place_at`) `GROWS` (they push an
entry, so their chain has at least two); installs, pruning and aborts
(`advance_key`, `abort_pre_image`, `abort_out_of_place`,
`abort_after_image`) `SHRINKS` (they only remove entries, so they can leave
one; a chain they leave longer than one was already longer, so its advance
bit is already set); relocation, replacing a pending image and the releases
and reset `KEEPS`. `write_shard` sets the bits after taking the lock, so
they are set while the section holds it. The set is a plain load and, only
if the bit is clear, a `fetch_or`: in steady state a committer only reads
the shared word.

The sweeps load their mask once and visit only the set shards, in the same
rotated order as before (`pending_shards_from`). A sweep clears a shard's
bit only while it holds that shard's read lock, and only when the shard
holds no chain of the kind: `advance_all` when it found no chain longer
than one, `collapsed_chain_candidates` when it found no single-entry chain
at all. The second is deliberately not "no candidate": a single-entry chain
above the horizon, or one the MVCC domains still hold, becomes releasable
without any write section of its shard (the horizon advances, the domains
prune), so its shard must stay pending. `reset` clears both bits of a
shard under its write lock after emptying it. `release_collapsed_chains_where`
(rebase, tests) still sweeps every shard.

`request_install_service` becomes a `swap` instead of a `store` (section 3).

Nothing else changes: the install policy, the deferred Redo install, the
chunk retirement and the commit path are as before. No cfg: the masks are
the only implementation in every build that builds a store (Undo and Redo;
under Zero no region builds one). The test build checks the invariant at
the start of every sweep (`assert_pending_covers_work`, `cfg(test)`, skips
a shard another thread holds rather than waiting).

## 3. Safety argument

**Invariant.** For each shard, whenever no write section of it runs: a
chain with more than one entry implies its advance bit, a chain with
exactly one entry implies its release bit.

- *Sets.* Every write section that can create such a chain sets the bit
  while it holds the write lock, so the invariant holds when it releases.
  A section that only shrinks chains cannot create a chain longer than one;
  one that removes whole chains creates neither kind.
- *Clears.* A bit is cleared only by a holder of the shard's read lock that
  has just looked at every chain of the shard and found none of the kind
  (or by `reset`, under the write lock, after emptying the shard). No write
  section runs while a read lock is held, so the look is the shard's state
  at the clear; the next write section that creates such a chain starts
  after the clear and sets the bit again.
- *The skipped load.* `mark` reads the word before its `fetch_or` and skips
  the write if the bit is set. No clear of this bit can run concurrently (a
  clear needs this shard's read lock, the marker holds its write lock), and
  the last write to the bit (a set or a clear under this shard's lock)
  happens before the marker took the lock, so the load sees it. Other
  shards' bits change concurrently, but only by atomic RMWs on their own
  bits.

So there is no lost update between a set and a clear: the clear is
clear-under-lock-with-recheck, which is what makes the race benign. The
model (section 4) checks that the alternatives lose work: setting before
taking the lock, clearing after releasing the read lock, clearing once the
candidates are processed without looking again, clearing the release bit
when nothing is releasable *yet*.

**What a sweep sees.** A sweep loads the mask once at its start (Acquire).
Any write section whose release of the lock happens before that load is
seen: its `fetch_or` (Release) is ordered before the load, so the load
reads that set or a later value, and a later clear of that bit means a
sweep found the shard without that work under its read lock. A section
that completes after the load is not visited by this sweep. That is the
same window the store always had: `advance_all_inner` already returns early
on `preimage_entries == 0`, loaded at the same point ("a registration
racing with this load is advanced by its own publish or by the next call"),
and the release scan already said "one that collapses after the scan waits
for the next release".

**Liveness: every deferred image is installed by a later drain.** An image
`I` of commit `T` is registered in a `GROWS` section `W` (bit set) and then
published; the publish installs it unless a pin `P` holds it back. Under
MVCC `P` is always present at the publish: `T`'s own snapshot. Cases:

- `P` is `T`'s own snapshot: `T`'s thread finishes it after `W` in program
  order, and `advance_in_place` requests the install service (the store
  holds `I`, so `uninstalled_entries() != 0` in `T`'s thread).
- `P` is an older snapshot `S`: `S` ends after `T`'s publication of its
  stamp in the coordinator's mutex order (a snapshot that ended before
  `T`'s publication no longer lowers the horizon `T`'s install reads), so
  `W` happens before `S`'s end, which requests the service.
- `P` is a GC pin: the publish read it from the pin registry under its
  mutex, so that read precedes the pin's release, which requests the
  service (`drain_after_gc_unpin`).

In each case the request happens after `W`. The request is now an RMW
(`swap(true, AcqRel)`): with plain stores, a drain that took the flag
synchronised only with the last store, so a request overwritten by another
before the take gave the drain no ordering with the first requester's
registrations. With RMWs every request continues the release sequence, so
the drain whose `take_install_service_request` (`swap(false)`) reads the
flag after a request happens after that request, hence after `W`: its mask
load sees `I`'s bit (or a clear by a sweep that found no image there, i.e.
`I` was installed). If the drain finds `I` still held back by another pin,
it keeps the bit (the shard has a candidate), and that pin's end requests
again. On x86 the old store was already ordered in practice; the swap
makes the argument hold in the language model, at one RMW per request.

**Liveness: every collapsed chain is visited by a later release scan.** An
install, prune or abort that leaves a single entry sets the release bit in
its section; the bit stays while any single-entry chain is in the shard, so
every later release scan (one after every drain) visits it until it is
released. Releasability itself (horizon, domains) is unchanged.

**Lock order.** Unchanged: the masks are atomics, set under a shard lock
and cleared under a shard lock, and take no lock. The coordinator ->
domains shards -> store shards order of the main line is untouched; the
release path still takes candidates under store read locks, then a domains
shard, then store write locks.

## 4. Model

`tests/transaction_gc_tla/home_store_pending_shards/` (README,
`HomeStorePendingShards.tla`, `check.py`, evidence). The
`inplace_version_store` specs (68 cases) do not cover the drain: their
`Install`/`Advance`/`Release` actions fire for any object whenever the pins
allow (a perfect drain) and the 64-way sharding is out of their scope, so a
lost wakeup cannot be expressed there. They were not re-run: this change
does not touch the version rules they check. The new spec models the drain
protocol itself: three writers (two sharing a shard), two drainers, one
long reader standing for every pin, two commits per writer.

| case | expected | result | distinct states |
|---|---|---|---|
| `safe` (the design; a held shard is waited for or, as the reverted `SkipBusy` did, skipped with a new request) | no violation | pass | 82,028,859 |
| `redundant_mark_after_unlock` (bit set right after the write lock) | no violation | pass | 112,437,893 |
| `bad_mark_before_lock` | `QuiescentDrained` | violated | (36,191,831 explored) |
| `bad_clear_after_unlock` | `QuiescentDrained` | violated | (82,087,646) |
| `bad_clear_after_install` (clear once the candidates are done, no recheck) | `QuiescentDrained` | violated | (24,402,197) |
| `bad_release_clear_on_candidates` | `QuiescentDrained` | violated | (66,532,861) |
| `bad_no_release_mark` | `QuiescentDrained` | violated | (3,259,534) |
| `bad_skip_without_request` (skip a busy shard, no new request) | `QuiescentDrained` | violated | (37,342,053) |
| `witness_skip` | `NoSkippedShard` violated | violated | - |

9 of 9 as expected (TLC 2.19, OpenJDK 25, laptop, `evidence/checks.json`).
`QuiescentDrained`: when every writer is done, the long reader closed,
nothing requested and no drainer running, no image is uninstalled and no
collapsed chain resident. `safe` also checks `PendingCoversWork` (the
section 3 invariant). Bound: writer 2 commits twice (it re-registers in a
shard a sweep may just have cleared), writers 1 and 3 once; a first run
with two commits each passed `safe` and `redundant_mark_after_unlock`
(289,518,353 and 519,134,590 states) before the busy-shard skip was added,
and with the skip the unbounded `safe` did not finish in 30 minutes, so the
final suite uses the bound. The memory-model part (release RMW sets, the
request as an RMW) is argued in section 3, not checked: TLC is sequentially
consistent. The branch's sweeps always wait for a held shard; the model
also lets them skip one (the explored `SweepWait::SkipBusy`, section 6),
which is sound only with a renewed install request
(`bad_skip_without_request`). Since every waiting behaviour is one of the
explored ones, `safe` covers the final code.

## 5. Implementation

Commit `e56f80192d` (c1), one file, `transaction/home_versions.rs`:

- `ShardWork` (`GROWS` / `SHRINKS` / `KEEPS`), `PendingShards` (the two
  masks, `mark`, `clear`), `pending_shards_from` (set bits in rotated
  order); `HomeVersionStore::pending`.
- `write_shard(index, work)`: every one of its 14 callers names its kind.
- `advance_all_inner`, `collapsed_chain_candidates`: iterate the mask,
  clear under the read lock as in section 2. `reset`: clears under the
  write lock. `request_install_service`: `swap`.
- Test-only (`cfg(test)`): `assert_pending_covers_work` (called at the start
  of both sweeps), `pending_bits`.
- Tests added (3, `home_versions::tests`):
  `sweeps_skip_shards_without_pending_work` (with a clean shard's write lock
  held by the test thread, `advance_all` and `collapsed_chain_candidates`
  finish in another thread; the full sweeps would wait for it; the bits are
  set and cleared exactly as section 2 says, through a held-back image, an
  install, a release and a later sweep that clears a shard it finds clean),
  `a_collapsed_chain_above_the_horizon_keeps_its_shard_pending` (the
  `bad_release_clear_on_candidates` counterpart),
  `concurrent_registrations_and_sweeps_leave_nothing_behind` (8 threads x
  300 rounds: own snapshot pinned, register, stamp, publish (held back),
  unpin, `advance_all(8)`, release scan; then one drain must leave the store
  drained; with the invariant asserted at every sweep).

No caller changes: `drain_installs_with`, `advance_in_place`,
`release_collapsed_in_place_chains_of` and the visibility types call the
same functions. The MVCC coordinator, the domains, the chain timestamps and
the offset direct-chain gate are not touched.

## 6. What the sweeps really wait for, and the log retirement (explored, reverted)

**The number of shards was not the cost.** With the bits (c1,
`e56f80192d`) a drain visits about 14 shards instead of 64 at 16 workers,
but the wait per commit fell only by a fifth: 16 workers, µs per commit,
three profile batches each (`waits.txt`; `:1914`/`:2817` on the main line
are `:2072`/`:2994` in c1):

| cell | build | advance-sweep read locks / µs | release-scan read locks / µs | commits/s (probe on) | mean µs |
|---|---|---|---|---|---|
| table Redo | base | 63.6 / 19.5-22.2 | 63.6 / 14.0-14.7 | 57,013-60,696 | 221-228 |
| table Redo | c1 | 14.4-14.6 / 16.8-19.6 | 10.1-10.4 / 10.6-14.8 | 61,544-64,826 | 211-224 |
| offset Redo | base | 63.5 / 37.2 | 63.5 / 29.8 | 44,178 | 325 |
| offset Redo | c1 | 14.4 / 37.4-38.5 | 8.6 / 15.6-17.2 | 45,623-46,854 | 293-299 |

(The second base offset batch ran out of its 32768-block log, see below.)
The wait per acquisition grew from 0.3 to 1.2-2.6 µs: under MVCC Redo every
committer's own image is pending, so nearly every pending shard is one where
another committer is registering or another drain is installing, and an
install holds the shard's write lock across the home write and its flush.
The sweeps wait behind other committers' work, not for the count of shards.
At 8 workers the bits do help more (table Redo shard-read wait 15.5 -> 8.3
µs, 43,326 -> 46,945 commits/s; offset 21.8 -> 13.0 µs, 30,509 -> 35,443/s).

**Skipping busy shards removes the wait and breaks the log retirement.**
Three follow-ups were implemented, tested (lib tests of the store, the
in-place and MVCC suites) and measured, then reverted (`32f76f4b15`):

- `0154abec47`, `SweepWait::SkipBusy`: the transaction-end drain and the
  snapshot-finish advance skip a shard whose lock is held (`try_read`,
  `try_write`), keep its bit and request the install service again
  (modelled: `bad_skip_without_request`). At 8 workers the shard waits
  dropped to 0.8-1.4 µs and throughput rose (table Redo 52,370/s, offset
  37,680/s), but **no image-log block was retired** (0.000 per commit, base
  0.52-0.98) and both Redo cells ran out of the 32768-block log at 16
  workers.
- `ec4d69ba49`: each committer installs its own images right after its
  snapshot ends (one object, one shard) before the drain. Same result: 0
  blocks retired per commit at 8 workers, log exhausted at 16.
- `be557422ff`: uncount a completed group before (not after) its own
  block-retirement check. No change on top of the two above.

Why: Redo image-log blocks retire only at a moment when **no install group
of the whole region is outstanding** (`retire_committed_image_logs` ->
`image_chunks_outstanding` -> `redo_installs_outstanding`, the
`redo_groups_retained` gauge). That guard keeps recovery from replaying an
older live image over a newer home once the newer image's block is gone.
Under MVCC Redo every commit leaves a group outstanding from its publish
until a drain installs its image after its snapshot ends, so the gauge is
zero only in the gaps between all workers' transactions. The blocking
drain (main line, c1) installs every eligible image at every transaction
end, which leaves such gaps; any variant that lets an image wait one more
drain (skipping, or deferring it to its owner) closes them, and retirement
stops. The bits keep the drain blocking, and retire more blocks than the
main line in the 16-worker profiles (c1 0.97-1.05 per commit against
0.65-0.96; 8 workers 0.75 against 0.52 table, 0.98 both offset).

**Matrix harness, sustained runs** (the coordinator's F2 question;
`scripts/transaction-matrix-bench.py` of main `f0ab1d38fb`, disjoint
writes, 1 s + 10 s, default 4096-block log; `evidence/mx/`):

| tree | cell | 4 workers | 16 workers |
|---|---|---|---|
| main `f0ab1d38fb` (8 reps) | table Redo | 0 of 8 ok: log exhausted after 23k-338k commits | 8 of 8 ok, 87,684-92,560 commits/s |
| main | offset Redo | 4 of 8 ok (46,136-46,899/s); 4 exhausted after 69k-302k commits | 8 of 8 ok, 56,505-65,442/s |
| c1 merged (`2e632039ac`, 2 reps) | table Redo | 1 of 2 ok (56,401/s); 1 exhausted after 192k | 2 of 2 ok, 88,173 / 90,476/s |
| c1 merged | offset Redo | 0 of 2 ok: exhausted after 245k / 352k | 2 of 2 ok, 72,469 / 72,605/s |
| c2, c3, c4 merged (`e2c2e7ec75`, `237725025e`, `20488b9eb5`; 2 reps each) | both | 0 of 2 ok | 0 of 2 ok |

At 16 workers the main line already keeps up over 10 s (about 0.9M
commits on 4096 blocks); at 4 workers it does not, in either addressing,
and the bits do not change that (they shorten each drain, so the gauge is
zero a little more often: 4-worker runs that exhaust get further, 192k-352k
commits against 23k-338k on main, but a 10 s run still exhausts). Every variant that
lets an image outlive one drain exhausts everywhere.

So the log exhaustion is not inherent to deferred installs as such; it is
the retirement guard, which waits on something it does not need: it holds
every Store's blocks back while *any* group of the region is outstanding,
including groups registered after the block closed, whose images are newer
than the block's and are the ones recovery replays anyway. The danger the
guard exists for is an *older* live image of one of the block's granules,
and such an image belongs to a group registered before the block closed.
The fix this points to (not done here: it is the logging-retirement design
of `fix/logging-fairness-2026-11-28`, `held_images` and
`docs/shisoft/logging-retirement-model/held_streams.py`, whose
`no-birth` control covers the analogous held-stream rule): stamp each
deferred group at registration with the held-image clock
(`image_stream_stamp`) and hold a block back only while a group born
before the block's close stamp is outstanding, exactly as held streams
already do (`held_image_streams_born_before`). Then a block waits for at
most the oldest outstanding group, about one transaction lifetime, and
retirement keeps up at any worker count; and skipping busy shards
(`0154abec47`, about +12% at 8 workers in the profiles) becomes safe to
reconsider.

## 7. Evidence

Selene (Xeon Platinum 8276M), data on Optane fsdax. Timing on NUMA node 0
under `timing-guard.sh` until 11:30, `timing-guard2.sh` (whole machine idle)
after; builds and functional tests on node 1 (under `build-guard.sh` after
11:30). Release `cargo test --lib` binaries with `transaction-storage-optane`,
one per cell (`base` = `783d4572e9`, `c1` = `e56f80192d`, whose crates tree
the branch tip has), `logging_cost_object_commit_profile`, 2000 commits per
worker after 200 warmup, data in `docs/shisoft/mvcc-redo-drain-2026-11-28/`
(raw logs on Selene in `/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128/evidence/`
until cleanup; removed at the end, the summaries here are what remains).

Two caveats on conditions. The first profile batch and sweep rep 1 (before
11:30) ran under the old guard while other agents' builds and tests ran on
node 1 (observed: zero-gate debug tests, a matrix build); rep 1 is excluded
below. Profile logs carry the cell name, so a repeated profile overwrote the
earlier log: section 1's base numbers are from the first batch (10:29),
`waits.txt` holds the latest batch of each name (they agree within ±3 µs).

### Worker sweep (5 alternating reps r2-r6, probe and timers off; `sweep.txt`)

Paired % = geometric mean over reps of c1/base throughput of the same rep
(adjacent runs, order flipped per rep and cell), 95% bootstrap CI;
scaling = median throughput at the top worker count over 1 worker, 95%
bootstrap CI.

| cell | W | base commits/s | c1 commits/s | paired [95% CI] |
|---|---|---|---|---|
| mvcc.table.redo | 1 / 2 / 4 | 20,219 / 33,132 / 55,892 | 19,755 / 32,645 / 57,434 | -2.7% [-5.3, -0.4] / -1.6% [-3.5, +0.3] / +5.1% [-4.2, +20.2] |
| mvcc.table.redo | 8 | 90,917 | 79,522 | **-12.2% [-19.4, -4.3]** |
| mvcc.table.redo | 16 | 89,786 | 88,221 | -1.3% [-6.2, +6.4] |
| mvcc.offset.redo | 1 / 2 / 4 | 17,140 / 27,809 / 47,266 | 17,114 / 28,297 / 48,116 | +1.5% [-0.6, +4.3] / +0.6% [-1.0, +2.8] / +2.2% [+0.3, +4.6] |
| mvcc.offset.redo | 8 / 16 | 75,139 / 77,869 | 72,707 / 81,914 | -3.0% [-9.3, +3.1] / **+4.0% [+0.1, +7.8]** |
| mvcc.table.undo | 1 / 2 / 4 / 8 / 16 | 30,244 / 50,369 / 86,419 / 137,729 / 166,020 | 30,328 / 49,796 / 92,300 / 146,260 / 157,521 | +3.3 / -2.6 / +3.6 / -0.6 / -6.2% [-11.1, +0.0] |
| mvcc.offset.undo | 1 / 2 / 4 / 8 / 16 | 24,629 / 40,501 / 72,390 / 118,410 / 115,637 | 24,581 / 41,733 / 74,417 / 108,691 / 112,903 | -0.0 / +3.2 / +1.4 / -2.4 / -2.9% [-8.2, +0.4] |
| mvcc.table.zero | 1 / 2 / 4 / 8 / 16 | 34,495 / 59,801 / 113,343 / 171,914 / 196,930 | 34,324 / 58,908 / 111,449 / 181,542 / 192,035 | -0.4 / -1.9 / +3.8 / -1.8 / -4.5% [-7.3, -1.4] |
| mvcc.offset.zero | 1 / 2 / 4 / 8 | 12,774 / 4,203 / 3,553 / 3,423 | 12,627 / 5,890 / 3,557 / 3,490 | direct-chain gate (other agent) |

| cell | base 1->16 | c1 1->16 |
|---|---|---|
| mvcc.table.redo | 4.44x [4.20, 4.65] | 4.47x [4.15, 4.88] |
| mvcc.offset.redo | 4.54x [4.46, 4.86] | 4.79x [4.58, 4.90] |
| mvcc.table.undo | 5.49x [4.89, 6.38] | 5.19x [4.71, 5.49] |
| mvcc.offset.undo | 4.70x [4.55, 5.22] | 4.59x [4.53, 4.89] |
| mvcc.table.zero | 5.71x [5.62, 5.88] | 5.59x [5.28, 5.69] |

**The bits do not change MVCC Redo scaling** (4.44x -> 4.47x table, 4.54x
-> 4.79x offset). Offset Redo at 16 workers is +4.0% with a CI just clear
of 0; table Redo at 8 workers is -12.2% with its CI clear of 0 (every c1
rep 68.7k-81.9k against base 89-94k but for one 72k rep); the 8-worker
probe-on profiles went the other way (c1 +8% table, +16% offset), so it is
not a fixed cost of the bits, but it is not explained either. MVCC table
Zero runs none of the changed code (no region builds a home store under
Zero) and moves -4.5% at 16 workers, which bounds what code placement does
to these cells. MVCC offset Zero at 16 workers is not run (it fails on the
main line in the direct-chain gate, `feat/zero-offset-gate-2026-11-28`).

### Wait profile at 16 workers (timers and probe on; `waits.txt`)

Section 6's table: the sweeps' read locks fall from 64 to 14.4 and 10.3 per
commit, their wait by a fifth (table Redo 35-40 -> 29-32 µs, offset 65-67 ->
53-56 µs). Image-log blocks retired per commit (probe events): table Redo
c1 1.05 against base 0.65, offset 0.97 against 0.92; at 8 workers 0.75
against 0.52 (table) and 0.98 both (offset).

### Zero A/B (offset-read-cost, 14 cases; `ab.txt`)

Protocol of `2026-11-23-small-correctness-fixes.md` (release harness per
variant, CPU 14, Optane data, 6 rounds in two guarded batches, tree order
alternating per round); ns per call, c1 vs base, geometric mean of
per-round ratios, 95% bootstrap CI:

| variant | case | delta [95% CI] |
|---|---|---|
| mvcc | alias / array_scalar / cold_transactions | -0.0 [-0.8, +0.8] / +2.9 [-0.0, +6.5] / -1.3 [-4.5, +1.9] |
| mvcc | round_robin / scalar_cast / scalar_precast | -0.8 [-2.5, +0.6] / -0.2 [-2.2, +2.0] / +0.1 [-2.9, +3.5] |
| offset | alias / array_scalar / cold_transactions | -1.7 [-2.8, -0.8] / +0.4 [-1.7, +2.4] / +1.1 [-0.8, +2.9] |
| offset | round_robin / scalar_cast / scalar_precast | -0.9 [-1.8, +0.0] / -2.0 [-4.1, -0.2] / +1.1 [-1.0, +3.6] |
| table | cold_transactions / scalar_cast | +1.4 [-2.7, +6.7] / -0.9 [-2.3, +0.5] |

Every point estimate within 3% (worst mvcc array_scalar +2.9%). Zero builds
run none of the changed code.

### Correctness

Debug lib suites on the c1 tree (`cargo test -p wasmtime --lib -j 24
--test-threads 24`, node 1; the CC-policy rows with `--no-default-features`
plus every default but `transaction-cc-lockbased`), each against the main
line's `--list` (`suite-summary.txt`):

| row | passed / ignored | main-line list (ignored) | list difference |
|---|---|---|---|
| mvcc | 2671 / 24 | 2692 (24) | +3 |
| offset + mvcc | 2941 / 24 | 2962 (24) | +3 |
| offset + undo + mvcc | 2978 / 60 | 3035 (60) | +3 |
| offset + redo + mvcc | 2977 / 60 | 3034 (60) | +3 |
| gcmoving + redo + mvcc | 3014 / 63 | 3074 (63) | +3 |
| parallel + undo + mvcc | 2702 / 61 | 2760 (61) | +3 |
| parallel + mvcc | 2676 / 26 | 2699 (26) | +3 |
| nowait-abort + mvcc | 2645 / 24 | 2666 (24) | +3 |
| wound-wait + mvcc | 2656 / 24 | 2677 (24) | +3 |
| timestamp-ordering + mvcc + offset + redo | 2952 / 60 | 3009 (60) | +3 |
| redo + mvcc | 2687 / 59 | 2743 (59) | +3 |
| undo | 2516 / 61 | 2574 (61) | +3 |
| undo + mvcc | 2693 / 59 | 2749 (59) | +3 |
| redo | 2519 / 61 | 2577 (61) | +3 |

0 failed in every row; the only list difference in each is the three
tests of section 5. No compiler warning in `home_versions.rs` in any row.
(`offset + redo + mvcc` and `wound-wait + mvcc` completed after their
summary loop was stopped for the protocol change; their results come from
the complete logs.) The store tests, the in-place suites and the MVCC
suites also passed on every reverted follow-up before it was measured.

Real-PMEM rows (`--ignored optane_home dax_pmem_fsdax`, fsdax, c1 tree):
Zero / Undo / Redo 7 / 7 / 7, 0 skips (`pmem-summary.txt`), as the final
matrix.

TLA+: `home_store_pending_shards` 9 of 9 as expected (section 4). The
`inplace_version_store` suite was not re-run (it does not model the
sweeps, and this change does not touch the rules it checks).

## 8. MVCC Zero region-runtime waits (report only)

Not changed here (another agent may be changing the offset direct-chain and
object-directory area). Measured with an instrumentation-only build (`inst`
= c1 plus `#[track_caller]` and a call-site tag on
`lock_persistent_metadata` and `lock_object_directory`; not committed),
MVCC table Zero, 16 workers, µs per commit (`waits.txt`). Line numbers are
`region_runtime.rs` of `783d4572e9` (the `inst` tree's are shifted by two).

| lock | caller (per commit) | calls | µs |
|---|---|---|---|
| `object_directory` | `persistent_object_directory_version` (:1460) | 6 | 7.55 |
| `object_directory` | `persistent_object_directory_entry` (:1441) | 4 | 5.06 |
| `persistent_metadata` (+ `object_directory`) | `reserve_persistent_object_record_versions` (:3741) | 1 | 7.22 (+0.60) |
| `persistent_metadata` (+ `object_directory`) | `install_persistent_object_directory_entries_with_version_policy` (:1260) | 1 | 5.89 (+0.64) |
| `persistent_metadata` | `reserve_persistent_root_versions` (:3717) | 1 | 4.37 |
| total | | 3 metadata, 12 directory | 31.3 (main line 16.2 + 13.3 = 29.5) |

**What is shared, and why.** `TransactionRegionRuntime` holds two
region-wide `Mutex`es, one value each for every Store of the region:

- `persistent_metadata` (`PersistentMetadataState`): the object-index
  allocation frontier, the persistent roots and their per-root publication
  versions, and `object_versions`, the per-object record-version counters a
  publication reserves. Region-wide because record versions must increase
  per object across Stores (a recovered or concurrent Store must never
  reuse one) and the root set is one region value.
- `object_directory` (`PersistentObjectDirectoryState`): the shared
  directory `ObjectId -> PersistentObjectDirectoryEntry` (which record is
  each persistent object's current one, its directory version), the
  reservations, the global `next_directory_version`, and the type-layout
  registry. It is how one Store learns another's out-of-place publications.

Per MVCC Zero object commit (table addressing: every commit publishes a new
record): every object read and write first refreshes the object from the
directory (`refresh_persistent_object_from_shared_directory`,
`state.rs` ~5900-6030, `persistent_object_needs_publication`) and reads its
granule version from it (`current_object_version_for_granule` ->
`persistent_object_directory_version`, also in read validation, ~9735);
the publication reserves a record version (metadata, then directory), the
root delta reserves root versions (metadata), and the committed directory
install takes both. All of it is per object or per root key, but each is
a mutex over the whole region, so 16 committers on disjoint objects
serialise on 15 acquisitions per commit; 10 of the 12 directory
acquisitions are pure reads.

**What a fix would take.**

1. The read-only lookups (10 of 12 directory acquisitions,
   `persistent_object_directory_version` and `_entry`) need no exclusion
   from each other: an `RwLock` (or a seqlock-validated read) removes most
   of the 12.6 µs without changing any invariant. `next_directory_version`
   and the type-layout registry would stay behind the write side (layout
   registrations are rare; `recovered_type_layout` is a read).
2. The mutations are per object (`object_versions`, directory entry,
   reservation) or per root key (`persistent_root_versions`): shard both
   states by `ObjectId` (and root key) as the MVCC domains were, with the
   object's metadata and directory entry in the same shard so the
   install's two-lock step becomes one shard lock, and
   `next_directory_version` an atomic allocated under the object's shard
   (per-object monotonicity is what `refresh_...` compares). The
   whole-directory operations (recovered install, GC cleaner and direct
   move prepare, relocation application, `retained_metadata_counts`) take
   every shard in ascending order. Lock order: coordinator -> domains
   shards -> region-runtime shards -> store shards needs checking against
   every current holder (`control_authority.rs`, `recovered_install.rs`,
   the direct-move paths), which is the direct-chain/object-directory area
   the other agent owns.
3. Cheaper but partial: the commit path asks the directory for the same
   object several times per transaction (refresh at read, refresh at
   write, version at certification and validation); caching the entry in
   the transaction for its duration would cut the 10 lookups to about 2,
   but the cache must be invalidated by a concurrent out-of-place
   publication of the object, which today the directory lock orders.

Under MVCC Undo the same directory lookups appear (`w_rt_objdir` 10.3 µs
at 16 workers on the main line, `waits.txt`); under Redo 6-9 µs.

## 9. Status

Branch `fix/mvcc-redo-drain-2026-11-28` (from `783d4572e9`):

- `e56f80192d` perf(home-store): the pending-shard bits (the code of the
  tip).
- `0154abec47`, `ec4d69ba49`, `be557422ff`: the busy-shard skip, the
  own-image install, the retirement reorder; reverted by `32f76f4b15`
  (section 6). Kept in history as the measured record.
- `2c3c9c3a74` the TLA+ model; the docs and evidence commits.

What the branch does and does not achieve:

1. **Correct and modelled**: the two store-wide sweeps visit only shards
   with pending work, with a set-under-write-lock / clear-under-read-lock-
   with-recheck protocol (section 3), checked by TLC with five lost-work
   mutants (section 4), and an invariant asserted at every sweep in test
   builds. Lock acquisitions per commit fall from 128 to about 25 at 16
   workers; the block retirement rate rises (section 7).
2. **Not a scaling fix.** MVCC Redo 1->16 scaling is unchanged (4.4x
   table, 4.5-4.8x offset), throughput moves -12% (table Redo, 8 workers)
   to +4% (offset Redo, 16 workers). The previous round's attribution was
   right about where the wait is and wrong about why: the sweeps wait behind
   other committers' installs on the few shards that matter, not for the
   number of shards. Whether to merge the bits alone is the author's call:
   they are cheap and correct, but measure as noise-to-slightly-negative on
   their own.
3. **What would scale MVCC Redo** (both need the logging-retirement owner,
   section 6): first, the image-log retirement guard keyed on the birth of
   outstanding install groups instead of "no group outstanding in the
   region" (also what keeps sustained 4-worker runs from exhausting the
   log, the matrix harness's F2); then, with that in place, the drain's
   busy-shard skip (`0154abec47`, +12% at 8 workers in the profiles with
   the waits gone) becomes usable.
4. **Matrix F2 answered** (section 6): the 4-worker exhaustion is not
   inherent to deferred installs; it is the region-wide retirement guard.
   The bits do not fix it (4-worker runs get further but still exhaust in
   10 s at 4096 blocks); at 16 workers the main line and the bits keep up.
5. MVCC table Zero's `w_rt_metadata` / `w_rt_objdir`: attributed in
   section 8, not changed.

Cleanup: the Selene build trees, target dirs and stale binaries of c2-c4
and the instrumentation build were removed; `evidence/` is kept (see the
report for the final state). The merge commits used for the harness runs
(`e2c2e7ec75`, `237725025e`, `20488b9eb5`, `2e632039ac`) are unreferenced
objects, not branches; their trees are this branch's commits merged with
`f0ab1d38fb` (`git merge-tree --write-tree <commit> f0ab1d38fb`).
