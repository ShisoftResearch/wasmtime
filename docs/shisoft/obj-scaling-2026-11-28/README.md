# Object-commit scaling on table addressing (2026-11-28): evidence

Branch `fix/object-commit-scaling-2026-11-28` from `159d469c32` (the main line
of `research/interface-consolidation-2026-11-19`). Measured on Selene (Xeon
Platinum 8276M, NUMA node 0, Optane fsdax `/mnt/wasmtime-optane-gc`), every
timing batch under `timing-guard.sh` (`TIMING.lock`, node 0 idle). Release
`cargo test --lib` binaries with `transaction-storage-optane`, one per cell,
running `logging_cost_object_commit_profile` (one region, one Store per
worker, disjoint object read-modify-writes through the production commit
driver, 2000 measured commits per worker after 200 warmup).

| tag | commit | what |
|---|---|---|
| base | `159d469c32` | main line |
| inst | `cf8c5791e2` | main line + wait timers on the MVCC, home-store and storage-config locks (inert unless a test enables them) |
| s1 | `6fc83b2674` | + deferred persistent mark restart (S1) |
| g5 | `07f6584f6d` | + lock-free object image version clock (G5) |
| fin | `0148d9527b` | + Redo MVCC release off the domains lock, retirement poll at every transaction end (G4) = tip |

## Worker sweep (base vs fin, 5 alternating reps, table addressing)

Throughput = workers x commits / slowest worker's wall time; latency = mean
commit latency. Paired % = geometric mean over reps of fin/base of the same
rep, 95% bootstrap CI over reps. Scaling = median throughput at 16 / at 1
worker, 95% bootstrap CI. `sweep.json` has every point.

| cell | W | main line commits/s | tip commits/s | main line µs | tip µs | paired throughput [95% CI] |
|---|---|---|---|---|---|---|
| sv.table.zero | 1 | 27161 | 35436 | 33.8 | 24.7 | +48.7% [+29.9, +79.2] |
| sv.table.zero | 2 | 39640 | 72160 | 46.8 | 24.2 | +81.0% [+77.6, +84.5] |
| sv.table.zero | 4 | 50598 | 134454 | 74.1 | 25.8 | +170.0% [+162.5, +176.0] |
| sv.table.zero | 8 | 39166 | 190990 | 187.9 | 31.4 | +382.9% [+342.8, +426.5] |
| sv.table.zero | 16 | 34441 | 248787 | 441.0 | 53.6 | +612.4% [+585.4, +640.4] |
| sv.table.undo | 1 | 19354 | 24767 | 48.4 | 37.0 | +29.5% [+28.3, +30.8] |
| sv.table.undo | 2 | 30106 | 44576 | 60.1 | 41.0 | +42.6% [+23.0, +74.6] |
| sv.table.undo | 4 | 45770 | 71870 | 78.8 | 44.9 | +62.9% [+40.0, +89.2] |
| sv.table.undo | 8 | 38917 | 127922 | 183.4 | 48.1 | +245.7% [+218.0, +276.5] |
| sv.table.undo | 16 | 36672 | 177252 | 400.2 | 63.9 | +363.5% [+333.4, +392.7] |
| sv.table.redo | 1 | 18844 | 23873 | 49.7 | 38.4 | +28.0% [+24.0, +32.8] |
| sv.table.redo | 2 | 33126 | 40622 | 56.7 | 44.1 | +25.8% [+0.3, +58.2] |
| sv.table.redo | 4 | 45245 | 75727 | 81.3 | 45.7 | +67.8% [+45.6, +95.0] |
| sv.table.redo | 8 | 39876 | 139201 | 186.2 | 48.2 | +225.7% [+184.6, +272.8] |
| sv.table.redo | 16 | 37279 | 147195 | 399.8 | 65.5 | +326.2% [+302.8, +361.5] |
| mvcc.table.zero | 1 | 32951 | 31693 | 27.2 | 28.1 | -2.9% [-7.7, +0.4] |
| mvcc.table.zero | 2 | 55793 | 55583 | 31.8 | 31.9 | -0.1% [-4.7, +4.8] |
| mvcc.table.zero | 4 | 99056 | 96302 | 35.0 | 35.7 | -3.5% [-7.0, -0.4] |
| mvcc.table.zero | 8 | 138882 | 140169 | 47.3 | 46.4 | +1.1% [-6.8, +11.4] |
| mvcc.table.zero | 16 | 83453 | 90001 | 142.7 | 128.5 | +8.2% [-8.7, +20.7] |
| mvcc.table.undo | 1 | 20756 | 21399 | 44.0 | 42.8 | +0.3% [-5.4, +6.5] |
| mvcc.table.undo | 2 | 37362 | 35831 | 48.7 | 50.3 | -2.7% [-3.7, -1.9] |
| mvcc.table.undo | 4 | 67312 | 48317 | 53.4 | 60.6 | -19.6% [-29.8, -5.8] |
| mvcc.table.undo | 8 | 100143 | 92195 | 67.8 | 68.4 | -6.5% [-20.2, +10.8] |
| mvcc.table.undo | 16 | 73212 | 71336 | 153.3 | 162.0 | -1.6% [-8.7, +6.1] |
| mvcc.table.redo | 1 | 20017 | 19425 | 45.7 | 47.1 | -3.8% [-5.3, -1.7] |
| mvcc.table.redo | 2 | 32704 | 32215 | 56.2 | 56.6 | -1.7% [-3.5, -0.4] |
| mvcc.table.redo | 4 | 52508 | 54584 | 67.3 | 67.3 | +4.5% [-16.0, +28.6] |
| mvcc.table.redo | 8 | 51201 | 81006 | 129.5 | 86.5 | +59.9% [+48.3, +72.8] |
| mvcc.table.redo | 16 | 25175 | 62754 | 543.7 | 203.4 | +161.7% [+118.2, +229.6] (n=4: one main-line run ran out of chunks) |

