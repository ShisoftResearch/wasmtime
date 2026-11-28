# Redo image-log retirement: hold a block back only for install groups born before it closed (2026-11-28)

Branch `fix/redo-retirement-birth-2026-11-28`, from `fix/mvcc-redo-drain-2026-11-28`
(the pending-shard bits, `e56f80192d`) merged with the main line
`research/interface-consolidation-2026-11-19` (`f0ab1d38fb`, the comparison-matrix
harness). Fixes the matrix harness's F2 (`2026-11-28-comparison-matrix-harness.md`
section 4): MVCC Redo object commits ran out of the image log at 4 workers.

## 1. The defect

Redo logs a commit's after-images in its stream's log block and image chunk
before the commit point and installs them in their homes after it. Recovery
replays, per granule, the newest committed image whose log block is still in
the log, if its body (chunk) is still live. So a block may be retired only
when no *older* committed image of one of its granules still has a live
body: otherwise recovery would find that older image the newest one and
replay a stale value over the home.

Under MVCC Redo every object commit defers its install (its own snapshot is
still registered when it publishes, `2026-11-28-mvcc-redo-drain.md` section 1).
A deferred commit is an *install group* (`DeferredRedoRetirement`): its chunks
stay live until a drain has installed or superseded every image and its owner
has polled (`poll_redo_retirements`). Those live bodies are exactly the older
images the rule above is about, and the guard for them was region-wide:
`retire_committed_image_logs` retired nothing while
`redo_installs_outstanding` (the `redo_groups_retained` gauge) was non-zero
for the whole region. Under MVCC Redo the gauge is zero only in the gaps
between all workers' transactions. With 4 workers such gaps are rare (the
main line exhausts its 4096-block log after 23k-338k commits in 10 s); any
change that lets an image wait one more drain (the busy-shard skip
`0154abec47`) closes them entirely (0 blocks retired per commit).

The wait is stronger than needed. A block B holds back only for older live
images of its granules, and every such image belongs to a commit that was
logged before B's newer image committed, hence before B closed. Groups born
after B closed hold only newer images (or images of other granules), which
recovery is free to replay.

## 2. Design

Each Redo commit takes a **birth stamp** from the held-image clock (the
clock of the held image streams' birth and close stamps,
`region_runtime/held_images.rs`) once its first redo image is durable and
before its commit point (`TransactionState::stamp_install_group_birth`,
called from `publish_image_records` when it logs a `RedoImage`). The birth is
kept visible to every retirer until the commit's chunks no longer need it:

- **active**: from the stamp until the commit's chunks are retired, held
  (a held image stream's registration, with its own older birth, guards
  them), or handed to a deferred group (`finish_tmemory_redo_install`,
  `defer_redo_retirement`), or the commit ended without a commit point
  (`clear_active`, when no committed stream is left in
  `pending_redo_chunks`);
- **deferred**: a deferred group carries the birth on
  (`DeferredRedoRetirement::birth`), lowered to the held stream's birth when
  the group takes over that stream's held chunks
  (`settle_held_images_at_end`); it is dropped after the owner's poll has
  retired the chunks (`poll_redo_retirements`) or handed them to the region's
  deferred cleanup, which holds every block back by itself.

A block's `close` is the held-image stamp taken when its stream ends. For a
deferred commit that is when the owner's poll retires its chunks and queues
the block (`retire_redo_chunks` -> `finish_commit_lp_cleanup` ->
`retire_committed_image_logs`, outcome `Ended`), not the commit itself; a
later close only holds more back. A block that closed at `close` is retired
only if no birth older than `close` is outstanding (`install_groups_born_before(close)`), in
addition to the guards that stay:

| guard | kept | why |
|---|---|---|
| keep newest | yes | reopen must never reissue a stream name |
| block (Undo, Zero) | yes | an uncommitted undo image may exist |
| held-stream birth (`held_image_streams_born_before`, taking idle streams) | yes | a held stream keeps older bodies live |
| deferred cleanup / leftover (`image_chunks_outstanding`) | yes, region-wide | a chunk retirement in flight or failed, or one an earlier process left |
| install groups (`redo_installs_outstanding`) | **replaced** by the birth guard | |
| `image_retirements_outstanding` (direct moving GC) | unchanged, region-wide | the moving GC needs every body retired, not a per-block rule |

