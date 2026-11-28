# Commits after a persistent GC: the publication rescan (F4)

Date: 2026-11-28. Branch `fix/gc-after-commit-slowdown-2026-11-28`, worktree
`.worktrees/gc-slowdown-2026-11-28`, from the main line `f0ab1d38fb`
(`research/interface-consolidation-2026-11-19`); every measurement compares
against `f0ab1d38fb`. Finding F4 of the comparison-matrix smoke
(`2026-11-28-comparison-matrix-harness.md`, section 4.1).

Paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/` or `docs/`.

## 1. Summary

- **Cause.** Every persistent GC cycle that runs a control capture (Zero on
  either addressing, and Undo/Redo on offsets:
  `components/derived.rs::CONTROL_CAPTURE_RUNS`) installs selected control
  authority, an append policy, in every region, and it stays installed. The
  per-transaction publication bootstrap
  (`TxDurableLog::bootstrap_publication_allocator`,
  `transaction/persist/publication_binding.rs`) skipped its region rescan
  only while *no* policy was installed (`publication_bootstrap_is_current`).
  So after the first GC every commit ran the full bootstrap, twice (once in
  the commit's allocator check, `ensure_publication_allocator_initialized`,
  and once in `prepare_publication_target`): re-read the selected seal from
  the control log, scan the block table into a physical inventory, validate
  it against the seal, recompute the stream floor and re-attach the same
  issuer. About 3 ms each on Optane, against a 20 µs commit.
- **When it started.** Not in the window. Every main-line merge from
  `e5541a4fb6` (2026-11-27) to `f0ab1d38fb` has it at the same size
  (section 3). The skip itself was added on 2026-11-15 (`ff13b1c0e97`, "remove
  region-wide work from every commit") for the no-policy state only; before
  that every commit ran the full bootstrap, GC or not (its message: 2.4 ms per
  commit before, 48 µs after). So since 11-15 a commit pays that cost again
  as soon as a GC has installed a policy. The S1/G5 merge, the fairness merge
  and the S3 fix are not involved.
- **Undo.** On the table Undo (and Redo) run no control capture, so no policy
  is installed and the skip keeps working: that is why Undo on table was
  healthy with GC on. Undo on offsets does run a capture: the same mechanism
  (section 4).
- **Fix.** The skip also applies with a policy installed, while every region
  keeps the revision (which names the selected batch) that the stream issuer
  was attached under, and the issuer holds that batch's birth floor
  (section 5). Test builds still rescan behind every skip (unless a timing
  test turned the checks off for the process), and now also check that the
  rescan finds the authority the issuer holds.
- **Regression test.** `gc_after_commit_tests.rs`: a deterministic count of
  the bootstraps a production build runs as a full scan, which must stay 0
  for steady commits after each of two GC cycles (it was 2 per commit).
- **Results.** Plan D, 1 worker, GC on, median of 5 x 10 s: Zero on table
  207 to 13,371 commits/s (sv) and 206 to 12,734 (MVCC), p50 4.98 ms to
  23.6 µs; Undo/Redo on offsets 195-351 to 15,317-17,368. GC-off cells and the
  in-place table builds unchanged within 0-3.5 %. Zero A/B: all 14 cases
  within 3 % (worst +1.1 %). 18 lib suites: lists +1 (the new test) in every
  row; one pre-existing flaky harness test fails in 6 MVCC rows (it fails 4/5
  on base in isolation). Real PMEM 7/7/7.

## 2. Reproduction and attribution

The harness repro of F4 (`sv-table-zero-lockbased`, object disjoint writes,
1 worker, GC every 4096 write commits) ran at 275-333 commits/s after the
first GC, 44k/s with GC off or with a cadence that never fires.

A deterministic repro on one Store, without the benchmark driver:
`logging_cost_profile_tests::gc_after_commit_profile` (ignored; Optane fsdax
directory; 1000 commits of one object per phase, a `transaction_persistent_gc`
call between phases, cost probe and wait timers on). `sv-table-zero`, Selene,
node 0, under `timing-guard2.sh` (`evidence/prof-head-sv-table-zero.txt`):

| phase | wall per commit | top steps per commit | mapped reads per commit (`w_map_read@block_region.rs:2602`) |
|---|---|---|---|
| before any GC | 45 µs | `pr.append` 15 µs, `lp.authority` 9 µs | 75 |
| after GC 1 | 6,186 µs | `sv.publication_ids` 3,056 µs, `sv.permits` 3,056 µs | 27,857 |
| after GC 2 | 6,170 µs | `sv.publication_ids` 3,052 µs, `sv.permits` 3,045 µs | 27,863 |

(The probe and wait timers roughly double a fast commit; without them the
same commit is 20 µs before and 3.2 ms after a GC, section 3.) The allocator
refresh counters (`image_refresh_counter`) stay at 0 rebuilds, so it is not
the allocator image; the 3 ms sits in exactly two steps, each about 14,000
mapped block-table and log reads.

- `sv.permits` covers `ensure_publication_allocator_initialized`, i.e.
  `bootstrap_publication_allocator`.
- `sv.publication_ids` covers `prepare_active_publication`, whose
  `prepare_publication_target` calls `bootstrap_publication_allocator` again.

`bootstrap_publication_allocator` runs the full path
(`bootstrap_region_metadata_checking_skip`) unless
`publication_bootstrap_is_current` says the last one is still current. That
check returned `false` as soon as any region had an append policy or a
revision with a selected batch. A GC cycle with a control capture installs
exactly that (`capture/installation.rs`, `commit_with_runtime`: `slot.policy`
replaced, `revision.batch = Some(selected)`), and nothing removes it: control
headers in storage require a validated policy from then on
(`"control headers require validated append policy"`). The full path under a
policy reads the selected seal (`ValidatedControlBundle::read_selected`: the
control-log attempt, seal and carrier scans), scans the block table
(`ControlPhysicalInventory::scan`), validates the inventory against the seal
(`validate_inventory`, which also replays each stream's log snapshot),
recomputes the stream floor and re-attaches the issuer it already has.

## 3. When it started (bisect)

The bisect probe (`gcs_bisect_probe_tests.rs`, scratch, not committed: the
same commits as section 2 through `transaction_commit_for_test`, no probe)
built into `sv-table-zero` at each main-line merge back to `e5541a4fb6`
(base `f0ab1d38fb` plus the reverse non-doc diff, `evidence/bisect/`). Mean
commit latency, 1000 commits per phase:

| main line | before GC | after GC 1 | after GC 2 | GC call |
|---|---|---|---|---|
| `e5541a4fb6` (11-27 07:36) | 32 µs | 3,308 µs | 3,283 µs | 164 ms |
| `96fa85d3ad` (N1) | 32 µs | 3,236 µs | 3,252 µs | 157 ms |
| `45cc58acab` (S1, G5, G4) | 20 µs | 3,237 µs | 3,276 µs | 162 ms |
| `9dbf63673c` (S2, S3, S5) | 20 µs | 3,259 µs | 3,324 µs | 159 ms |
| `783d4572e9` (fairness) | 20 µs | 3,221 µs | 3,259 µs | 159 ms |
| `f0ab1d38fb` (harness) | 20 µs | 3,199 µs | 3,311 µs | 159 ms |

The post-GC cost is the same at every merge: it is older than the window.
(The pre-GC step from 32 to 20 µs is S1, which removed the per-commit root
reseeding.) The mechanism dates from `ff13b1c0e97` (2026-11-15): it added the
bootstrap skip "while no region has an append policy". Before it every
commit ran the full bootstrap, with or without a GC; since then a commit
pays it again once a GC has installed a policy. No later change touched the
condition (`git blame`: `ed8baa571b7` 10-27 for the surrounding function,
`ff13b1c0e97` for the check). None of the suspects named in the task (S1's
restart mark, G5's version clock, the held image streams, the S3 batches) is
involved: the probe shows no cost in `sv.gc_observe` or the image streams,
and the restart mark is a pending flag.

## 4. Undo on table and Undo on offsets

`components/derived.rs`: `CONTROL_CAPTURE_RUNS == OFFSET_FEATURE ||
!IN_PLACE_FEATURES`. Undo and Redo on the object table run no control capture
(their homes are updated in place and their GC never relocates through a
control batch; `in_place_home_tests::persistent_gc_report_times_no_control_capture_that_never_runs`
pins `control_prepare_calls == 0`). Their cycles install no append policy, so
the old skip kept working after a GC: Undo on table was healthy with GC on
(27k/s, about 20 GCs in 3 s). Undo and Redo on offsets do run a capture, so
they have the same defect. The same profile on `sv-offset-undo`
(`evidence/prof-{head,fix}-sv-offset-undo.txt`, wall per commit with probe):

| | before GC | after GC 1 | after GC 2 | steps after GC |
|---|---|---|---|---|
| `f0ab1d38fb` | 72 µs | 9,141 µs | 9,133 µs | `sv.permits` 4,524 µs, `sv.publication_ids` 4,508 µs; 27,867 mapped reads per commit, each also through the offset byte-range lock (`w_map_bytes_slice`, 1.4 ms) |
| fix | 73 µs | 81 µs | 80 µs | `sv.publication_ids` 3.4 µs, `sv.permits` 2.5 µs; 111 mapped reads, as before GC |

Same cause, same fix: the offset rescan is larger (about 4.5 ms per
bootstrap) because every mapped read on offsets also takes the backing's
byte-range read lock. That is the 231/s of F4 for Undo on offsets.

## 5. Fix and safety argument

`publication_bootstrap_is_current` (`persist/publication_binding.rs`) now
reads, per region, the installed policy and then the revision, and returns
current when

1. every region's revision names exactly the installed policy's selected
   batch (`revision.batch == policy.selected().id()`, `None` for no policy),
   and every region names the same batch;
2. the runtime's stream issuer is attached for these slots, with this
   authority (each region's scope and revision) and with this batch's birth
   floor (`durable_stream_issuer_is_current`, which compared the floor only
   with `None` before).

Reading the policy before the revision means an installation in between is
seen as a revision whose batch differs from the policy read, so it never
matches. With no policy this is the old condition exactly.

What the skipped full path would have established, and why an unchanged
authority already implies it:

- **Stream floor.** Unchanged from the no-policy argument of `ff13b1c0e97`:
  once the issuer is attached for the cohort, application streams are issued
  only by that shared issuer, which raises its floor past every stream it
  issues, so a rescan finds no application stream above it. The selected
  birth floor is a property of the selected batch, which the revision names;
  the issuer was advanced past it when it was attached
  (`attach_durable_stream_issuer`, `issuer.advance_floor`), and the issuer
  only grows.
- **The selected seal is still the current one.** A seal is written only
  inside a control capture. A capture excludes every native mutation of its
  cohort (`NativeExclusion::begin_mutation` checks `capture_installed` on its
  fast path and `check_unclaimed` otherwise) until the installation swap,
  which bumps every region's revision, so the next bootstrap is not current
  and runs in full. A capture that stops after its preparation began stays
  pending and keeps `native.capture` set (`CaptureBarrier::drop`), so no
  application commit runs under the old policy beside an uninstalled seal.
- **The physical inventory matches the seal.** Between installations every
  append is checked against the installed policy itself
  (`policy_before_append`, `policy_check_stream`, `policy_before_lp`) and
  holds a lease validated against the revision (`OwnedAppendLease::validate`).
  Another process cannot store to a backing this runtime's execution owner
  holds (`StorageExecutionOwner::claim`, checked by every native mutation).
  What the per-commit rescan additionally caught is a store to the backing
  that bypasses the slot within this process, i.e. a runtime bug; test builds
  keep catching that (next item), production builds no longer pay 3 ms per
  commit for it. The same trade was made for the no-policy state on 11-15.
- **Test builds.** As before, test builds run the full path behind every skip
  (unless a timing test turned the checks off) and fail if the rescan finds a
  stream above the issuer's floor. They now also fail if the rescan reads a
  selected authority or birth floor other than the one the issuer is attached
  under (`validate_durable_stream_authority`). So every lib test that commits
  after a GC checks the skip.

First commit after a cycle: the installation changed the revision, so that
commit's two bootstraps run in full (or the GC's own maintenance publication
already re-attached the issuer under the new authority); every later commit
skips.

The change is in the publication bootstrap and the issuer currency check
only; no storage format, lock order or trait changes. Lock order is
unchanged: the skip reads the slot state mutex and the runtime's
log-segment snapshot, as before.

### Tests

- `gc_after_commit_tests::commits_after_persistent_gc_do_not_rescan_the_region`
  (all builds with cranelift, gc, wat, unix): seed one object, 16 commits,
  then two GC cycles each followed by one commit and 16 more. Counts
  (`publication_binding::bootstrap_counter`, test-only) the bootstraps a
  production build would run in full: 0 for the 16 before any GC, at most 2
  for the first commit after a cycle, 0 for the 16 after it. In builds whose
  cycles run a control capture it also requires the report to show one
  (`control_prepare_calls > 0`), so the test covers the installed-policy
  state. The value survives a reopen.
- With the fix's test and counter but the old skip condition
  (`gcs-revert.py`), the test fails: `cycle 0: 16 commits after GC rescanned 32 times (0 skipped); before it: 0` (`evidence/regress-revert-sv-table-zero.txt`). With the fix it passes (`evidence/regress-fix-sv-table-zero.txt`).

## 6. Evidence

### 6.1 Plan D before and after (harness, Optane, node 0)

`transaction-matrix-bench.py run --plan D --repetitions 5` (object disjoint
writes, 0 % reads, 1 worker, 1 s warmup + 10 s window, GC every 4096 write
commits), once with the 12 builds of `f0ab1d38fb` (`bin-before`, built from
the pristine tree) and once with the 12 builds of the fix (`bin-after`), each
batch under `timing-guard2.sh` (`evidence/planD-{before,after}.jsonl`).
Median committed operations/s over 5 repetitions [min..max], p50 latency, and
GC calls in the window:

| build | GC off before | GC off after | GC on before | GC on after | GC on p50 before / after | GCs before / after |
|---|---|---|---|---|---|---|
| sv-table-zero | 44,227 | 44,179 | **207** | **13,371** [13,062..13,471] | 4,981 / 23.6 µs | 0 / 33 |
| sv-table-undo | 42,348 | 41,438 | 26,929 | 25,857 | 23.6 / 23.6 µs | 65 / 64 |
| sv-table-redo | 40,681 | 40,196 | 25,840 | 25,472 | 24.6 / 24.6 µs | 63 / 62 |
| sv-offset-zero | log-exhausted | log-exhausted | log-exhausted | log-exhausted | | |
| sv-offset-undo | 32,347 | 32,199 | **197** | **17,368** | 5,243 / 32.8 µs | 0 / 43 |
| sv-offset-redo | 31,730 | 30,615 | **197** | **16,974** | 5,243 / 34.8 µs | 0 / 42 |
| mvcc-table-zero | 36,457 | 37,067 | **206** | **12,734** | 4,981 / 27.6 µs | 0 / 32 |
| mvcc-table-undo | 33,633 | 33,076 | 23,235 | 22,831 | 28.7 / 28.7 µs | 56 / 56 |
| mvcc-table-redo | 21,775 | 21,283 | 20,920 | 20,744 | 45.1 / 45.1 µs | 51 / 50 |
| mvcc-offset-zero | log-exhausted | log-exhausted | log-exhausted | log-exhausted | | |
| mvcc-offset-undo | 26,653 | 26,634 | **195** | **15,910** | 5,243 / 38.9 µs | 0 / 39 |
| mvcc-offset-redo | 17,939 | 17,613 | **351** | **15,317** | 2,884 / 57.3 µs | 0 / 38 |

- Every build whose GC runs a control capture (Zero on table, Undo and Redo
  on offsets, both visibilities) was at about 200/s with GC on and now commits
  at its GC-off latency between collections (GC-on p50 within 1-2 µs of GC
  off). The in-place table builds (Undo, Redo on table) are unchanged, as
  expected: they install no policy.
- Zero on offsets fails both before and after with log exhaustion within
  about 0.1 s (F1: one 512 KiB log block per write commit, area of
  `feat/zero-offset-gate-2026-11-28`); its GC cadence never fires first. Not
  in this branch's scope.
- GC off: the fix changes no executed code in a cell without GC (no policy is
  installed; the skip condition reduces to the old one). The after batch is
  0-3.5 % lower in 8 of 10 cells (`sv-offset-redo` -3.5 %, ranges not
  overlapping), +1.7 % in one; the two batches ran 25 minutes apart with
  different binaries, so this mixes drift and code layout. The Zero A/B
  (6.2) is the interleaved comparison.
- **What GC on now measures.** With the per-commit rescan gone, the GC-on
  cells show the cost of the collection itself: Zero on table spends 6.9 s
  of the 10 s window in 33 cycles (208 ms each, max pause 219 ms) and
  commits 13.4k/s; Undo/Redo on offsets about 4.1-4.3 s in 42-43 cycles
  (97-100 ms each); in-place table builds 3.6 s in 62-65 cycles (56-58 ms).
  At 64 live objects a 200 ms cycle is large; the cycle cost (control
  capture, compaction) is a separate question from F4 and is not changed
  here (section 7).

### 6.2 Zero A/B, 14 cases (offset-read-cost harness)

Protocol of `2026-11-23-small-correctness-fixes.md` (final-matrix A/B, as
scripted in `n1s-ab-*.sh`): release harness (CGU 16) built from base
`f0ab1d38fb` and the fix in one build path, `aabase` the byte copy of base
(A/A), CPU 14 (node 0), Optane fsdax data dir, tree order rotated per round,
cold 3 x 20 rounds and warm 3 x 6 rounds pooled, every batch under
`timing-guard2.sh` (`evidence/ab-final/`, 1,152 runs, 0 failed). ns per call,
change vs base (positive = slower) with the 95 % bootstrap CI of the median
ratio:

| case | A/A | fix |
|---|---|---|
| mvcc alias | -0.5 % | +0.8 % [-0.5, +2.3] |
| mvcc array_scalar | +0.3 % | -0.5 % [-2.2, +1.1] |
| mvcc cold_transactions | +0.2 % | -1.6 % [-3.0, -0.6] |
| mvcc round_robin | -0.4 % | +0.6 % [-0.7, +2.5] |
| mvcc scalar_cast | -0.3 % | -1.1 % [-2.9, +0.5] |
| mvcc scalar_precast | +0.9 % | -5.1 % [-6.0, -3.4] |
| offset alias | +0.5 % | -3.2 % [-4.4, -1.9] |
| offset array_scalar | +1.4 % | -1.7 % [-2.8, -0.9] |
| offset cold_transactions | +0.4 % | -2.7 % [-3.9, -2.0] |
| offset round_robin | +0.1 % | -1.7 % [-2.6, -0.8] |
| offset scalar_cast | -0.1 % | -0.9 % [-2.5, +0.6] |
| offset scalar_precast | +2.0 % | -1.4 % [-3.4, +0.8] |
| table cold_transactions | +0.1 % | +0.6 % [-0.8, +2.0] |
| table scalar_cast | +0.3 % | +1.1 % [-0.6, +2.5] |

All 14 within 3 % (worst +1.1 %, A/A worst +2.0 %), so no case needs the
layout attribution of the 2026-11-28 rule. The harness runs no GC, so no
policy is installed and the changed condition takes the branch it took
before. Why several offset and MVCC cases got 1.6-5.1 % *faster* is not
attributed here: the normalized disassembly diff of the harness binaries
(`n1f-discmp.py`, base vs fix, `evidence/discmp/`) shows codegen churn far
beyond the edited functions, so this is not "layout" on direct evidence:

| binary | functions | differ | changed / only base / only fix | outside `transaction`/`tmemory` |
|---|---|---|---|---|
| offset | 24,165 | 1,824 | 1,330 / 261 / 233 | 575 (e.g. postcard/serde visitors) |
| mvcc | 24,239 | 128 | 123 / 3 / 2 | 109 |
| table | 23,388 | 170 | 142 / 15 / 13 | 24 |

The edited functions are among them (`publication_bootstrap_is_current`,
`durable_stream_issuer_is_current`, `bootstrap_publication_allocator`; on
offset the first is no longer a separate symbol in the fix and the second
is newly outlined). Whether a case executes any differing function needs
the executed-function sets of `tools/layout-attribution-2026-11-28`; the
harness's read loops run no publication (read-only transactions commit
without a publication, `can_commit_without_publication`), so the edited
functions are at most on the setup path, which is not timed.

### 6.3 Lib suites and real PMEM

The 18 lib-suite rows of `2026-11-27-final-matrix.md` (`cargo test -p
wasmtime --lib`, debug, `-j 24 --test-threads 24`, node 1 under the build
guards, `evidence/suite/summary`). For each row the test list of the fix and
of base (`fix.patch` reverted in the same tree) was taken: in all 18 rows the
only difference is the added
`gc_after_commit_tests::commits_after_persistent_gc_do_not_rescan_the_region`
(+1, nothing removed).

| row | passed / ignored | list fix / base |
|---|---|---|
| none | 2518 / 23 | 2541 / 2540 |
| mvcc | 2671 / 24, **1 failed** | 2696 / 2695 |
| offset | 2761 / 23 | 2784 / 2783 |
| offset + mvcc | 2941 / 24, **1 failed** | 2966 / 2965 |
| undo | 2517 / 61 | 2578 / 2577 |
| redo | 2520 / 61 | 2581 / 2580 |
| offset + undo + mvcc | 2978 / 60, **1 failed** | 3039 / 3038 |
| offset + redo + mvcc | 2978 / 60 | 3038 / 3037 |
| gcmoving | 2797 / 25 | 2822 / 2821 |
| gcmoving + redo + mvcc | 3014 / 63, **1 failed** | 3078 / 3077 |
| parallel + undo + mvcc | 2703 / 61 | 2764 / 2763 |
| parallel + mvcc | 2676 / 26, **1 failed** | 2703 / 2702 |
| nowait-abort + mvcc | 2646 / 24 | 2670 / 2669 |
| strict-2pl | 2482 / 23 | 2505 / 2504 |
| wound-wait + mvcc | 2657 / 24 | 2681 / 2680 |
| wait-die | 2499 / 23 | 2522 / 2521 |
| optimistic-validation + offset + undo | 2749 / 62 | 2811 / 2810 |
| timestamp-ordering + mvcc + offset + redo | 2952 / 60, **1 failed** | 3013 / 3012 |

The one failure, in 6 of the 10 MVCC rows, is the same test:
`benchmark::object::tests::object_cells_run_and_check_their_invariants`
(added with the harness, `f0ab1d38fb`), at its assertion
`record.metrics.gc.barriers > 0` (`benchmark/object.rs:850`) for a
one-worker MVCC cell with GC on: no GC ran inside its 100 ms window (a GC
needs 16 write commits in the window at 50 % reads). **It predates the fix**:
in isolation, debug `mvcc` row binaries, 5 runs each
(`evidence/objcell/summary`), base `f0ab1d38fb` failed 4 of 5 and the fix 2
of 5 (all failures on Zero cells: DisjointWrites, HotKey, WriteSkew). It is
a timing assumption of the harness test (a debug MVCC build does not always
commit 32 operations in 100 ms after the warmup's GC), not a runtime error;
it is left to the harness owner (section 7).

Real PMEM (`os-pmem.sh` rows, `--ignored optane_home dax_pmem_fsdax`, fsdax
on `/mnt/wasmtime-optane-gc`): Zero 7/7, Undo 7/7, Redo 7/7, 0 skips
(`evidence/pmem/summary`).

## 7. Open items

- **GC cycle cost is now what GC on measures.** Zero on table spends about
  208 ms per cycle at 64 live objects (6.9 s of a 10 s window at a cycle per
  4096 write commits), Undo/Redo on offsets about 100 ms, the in-place table
  builds about 57 ms (section 6.1). Not part of F4; not investigated here.
- **The policy-installed slow paths cost about 5-10 % per commit.** With a
  policy installed the slot's lock-free `plain` snapshot is off, so lease
  validation takes the slot mutex (`w_policy_validate`, 17 per commit,
  about 0.4 µs) and a few other checks go through the mutex: 47 to 50-52 µs
  per commit with the probe on `sv-table-zero`, 73 to 80-81 µs on
  `sv-offset-undo`. Within a small factor, left as is.
- **Test-build cross-check and `measure_without_checks`.** The skip's
  cross-check (full rescan behind every skip) is off for the whole process
  once any timing test or benchmark cell calls
  `image_refresh_counter::measure_without_checks`, which is process-wide and
  never reset. The regression test does not rely on it (it counts the
  decision), but "every lib test that commits after a GC checks the skip"
  holds only for tests that run before such a call in the same process.
- **Flaky harness test** `object_cells_run_and_check_their_invariants`
  (section 6.3), pre-existing; harness owner.
- **F1** (Zero on offsets: a log block per write commit) still keeps every
  Zero-offset cell of plan D at log exhaustion, before and after; area of
  `feat/zero-offset-gate-2026-11-28`.

## 8. Evidence and cleanup

Selene `/mnt/nvme-scratch/shisoft/gc-slowdown-20261128/evidence` (29 MB:
suite logs, A/B runs, profiles, plan D results, scripts `gcs-*`, binary
checksums). A compact copy is in `docs/shisoft/gc-slowdown-2026-11-28/`
(summaries, profiles, bisect outputs, plan D JSON lines, A/B matrix,
disassembly-diff lists, scripts). The Selene build trees, target dirs,
binaries and the sibling symlink were removed; the Optane directories
(`gcs-*`) were removed after each run; the shared `cfg-shared2` tree was not
touched.

Commits on `fix/gc-after-commit-slowdown-2026-11-28`: `5a555d623a` (fix and
regression test), `65b149e096` (profile aid), and this document.