| cell | main line 1→16 [95% CI] | tip 1→16 [95% CI] | tip, throughput relative to 1 worker |
|---|---|---|---|
| sv.table.zero | 1.27x [1.24, 2.17] | 7.02x [5.88, 7.49] | 1:1.00 2:2.04 4:3.79 8:5.39 16:7.02 |
| sv.table.undo | 1.89x [1.79, 2.04] | 7.16x [6.13, 7.41] | 1:1.00 2:1.80 4:2.90 8:5.17 16:7.16 |
| sv.table.redo | 1.98x [1.85, 2.04] | 6.17x [5.85, 7.80] | 1:1.00 2:1.70 4:3.17 8:5.83 16:6.17 |
| mvcc.table.zero | 2.53x [2.39, 3.43] | 2.84x [2.63, 3.28] | 1:1.00 2:1.75 4:3.04 8:4.42 16:2.84 |
| mvcc.table.undo | 3.53x [3.01, 3.82] | 3.33x [3.03, 3.79] | 1:1.00 2:1.67 4:2.26 8:4.31 16:3.33 |
| mvcc.table.redo | 1.26x [1.07, 1.45] | 3.21x [2.86, 3.98] | 1:1.00 2:1.66 4:2.81 8:4.17 16:3.21 |

MVCC cells at 1-4 workers are bimodal from run to run in every build (some runs ~25% slower); the interleaved attribution run (`attr.txt`: base, inst, s1, g5, fin in each rep) shows it in the main line too (MVCC Undo at 4 workers: base 46-68k, fin 60-68k commits/s), so the sweep's -3 to -20% points there are not attributable to a change set. Sustained MVCC Redo (`waits-8w.txt`, long runs): the tip ran 16 x 4000 and 8 x 6000 commits (64k and 48k, above the 32768 log blocks) with 0.91 image-log blocks retired per commit; the main line retired 0.81 at 8 x 6000 and runs out of region chunks at 16 x 2000 in 1 of 5 sweep runs and in the separate main-line run `X-base-mvcc.table.redo-w16` (as did the S1-only build's profile run).

## Wait timers at 8 workers (probe and timers on, inst vs fin)