Where the births live. One `InstallBirthSlot` per Store (two `AtomicU64`s:
`active` and the oldest `deferred`), owned by the held-image registry
(`HeldImageStreams::install_births`, `InstallGroupBirths`). Only the owner
writes its slot (plain stores); a retirer scans the slots under a read lock.
The write lock is taken only when a Store registers its slot (lazily, at its
first Redo image; empty slots of Stores that are gone are dropped then). A
slot that still holds a birth when its Store goes stays, as the old gauge
stayed counted; a home-store reset (recovery admission) clears every slot,
as it zeroed the gauge (reopen's leftover guard covers those chunks), and a
group counted before the reset is not republished
(`publish_deferred_install_births` filters on the reset count). Why not one
registry entry per group: under MVCC Redo every object commit has one, so a
shared lock per commit would be one more convoy.

Under Zero no image is a redo image: nothing changes. Under Undo nothing
changes either (no redo images, no groups). No cfg: the slot exists in every
build and is only ever registered by Redo commits.

## 3. Crash-consistency argument

Recovery (Redo, unchanged): per granule, the newest committed image in a
log block that is still present, replayed if its chunk is live. Two things
must hold at every crash point.

**(N) No needed image is lost.** A committed image whose home is not yet
installed must be replayable: its chunk must be live and its block present.
Unchanged by this branch: chunks retire only after the install (or
supersession by a newer installed image) of every image of the commit, and
the block layer retires a block only when all of its chunks are retired.

**(S) No stale image is replayed.** Recovery replays a stale value exactly
when a block B holding a newer committed image I of granule g has been
retired while an older committed image I' of g (commit T') still has a live
body. Claim: when B is retired, every such I' has a retired body.

1. *T' has a birth registered all the time I' is live.* From the stamp
   (after T''s images are durable, before its commit point) until its
   chunks are retired, T''s birth is in one of: its Store's `active` slot;
   a held stream's registration (birth taken before the commit unlocks its
   granules, the held-streams guard of `2026-11-27-logging-cost-model.md`
   8.7); its deferred group (`deferred` slot); the region's deferred
   cleanup (region-wide, holds every block). Every hand-over publishes the
   new holder before the old one is cleared: `defer_redo_retirement` lowers
   `deferred` and then clears `active`; `settle_held_images_at_end`
   republishes the group's (lowered) birth and then removes the held
   registration; `retire_image_chunks_now` registers the chunks in the
   deferred cleanup before it retires them, and the slot is updated only
   after `retire_redo_chunks` returns; `hold_image_chunks` registers the
   held stream before `finish_tmemory_redo_install` clears `active`.
2. *T''s birth is older than B's close.* I is newer than I', so I's commit
   follows T''s commit point: in single-version builds T' holds g's lock
   until it ends; under MVCC the writer of I certifies against T''s
   published commit, which follows T''s commit point. B closes after I's
   commit (a stream's close stamp is taken when it ends, after its last
   commit). Birth and close are RMWs of one atomic clock, ordered by that
   happens-before chain, so `birth(T') < close(B)`.