Largest lock waits per commit, µs (io_* excluded; `waits-8w.txt` has the
full lists and the probe's steps):

| cell | inst µs/commit | largest waits (inst) | fin µs/commit | largest waits (fin) |
|---|---|---|---|---|
| sv.table.zero | 264 | objdir 106.8, map_read 19.9, metadata 3.6 | 50 | map_read 3.2, dirty_block 2.8, dirty_take 2.4 |
| sv.table.undo | 229 | objdir 47.6, map_read 30.9, dirty_take 4.2 | 95 | map_read 5.8, dirty_take 5.2, dirty_mark 3.6 |
| sv.table.redo | 238 | objdir 51.1, map_read 32.5, dirty_take 4.2 | 90 | map_read 5.3, dirty_take 5.0, dirty_mark 3.4 |
| mvcc.table.zero | 64 | mvcc_domains 6.0, map_read 3.1, dirty_block 2.8 | 64 | mvcc_domains 5.7, map_read 3.0, dirty_block 2.8 |
| mvcc.table.undo | 116 | map_read 5.9, mvcc_domains 5.1, dirty_take 4.7 | 107 | map_read 5.5, dirty_take 4.4, mvcc_domains 4.4 |
| mvcc.table.redo | 560 | mvcc_domains 239.8, home_shard_read 20.8, map_read 15.5 | 154 | home_shard_read 16.0, mvcc_domains 7.1, map_read 5.3 |

The timers and the probe add their own cost (sv.table.zero: 50 µs here, 31 µs in the sweep). At 16 workers the tip's MVCC Zero commit waits 39 µs per commit on the MVCC domains mutex (4 acquisitions: prepare, read, certification lookup, prune), the remaining MVCC serialisation (not changed in this round).

## Correctness

- Release lib suite of every cell binary (the profile builds, `transaction-storage-optane`): main-line list + 4 (SV, MVCC Zero/Undo) or + 5 (MVCC Redo) tests, all passed: sv.table.zero 2510/30 (2536), sv.table.undo 2506/68 (2570), sv.table.redo 2509/68 (2573), mvcc.table.zero 2660/31 (2687), mvcc.table.undo 2679/66 (2741), mvcc.table.redo 2673/66 (2734) (passed/ignored (main-line total)).
- Debug lib suites (final-matrix rows), main-line `--list` in parentheses: none 2495/23 (2514), mvcc 2645/24 (2665), undo 2491/61 (2548), redo 2494/61 (2551), offset+redo+mvcc 2947/60 (3002), gcmoving+redo+mvcc 2984/63 (3042), offset+undo+mvcc 2949/60 (3004), parallel+undo+mvcc 2674/61 (2730); 0 failed. The last two (and none, undo) ran on the G4 tree before its final form; the rows whose code changed after (redo, mvcc, offset+redo+mvcc, gcmoving+redo+mvcc) were re-run on the tip. Added tests: S1 2, G5 1, G4 1 (home store) + 1 (MVCC Redo).
- Real PMEM rows (`--ignored optane_home dax_pmem_fsdax`): pmem-zero, pmem-undo, pmem-redo 7/7 each (as the final matrix), on the tip.
- TLA+ (`tests/transaction_gc_tla/inplace_version_store`, TLC locally): 68/68 checks as expected (`tla-inplace-version-store.jsonl`). No model covers the in-memory incremental mark (S1) or the image version clock (G5).

## Zero A/B (offset-read-cost, 14 cases, CPU 14, 6 rounds, rotated tree order)

Medians of per-round paired ratios (geometric mean), 95% bootstrap CI over rounds; `ab.txt` has every case.

| case | inst (timers only) | s1 | tip |
|---|---|---|---|
| mvcc alias | +0.3 | -3.3 | -1.6 |
| mvcc array_scalar | +0.3 | -5.7 | -4.3 |
| mvcc cold_transactions | +2.1 | +1.0 | -4.2 |
| mvcc round_robin | +0.5 | -2.6 | -1.0 |
| mvcc scalar_cast | -0.2 | -6.5 | -6.7 |
| mvcc scalar_precast | +1.4 | +1.1 | +1.7 |
| offset alias | +2.7 | +5.1 | **+4.3 [+2.4, +6.5]** |
| offset array_scalar | +0.9 | +7.3 | +1.6 |
| offset cold_transactions | +1.6 | +2.9 | +2.2 |
| offset round_robin | +2.0 | +5.1 | +2.7 |
| offset scalar_cast | +2.9 | +7.1 | +0.8 |
| offset scalar_precast | +5.9 | +1.8 | +1.9 |
| table cold_transactions | +3.5 | +1.6 | +2.8 |
| table scalar_cast | -2.8 | -1.2 | -2.0 |

The read cases execute none of the changed code (S1 changes only the post-commit observation, and the other change sets are compiled out of or unreachable in Zero builds); the instrumentation-only build, with no change to any production code path, already moves single cases by up to +5.9%, the same spread as S1 and the tip. One case of the tip, offset alias, is above 3% (+4.3%, CI +2.4..+6.5; +4.7% in the first A/B), as layout of the shared `state.rs` codegen unit, not measurable work.

## Files

- `scripts/`: `os-sync.sh` (rsync -rlc / git archive to Selene), `os-build.sh`
  (one release test binary per cell), `os-runs.sh` (profile, sweep, single
  runs), `os-sweep-all.sh`, `os-final.sh`, `os-suite.sh`, `os-suite2.sh`,
  `os-pmem.sh`, `os-ab.sh`, `os-ab4.sh`, `os-attr.sh`; summarisers
  `os-sweep.py`, `os-waits.py`, `os-ab-sum.py`.
- `sweep.json`, `sweep.txt`, `waits-8w.txt`, `attr.txt`, `suite-summary.txt`,
  `pmem-summary.txt`, `ab.txt`, `tla-inplace-version-store.jsonl`,
  `runs.index`, `build-summary`, `binaries.md5`.
- Raw logs stay on Selene: `/mnt/nvme-scratch/shisoft/obj-scaling-20261128/evidence/`.