3. *The retirer sees it.* The retirer is B's owner, after B's close. The
   chain slot store (T') -> T''s commit point -> I's commit -> B's close ->
   the retirer's scan is a happens-before chain, so the scan reads T''s
   store or a later value of that slot; later values are written by T''s
   owner only after step 1 moved the birth elsewhere or retired the chunks.
   So `install_groups_born_before(close(B))` (or the held-stream or
   deferred-cleanup guard) is true and B stays.

Births taken *after* the commit point are not enough: the MVCC model finds
the trace (section 4, `stamp-after-lp`): T' commits and publishes, another
writer commits a newer image and its stream closes before T' registers its
group with a later stamp, so the block is retired while T''s chunk is live.
Stamping after the images are durable but before the commit point is early
enough: before the commit point T''s images are uncommitted, and recovery
never replays them.

**What is durable at each crash point** of a Redo commit T on stream S (log
block B, image chunk C), with the other Stores running:

| crash | durable | recovery | why it is right |
|---|---|---|---|
| before T's images are durable | earlier commits | T absent | |
| images durable, before the commit point (birth stamped) | T's entries, uncommitted | T's images ignored | |
| after the commit point, before the install (deferred or not) | T's images committed, C live, B present (C live) | the newest committed image of each of T's granules is T's (or newer) and replayed | (N) |
| home installed, before C retires | home = T's value | T's image replayed again (same bytes) or a newer one | idempotent |
| while C retires (via the deferred cleanup) | some of C retired | T's image skipped where its body is gone; home already holds it (fenced before retirement) | (N) |
| after C retired, birth dropped, B still present | home = T's value (or newer) | T's entries skipped (no body); an older image of T's granules with a live body would be the newest only once B and every newer block are gone, and (S) keeps B until it is retired | (S) |
| while another Store retires its block B2 that closed after T's birth | | B2 held back while T's birth is outstanding | (S) step 3 |
| while another Store retires its block B0 that closed before T's birth | B0 retired | T's images are newer than B0's or of other granules | (S) step 2, contrapositive |

Undo and Zero: unchanged (no redo images, no births; the block guard and the
held-stream guard stay). After a reopen, `leftover_image_chunks` holds all
commit-time retirement back until a seal of this process discharges it, as
before (`logging-retirement-model` seal-cut mode).

## 4. Model

`docs/shisoft/logging-retirement-model/held_streams.py`, extended (README
"Install groups"). New in the model: install groups (deferred installs that
any Store's drain completes, after the pin rule allows, and whose chunks
only the owner retires at a later poll, with the group still counted during
that poll's retirement attempt as in `poll_redo_retirements`); birth stamps
before the commit point; the per-block group guard; and an MVCC mode
(`--mvcc`): the snapshot opens at begin and closes after the commit
sequence, the granule is released at the publication right after the commit
point, and a commit's own snapshot keeps its images out of their homes, so
every commit defers. Lock mode is the single-version order (granules held to
the end; a deferral is a free choice, standing for a GC pin). One crash at
any state, aborts, failing chunk retirements, 2 Stores, 2 granules, 2
transactions per Store.

| policy | lock mode, Redo | MVCC mode, Redo |
|---|---|---|
| held (the design) | ok 32,949,355 states | ok 13,039,629 |
| region-groups (the old guard) | ok 16,749,069 | ok 5,319,649 |
| stamp-at-begin | ok 21,148,637 | ok 8,572,241 |
| stamp-after-lp (birth at the deferral) | ok 18,537,513 (granule still locked) | **DURABLE** |
| groups-unstamped (groups hold nothing) | **DURABLE** | **DURABLE** |
| groups-ignore-drained (installed, not yet polled) | **DURABLE** | **DURABLE** |
| groups-own-only (another Store's older group ignored) | **DURABLE** | **DURABLE** |
| no-inherit (deferred group drops the held birth) | **DURABLE** | (no held streams) |
| earlier controls (no-birth, no-keep-newest, retire-on-defer, take-busy; Undo no-block, take-busy) | as before | retire-on-defer **DURABLE** |

29 of 29 cases as expected (21 lock mode, 8 MVCC mode) (TLC-style fingerprints, Python on the laptop;
`results-groups-*.txt`, README "Install groups" for the traces). The
`worker_stream_lease` TLA+ model is unchanged: it covers the lease, not
block retirement, which it delegates to this model.

## 5. Implementation

Commit `be0beff19f` (c1):

- `region_runtime/held_images.rs`: `InstallBirthSlot` (`active`,
  `deferred`; owner-written), `InstallGroupBirths` (the slots, `register`,
  `born_before`, `reset`), held by `HeldImageStreams` (the held-image
  registry, which owns the clock), and `HeldImageStreams::birth`.
- `region_runtime.rs`: `register_install_birth_slot`,
  `install_groups_born_before`, `held_image_stream_birth`;
  `image_chunks_outstanding` no longer includes `redo_installs_outstanding`
  (`image_retirements_outstanding`, the direct moving GC's rule, still
  does). `home_store.rs`: the recovery reset clears the slots.
- `state.rs`: `stamp_install_group_birth` (from `publish_image_records`, when
  a commit logs a redo image), `DeferredRedoRetirement::birth`,
  `publish_deferred_install_births`; the hand-overs in
  `defer_redo_retirement`, `finish_tmemory_redo_install`,
  `poll_redo_retirements`, `settle_held_images_at_end` and `clear_active`;
  the per-block check in `retire_committed_image_logs`.
- Counters (`HomeStoreCounters`, so they reach the benchmark's
  `metrics.in_place`): `image_log_blocks_retired`,
  `image_log_blocks_held_by_install_group`,
  `image_log_retirements_put_off_region_wide`. The matrix harness records
  them per run (`image_log_retirement`).
- Tests (`held_image_stream_tests::install_groups`, Redo builds, 3):
  `a_block_that_closed_before_a_group_was_born_retires_while_it_is_outstanding`
  (the F2 fix: fails on the old guard),
  `a_group_born_before_a_block_closed_holds_it_back_until_its_chunks_retire`
  (the hazard: two Stores, a GC pin, B's newer image of A's object installed
  by a drain through B while A has not polled; B's block must stay until A
  polls, and reopen recovers B's value), and its every-cut enumeration
  `a_group_born_before_a_block_closed_holds_it_back_under_every_cut` (every
  flush and fence of B's next commit, A's poll and B's commit that then
  retires the block, before and after, unflushed writes dropped).

## 6. The busy-shard skip, revisited

Commit `e707b17ac5` (c2) re-applies `0154abec47` unchanged (it merged
without conflicts): the transaction-end install service and the bounded
advance at snapshot finish skip a store shard (or candidate) whose lock
another thread holds (`SweepWait::SkipBusy`), keep its pending bit and
request the install service again; GC, compaction, the drain after a
rebase and the single-version service still visit everything
(`SweepWait::Every`). Its safety was modelled by the drain round
(`home_store_pending_shards`, `safe` with the skip, `bad_skip_without_request`
failing). It was reverted only because it stopped block retirement: an
image that waits one more drain kept a group outstanding, and the
region-wide guard then had no quiet moment left. Under the birth guard a
late install delays only the blocks that closed after that group's birth,
by the time the image waits; it changes neither which blocks may be
retired nor what recovery replays (the model's drains already run at any
time, so `held` covers any drain schedule).

Measured with and without it in every evidence set of section 7 (trees c1
and c2). Kept: with the birth guard it retires one block per commit like
c1 (7.1), removes the store sweeps' shard waits (7.2), and gives MVCC Redo
+19-21 % at 16 workers over the main line (7.3), with no significant Undo
change at 16 workers.

## 7. Evidence

Selene (Xeon Platinum 8276M), data on Optane fsdax. Builds and functional
tests on NUMA node 1 under `build-guard2.sh` (`-j 24`); every timing batch
under `timing-guard3.sh redo-retire` (the whole machine idle), runs pinned
to node 0. Trees: `main` = `f0ab1d38fb` (the main line), `c1` =
`be0beff19f` (the birth guard), `c2` = `e707b17ac5` (c1 + the busy-shard
skip). Scripts and summaries in `docs/shisoft/redo-retirement-2026-11-28/`;
raw logs on Selene in `/mnt/nvme-scratch/shisoft/redo-retire-20261128/evidence/`.

### 7.1 F2 repro (matrix harness)

`scripts/transaction-matrix-bench.py run --builds
mvcc-table-redo-lockbased,mvcc-offset-redo-lockbased --data-kinds object
--workloads disjoint-writes --read-ratios 0 --gc off --workers {4,16}
--warmup-ms 1000 --measure-ms 10000` (default 4096-block log), each tree's
own harness and release build, 5 reps, tree order alternating
(`rr-timing.sh f2`, `mx/`). Blocks retired per commit: the new
`image_log_blocks_retired` counter over the measurement window divided by
the window's commits; "held" and "put off" are retirement attempts per
commit that the group guard or a region-wide guard deferred (each retried
at a later commit).

| tree | build | W | ok / runs | commits/s median (min..max) | blocks retired / commit (min..max) | held by a group / commit | put off region-wide / commit | statuses |
|---|---|---|---|---|---|---|---|---|
| c1 | offset Redo | 4 | 5 / 5 | 47,275 (47,024..47,412) | 1.000 (1.000..1.000) | 0.888 (0.880..0.893) | 0.275 (0.274..0.276) | ok |
| c1 | offset Redo | 16 | 5 / 5 | 74,062 (63,485..74,806) | 1.000 (1.000..1.000) | 0.463 (0.447..0.469) | 0.768 (0.758..0.790) | ok |
| c1 | table Redo | 4 | 5 / 5 | 57,459 (56,759..58,282) | 1.000 (1.000..1.000) | 0.884 (0.879..0.892) | 0.309 (0.300..0.316) | ok |
| c1 | table Redo | 16 | 5 / 5 | 89,913 (88,779..90,932) | 1.000 (1.000..1.000) | 0.542 (0.540..0.599) | 0.778 (0.762..0.787) | ok |
| c2 | offset Redo | 4 | 5 / 5 | 48,945 (48,661..49,191) | 1.000 (1.000..1.000) | 0.967 (0.963..0.972) | 0.216 (0.210..0.219) | ok |
| c2 | offset Redo | 16 | 5 / 5 | 103,498 (100,684..104,125) | 1.000 (1.000..1.000) | 1.719 (1.667..1.851) | 0.667 (0.664..0.672) | ok |
| c2 | table Redo | 4 | 5 / 5 | 59,316 (58,840..59,615) | 1.000 (1.000..1.000) | 0.980 (0.970..0.993) | 0.245 (0.240..0.253) | ok |
| c2 | table Redo | 16 | 5 / 5 | 121,083 (119,865..127,990) | 1.000 (1.000..1.000) | 1.328 (1.311..1.436) | 0.729 (0.723..0.740) | ok |

Main line (`f0ab1d38fb`, the same harness and build; the drain round's
`mx/` evidence, 8 reps): table Redo 4 workers 0 of 8 ok (log exhausted after
23k-338k commits), offset Redo 4 workers 4 of 8 ok (46,136-46,899/s);
16 workers 8 of 8 ok, table 87,684-92,560/s, offset 56,505-65,442/s.

- **Every run is ok**, 40 of 40, at 4 and 16 workers, in both trees: no
  `log-exhausted`. Retirement keeps up exactly: one block retired per
  commit (every MVCC Redo commit ends its stream, so one block per commit
  is the steady state), against the main line's exhaustion at 4 workers.
- **The busy-shard skip is usable now**: with c1's guard it retires one
  block per commit as well, and it is the faster tree at both worker
  counts: 16 workers +35 % (table, 121,083 against 89,913/s) and +40 %
  (offset, 103,498 against 74,062/s), 4 workers +3 % / +4 %.

### 7.2 Wait profile (16 workers; 4 for Redo)

`logging_cost_object_commit_profile` (one region, one Store per worker,
disjoint one-object read-modify-writes, 2000 commits per worker after 200
warmup, 32768-block log), wait timers and cost probe on, release `--lib`
binaries with `transaction-storage-optane` (`rr-timing.sh prof`,
`waits.txt`). µs per commit; "retired" = probe events
`retire.image_log_block` per commit (the window is short, so a few blocks
still queued at its end show as < 1):

| cell | W | tree | mean latency | throughput/s | shard-read waits (advance + release sweep) | `io_flush` | retired / commit |
|---|---|---|---|---|---|---|---|
| table Redo | 16 | main / c1 / c2 | 230.5 / 202.9 / **169.6** | 56,386 / 62,572 / **72,114** | 40.0 / 30.1 / under 3 (not in the top 7) | 21.3 / 17.5 / 18.9 | 0.842 / 1.004 / 0.973 |
| offset Redo | 16 | main / c1 / c2 | 318.1 / 300.0 / **225.7** | 43,383 / 45,460 / **57,699** | 66.5 / 54.9 / not in the top 7 | 25.5 / 24.1 / 22.9 | 0.949 / 0.969 / 0.975 |
| table Redo | 4 | main / c1 / c2 | 137.2 / 109.8 / 100.8 | 23,017 / 32,311 / 36,214 | 7.2 / under 1.2 / - | 18.5 / 16.5 / 15.8 | **0.693** / 0.990 / 0.993 |
| offset Redo | 4 | main / c1 / c2 | 184.1 / 162.1 / 146.4 | 20,377 / 20,147 / 25,253 | 4.1 / 2.2 / - | 23.1 / 21.5 / 20.1 | **0.683** / 0.953 / 0.969 |
| table Undo | 16 | main / c1 / c2 | 99.1 / 100.1 / 90.4 | 109,798 / 109,277 / 142,227 | 4.1 main (not in top 7 for c1, c2) | 6.7 / 6.9 / 6.6 | - |
| offset Undo | 16 | main / c1 / c2 | 173.4 / 172.9 / 170.1 | 75,951 / 74,408 / 82,262 | 3.6 main | 9.6 / 9.7 / 9.2 | - |

At 4 workers the main line retires 0.69 blocks per commit while every
commit allocates one (`alloc.log_block` 1.000): the log fills, which is F2.
Both branch trees retire about one per commit. With the skip (c2) the two
store sweeps' shard waits, the largest wait of an MVCC Redo commit on the
main line (40 µs table, 66 µs offset at 16 workers), drop out of the top
seven; what remains is the persistence itself (`io_flush`, the dirty-line
bookkeeping) and the region runtime's object directory (`w_rt_objdir`).
MVCC Undo is unchanged in c1 (it runs none of the retirement change) and
gains with c2 at 16 workers (the bounded advance at snapshot finish also
skips busy shards): table 109,798 (main) / 109,277 (c1) -> 142,227/s in these probe-on runs.

### 7.3 Worker sweep (5 reps; `sweep-*.txt`)

The profile test with probe and timers off, workers 1/2/4/8/16, the six
MVCC cells, trees main, c1 and c2 (c2 only for Undo and Redo: the skip and
the guard run no code under Zero), order rotated per rep and point
(`rr-timing.sh sweep`). Throughput = W x 10^9 / max per-worker wall ns per
commit; paired % = geometric mean over reps of the per-rep ratio, 95 %
bootstrap CI; scaling = median at 16 over median at 1 worker, 95 %
bootstrap CI. MVCC offset Zero at 16 workers is not run (it fails on the
main line in the direct-chain gate, another agent's area).

| cell | W | main/s | c1/s | c2/s | c1 vs main | c2 vs main |
|---|---|---|---|---|---|---|
| table Redo | 1 | 20,027 | 19,635 | 20,211 | -1.5 [-4.3, +0.9] | -1.4 [-6.9, +1.9] |
| table Redo | 4 | 55,068 | 58,228 | 59,041 | +1.3 [-20.3, +24.5] | +11.9 [+1.1, +26.3] |
| table Redo | 8 | 85,246 | 75,768 | 86,020 | -12.0 [-22.4, -1.4] | +0.8 [-8.8, +12.7] |
| table Redo | 16 | 85,795 | 89,233 | 103,537 | +1.4 [-0.7, +4.1] | **+19.1 [+16.1, +22.0]** |
| offset Redo | 1 | 16,654 | 16,830 | 17,078 | +2.6 [+1.2, +4.1] | +2.8 [+2.2, +3.3] |
| offset Redo | 4 | 48,790 | 48,207 | 50,441 | +4.3 [-4.5, +12.7] | +8.1 [-0.5, +19.7] |
| offset Redo | 8 | 69,975 | 71,025 | 79,492 | -0.0 [-7.8, +8.6] | +13.3 [+6.0, +21.5] |
| offset Redo | 16 | 74,484 | 76,184 | 91,945 | +0.3 [-5.2, +5.8] | **+21.1 [+15.1, +25.9]** |
| table Undo | 1 | 30,105 | 30,352 | 27,679 | -0.5 [-6.2, +3.3] | -15.9 [-28.6, -1.3] (two slow reps, 7.3.1) |
| table Undo | 16 | 155,084 | 151,350 | 149,308 | -0.6 [-7.6, +5.6] | -2.2 [-10.3, +5.1] |
| offset Undo | 1 | 24,523 | 24,575 | 24,159 | +7.6 [-0.8, +23.4] | +6.4 [-1.2, +20.2] |
| offset Undo | 16 | 114,255 | 113,531 | 116,724 | -5.1 [-12.9, +0.9] | +0.1 [-8.3, +8.0] |
| table Zero | 1 / 16 | 33,580 / 176,140 | 34,422 / 193,053 | - | +5.8 [+0.4, +14.4] / +7.3 [+3.5, +11.2] | - |
| offset Zero | 1 / 8 | 12,825 / 3,427 | 12,909 / 3,569 | - | +1.4 [+0.4, +3.0] / +2.3 [-2.7, +6.6] | - |

Scaling 1 -> 16 workers:

| cell | main | c1 | c2 |
|---|---|---|---|
| table Redo | 4.28x [4.15, 4.55] | 4.54x [4.09, 4.85] | **5.12x [4.72, 6.05]** |
| offset Redo | 4.47x [4.27, 5.00] | 4.53x [4.29, 4.67] | **5.38x [5.17, 5.60]** |
| table Undo | 5.15x [4.71, 5.78] | 4.99x [4.74, 5.67] | 5.39x [4.89, 7.80] |
| offset Undo | 4.66x [4.58, 6.55] | 4.62x [4.38, 4.93] | 4.83x [4.61, 5.84] |
| table Zero | 5.25x [5.16, 6.28] | 5.61x [5.15, 5.84] | - |

(The intermediate points of every cell are in `sweep-*.txt`.)

- **c1 alone does not change throughput** (Redo at 16 workers +1.4 % and
  +0.3 %, CIs across 0); it changes what the log does over time (7.1),
  which the 2000-commit sweep on a 32768-block log does not reach. Table
  Redo at 8 workers is -12 % [-22, -1], the same point the drain round saw
  for its tree (-12 %, unexplained there); the probe-on profiles do not
  show it.
- **c2 scales MVCC Redo**: +19 % (table) and +21 % (offset) at 16 workers,
  +13 % offset at 8, scaling 4.3x -> 5.1x and 4.5x -> 5.4x, now at MVCC
  Undo's and Zero's level (4.8-5.6x). This is the busy-shard skip's gain the
  drain round could not keep.
- **Undo**: no significant change at 16 workers in either tree.

#### 7.3.1 MVCC table Undo at 1 worker (recheck)

The sweep's c2 -15.9 % at 1 worker came from two slow reps (c2 r1-r5:
30,317 / 29,339 / 27,679 / 19,882 / 20,695/s; main 28.5k-30.9k). Eight more
alternating reps (`rr-chain-undo1.sh`, r101-r108): main 22,311-30,863, c1
26,662-30,762, c2 29,081-30,432/s (median 30,248 against main's 30,317):
no regression; at one worker no other thread holds a shard, so the skip
never triggers.

### 7.4 Correctness

**Targeted tests first** (debug, node 1): the in-place, MVCC Redo, home
store, GC, leftover and restart suites (`held_image_stream_tests
in_place_mvcc_redo in_place_home_tests home_versions in_place_mvcc_tests
in_place_gc_tests leftover restart_undo_tests`) on c2: redo+mvcc 103 passed
and redo 93 passed besides the new tests, whose first version assumed a
deferred commit's block is queued at the commit (it is queued at the poll,
section 2) and was fixed (`24fb7dae00`, `01e1b91237`); then all 3 new tests
pass in both Redo rows (`tip`).

**Lib suites** (the Redo and MVCC rows of `2026-11-27-final-matrix.md`
plus redo, undo, redo+mvcc, undo+mvcc; `rr-libsuite.sh`, debug, node 1,
`-j 24 --test-threads 24`, tree `tip` = `01e1b91237`, each row's test list
against the main line's `f0ab1d38fb`; `tests/suite-summary.txt`):

| row | passed / failed / ignored | main-line list (ignored) | list difference |
|---|---|---|---|
| redo | 2525 / 1 / 61 | 2580 (61) | +7 |
| redo + mvcc | 2693 / 1 / 59 | 2746 (59) | +7 |
| offset + redo + mvcc | 2983 / 1 / 60 | 3037 (60) | +7 |
| gcmoving + redo + mvcc | 3021 / 0 / 63 | 3077 (63) | +7 |
| timestamp-ordering + mvcc + offset + redo | 2959 / 0 / 60 | 3012 (60) | +7 |
| undo | 2519 / 1 / 61 | 2577 (61) | +4 |
| undo + mvcc | 2697 / 0 / 59 | 2752 (59) | +4 |
| offset + undo + mvcc | 2982 / 0 / 60 | 3038 (60) | +4 |
| parallel + undo + mvcc | 2706 / 0 / 61 | 2763 (61) | +4 |
| mvcc | 2675 / 0 / 24 | 2695 (24) | +4 |
| offset + mvcc | 2944 / 1 / 24 | 2965 (24) | +4 |
| parallel + mvcc | 2679 / 1 / 26 | 2702 (26) | +4 |
| nowait-abort + mvcc | 2648 / 1 / 24 | 2669 (24) | +4 |
| wound-wait + mvcc | 2659 / 1 / 24 | 2680 (24) | +4 |

No test removed and ignored counts unchanged in every row. The list
differences are the added tests only: the drain round's four
(`home_versions::tests`: the three pending-shard tests and
`a_skip_busy_sweep_leaves_a_held_shard_for_the_next_service_point`) in
every row, plus this branch's three `held_image_stream_tests::install_groups`
tests in the Redo rows. **The one failure, in 8 rows, is always the same
test**, `benchmark::object::tests::object_cells_run_and_check_their_invariants`
(from the matrix harness merge): its GC-on, one-worker cell saw no GC
barrier in its 100 ms window. It fails in Zero rows too (`offset+mvcc`,
`parallel+mvcc`: logging Zero, which runs none of this change), passes run
alone on both trees, and under the same load (`cargo test benchmark::`, 24
threads, redo + mvcc) fails 1 of 3 runs on the main line and 1 of 3 on the
branch (`tests/quick-summary.txt`). It is a main-line flake: with debug
builds under load, fewer than 16 write commits land in the 100 ms window
after the first persistent GC (the harness's F4, commits slow down after
the first persistent GC, which `fix/gc-after-commit-slowdown-2026-11-28`
is working on).

**Every-cut crash tests** (`cargo test under_every_cut --nocapture`, tip,
debug; `tests/everycut.txt`): every test whose name contains
`under_every_cut` in both Redo rows, 12 of 12 passed in each, 0
violations, including the retirement ones (`retiring-log-cuts`: 28 cuts
MVCC / 20 SV, a commit that retires log blocks; `held-stream-cuts` and
`object-update-cuts ... ending a held stream`, the held-stream retirement;
`mixed-compaction-cuts`) and the new
`a_group_born_before_a_block_closed_holds_it_back_under_every_cut`
(116 cuts in each row: every flush and fence, before and after, of B's
commit while A's older group is live, A's poll, and B's commit that then
retires the block; object 0 always recovers B's value).

**Real PMEM** (`--ignored optane_home dax_pmem_fsdax`, fsdax, `tip`): Zero /
Undo / Redo 7 / 7 / 7 passed, 0 skips (final matrix 7 / 7 / 7).

**Model**: section 4 (laptop, Python), 29 of 29 cases as expected (21 lock mode, 8 MVCC mode).

### 7.5 Zero A/B (offset-read-cost, 14 cases; `ab/`)

Protocol of `2026-11-23-small-correctness-fixes.md`: release harness per
variant, CPU 14 (node 0), Optane data, tree order rotated per round, trees
`main`, `c2` and `aamain` (a byte copy of main's binaries, the A/A control),
6 rounds in two guarded batches; ns per call, geometric mean of per-round
ratios, 95 % bootstrap CI.

| variant | case | c2 vs main | A/A |
|---|---|---|---|
| mvcc | alias / array_scalar / cold_transactions | +0.5 [-0.2, +1.2] / -0.4 [-3.1, +2.5] / +2.0 [-1.2, +5.7] | +0.0 / -0.3 / +1.9 |
| mvcc | round_robin / scalar_cast / scalar_precast | +0.1 [-1.1, +1.5] / -2.9 [-5.1, -0.7] / +1.3 [-0.8, +3.1] | +0.8 / +0.0 / -3.0 |
| offset | alias / array_scalar / cold_transactions | -1.7 [-3.0, -0.5] / -1.6 [-3.6, +0.4] / -1.3 [-5.5, +3.1] | -0.8 / -0.9 / +0.8 |
| offset | round_robin / scalar_cast | -2.5 [-3.3, -1.6] / +0.3 [-0.9, +1.6] | -0.4 / +1.6 |
| offset | **scalar_precast** | **+9.6 [-0.5, +25.1]** (6 rounds) | -1.8 |
| table | cold_transactions / scalar_cast | +0.9 [-2.4, +5.1] / +1.0 [-1.0, +2.8] | -1.0 / -1.6 |

13 of 14 within 3 %. **offset scalar_precast** is over: its six c2 rounds
were 121,076 / 84,958 / 80,441 / 93,737 / 80,105 / 86,159 ns against main's
79,299-88,015 (one round 50 % slow). Ten more rounds of that case alone
(`ab2/`): **+1.6 % [-3.1, +6.9]** (A/A +0.0 [-2.9, +3.1]); pooled over the
16 rounds the geometric mean is +4.6 % [-0.6, +11.3] and the median ratio
+1.3 % (A/A -0.7 / -0.9).

**Is it layout?** (the rule of 2026-11-28: show it from the code, not from
indirect evidence). The case runs Zero offset reads in a warm loop: per
call one transaction, one `tref.cast_read`, one `tglobal.get` and 1000
`tstruct.get` libcalls (`transaction_tstruct_get` -> constructor boundary,
`flush_pending_tmemory_store`, `ensure_active_transaction`,
`PersistentOffset::read_field` -> the direct user read scope and the
lock-based granule read). None of these functions, and nothing they call,
is in a file this branch changed except `state.rs`, whose changed
functions (`publish_image_records`, the Redo install and retirement paths,
`clear_active`) are not on the read path; `clear_active` runs once per
call. The normalized disassembly of every function matching that path
(`rr-disfns.py` (from `rh-discmp.py`: addresses, immediates, anonymous
constants and LLVM suffixes erased, call targets kept), main vs c2 offset
harness binaries, `dis/scalar-precast-path.txt`) differs in seven functions
whose source did not change:

| function | instructions main -> c2 | what differs |
|---|---|---|
| `LockBased::acquire_granule_read` | 262 -> 208 (GOT calls 9 -> 6) | the insert of a newly read granule: main inlines `BTreeMap::entry(..).or_insert` and calls `Handle::insert_recursing`; c2 calls the outlined `Entry::or_insert` (lost inlining on the first-read path; a repeated read of a held granule returns before it) |
| `ObjectRead::project` | 139 -> 149 | the same calls (10 through the GOT, none direct); one more saved register and a reordered length check before the payload copy |
| `DirectUserReadScope::resolve` / `reference_at_record_offset` / `resolve_with_cached_identity` | 916 -> 894 / 67 -> 69 / 49 -> 50 | the poison-error drop glue they call is a different (identical-code-folded) symbol; register allocation |
| `copy_exact::<28, ..>` (record header read) | 49 -> 47 | the vector-growth and `memset` calls of its slow path moved |
| `project_admitted_direct_value` | 283 -> 289 | the same number of calls (18 GOT, 8 direct); one branch to `frontier::validate_header` is a different jump in c2 |

So functions the case executes did change, by inlining and register
allocation that moved with the codegen units (1,255 of 24,172 functions of
the binary differ after normalization, `dis/offset-all-functions.txt`,
almost all unrelated: serde visitors, `Debug` impls, B-tree internals). No
changed function gains an extra call on the repeated-read path, an
indirect call or a lost constant fold that this diff shows; whether the
first-read path's outlined `or_insert` or the `project` reordering costs
anything is not measured. The 10-round recheck is within 3 %. No placement
attempt was made (the recheck's estimate is +1.6 %). The coverage-based
attribution of `tools/layout-attribution-2026-11-28` can audit this case.

## 8. Status

Branch `fix/redo-retirement-birth-2026-11-28` (worktree
`.worktrees/redo-retire-2026-11-28`), from `fix/mvcc-redo-drain-2026-11-28`
(`50b069af7b`) with the main line `f0ab1d38fb` merged (`d1b5f98550`):

- `be0beff19f` fix(transaction): the birth-stamped retirement guard, the
  counters, the harness field, the three tests (c1);
- `e707b17ac5` perf(home-store): the busy-shard skip, re-applied from
  `0154abec47` (c2);
- `2a6cc5eb2e` the extended held-streams model and its results;
- `24fb7dae00`, `01e1b91237` test fixes of the new tests (sequencing, the
  thread transaction per cut);
- docs commits.

1. **F2 fixed**: MVCC Redo object commits at 4 and 16 workers, table and
   offset, 1 s + 10 s at 4096 blocks, 40 of 40 runs ok, one block retired
   per commit (main line: 4 of 16 at 4 workers ok, log exhausted otherwise).
2. **Correct and modelled**: the guard holds back exactly the blocks an
   older live image could make stale (section 3); the model passes the
   design in lock and MVCC mode and fails every control, including
   stamping after the commit point under MVCC and not inheriting a held
   stream's birth.
3. **The busy-shard skip is in**: MVCC Redo scales 4.3x -> 5.1x (table)
   and 4.5x -> 5.4x (offset) from 1 to 16 workers, +19 % / +21 % at 16.
4. **Zero A/B**: 13 of 14 cases within 3 %; offset scalar_precast +9.6 % in
   the 6-round run and +1.6 % [-3.1, +6.9] in a 10-round recheck (pooled
   +4.6 %, median +1.3 %); the functions on its path changed only by
   inlining and register allocation (7.5); handed to the layout-attribution
   agent for its audit.
5. **Harness test flake** (`benchmark::object::tests::object_cells_run_and_check_their_invariants`,
   the GC-on 1-worker cell sees no GC barrier in its 100 ms window under
   suite load): fails in 8 of the 14 suite rows, including Zero rows that
   runs none of this change, passes alone on both trees, and under the
   same `benchmark::` load fails 1 of 3 runs on main and 1 of 3 on the
   branch: a main-line flake (the matrix harness's F4, commits slow down
   after the first persistent GC, `fix/gc-after-commit-slowdown-2026-11-28`).
