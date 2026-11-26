# Final pre-freeze matrix (2026-11-23)

The last correctness and performance matrix before the code freeze. It
measured; it changed no source. Main line
`research/interface-consolidation-2026-11-19` at **`d614aabf48`** (tip). This
note is the only commit, on `docs/final-matrix-2026-11-23`.

Trees (each a `git archive` of the named commit):

| label | commit | role |
| --- | --- | --- |
| `tip` | `d614aabf48` | the main line under test |
| `aa` | byte copy of the tip binaries | A/A control |
| `fix` | `04c781b49d` | main line right after the Zero CC-overhead fix |
| `base` | `96a1ab92dd` | the 2026-11-14 baseline (branch `transaction`) |
| `prev` | `849a559332` | the main-line point before tip (failure triage only) |

Toolchain: rustc 1.100.0 (`0ef1bc386`, 2026-11-09) everywhere. The tip
selects it through `rust-toolchain.toml`; the Genoa scripts also set
`RUSTUP_TOOLCHAIN=1.100`, which `base` (no pin) needs. `CARGO_INCREMENTAL=0`.

## Summary

- **Correctness: everything expected passes, with identical counts.** The
  Genoa lib suites, check rows, test lists and integration builds match the
  earlier rounds. The Selene PMEM, CXL, root-integration and Kotlin rows also
  match. There were 0 skips and no flakes.
- **Two failures, both in rows no earlier round ran, both pre-existing
  (they need a decision).** Neither is a regression of the recent merges: both
  fail the same way on `prev` and on `fix`.
  1. In the `crates/wasmtime` integration target `transaction_offset_refs`,
     the test `native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery`
     fails under offset + Redo + MVCC and offset + Undo + MVCC. It is
     deterministic: 20/20 on tip and 20/20 on `prev`.
  2. In the CC benchmark (record only), the cell wait-die / file-backed /
     hot-key / 16 workers hits the cell watchdog on Selene with no worker
     making progress. That is 20/20 on tip, `prev` and `fix`. On Genoa it
     passes, but it commits 16–20 operations in 27k–42k attempts, against
     ~300 in ~350 on `base`, before textbook wait-die.

  Details under "Failure 1" and "Failure 2".
- **Static checks** pass: gate count 1279, interface reference
  `documented=100%`. The fmt and clippy numbers are reported only.
- **Performance: one CUMULATIVE DRIFT.** In the Zero A/B, tip vs `fix` is
  worse than +3% with the CI lower bound above 0 in one case:
  `offset cold_transactions` +4.0% [+3.6, +4.5]. Two independent full runs
  agree (+4.0%, +4.0%). `offset scalar_cast` crossed +3% in the first run
  (+3.4%) but not in the second (+2.3%); pooled it is +2.6% [+1.8, +3.4].
  Every other case is within +3% of `fix`, and several are faster. The
  multi-worker commit scaling of tip and `fix` is the same within noise. No
  fix was attempted.

## A. Correctness, Genoa

Genoa (192 cores, no PMEM), work dir
`~/.cache/wasmtime-final-matrix-20261123`. The rows are the scripts of the
DAX-flush and global-read rounds, renamed `fm-*`. Expected counts come from
the latest earlier run of the same row: the DAX round final `20ab4a7430` for
the lib suites (the same code as tip, which only adds docs and
interface-reference scripts), and the global-read round final `cde2a9326c`
for the rest. Since then, the only test change is the DAX regression test,
which adds one lib test.

### 17 lib suites (`cargo test -p wasmtime --lib`)

Every scheme, visibility, addressing, GC and CC combination of the earlier
rounds. All rc=0 with 0 failed. Every row equals the DAX final exactly
(passed / ignored):

| row | passed / ignored |
| --- | --- |
| none (Zero, table, single-version, lock-based) | 2479 / 23 |
| mvcc | 2628 / 24 |
| offset | 2723 / 23 |
| offset + mvcc | 2899 / 24 |
| undo | 2475 / 61 |
| redo | 2477 / 61 |
| offset + undo + mvcc | 2931 / 60 |
| offset + redo + mvcc | 2930 / 60 |
| gcmoving | 2759 / 25 |
| gcmoving + redo + mvcc | 2967 / 63 |
| parallel + undo + mvcc | 2655 / 61 |
| nowait-abort + mvcc | 2602 / 24 |
| strict-2pl | 2443 / 23 |
| wound-wait + mvcc | 2609 / 24 |
| wait-die | 2455 / 23 |
| optimistic-validation + offset + undo | 2705 / 62 |
| timestamp-ordering + mvcc + offset + redo | 2903 / 60 |

The known load-dependent flake
(`stress_current_readers_against_redo_writers_with_aborts`) did not trip.

### Check rows, test lists, CC integration grid

- **18 check rows** (`cargo check --lib --tests`: 12 scheme/visibility/addressing
  rows and 6 CC rows): all rc=0 with 0 errors. The warnings (69..87 per row)
  are byte-identical to the global-read final, line numbers erased.
- **66 test lists** (`--list` of 60 lib builds and the 6 root integration
  rows): all rc=0. Each of the 60 lib lists is the global-read list plus
  exactly one test, `dax_flush_failure_keeps_unflushed_lines_dirty`, with
  nothing removed. The 6 root lists are identical (107/107/119/119/122/122).
- **CC policy grid, 14 integration builds** (7 CCs × {single-version, MVCC};
  the four `crates/wasmtime` `transaction_*` targets): all rc=0. They are
  identical to the global-read final: 38 passed (nowait-abort 39) and 41 with
  MVCC (nowait-abort 42), 1 ignored each.

### Module selection and the 14 CC profiles

`scripts/transaction-component-modules-check.py --jobs 32` (`git rev-parse
HEAD` answered by a stand-in, since the tree is an archive). This runs
`default-full`, `mvcc-full`, then for each of the 7 CCs × {single, MVCC}:
the build, the depinfo module checks (exactly the selected CC, visibility
and GC-admission files compiled in), the `runtime::transaction::` tests, and
the two rejected selections.

**Passes**: `matched=True`, 14/14 profiles, 48 PASS and 0 FAIL, inputs and
`Cargo.lock` unchanged. `default-full` 2479 / 23 and `mvcc-full` 2628 / 24
equal the `none` and `mvcc` lib suites. The `runtime::transaction::` tests
per profile (passed / ignored; 0 failed):

| CC | single-version | MVCC |
| --- | --- | --- |
| lockbased | 1435 / 17 | 1581 / 18 |
| no-wait | 1409 / 17 | 1555 / 18 |
| optimistic | 1407 / 17 | 1559 / 18 |
| strict-2pl | 1399 / 17 | 1550 / 18 |
| timestamp | 1405 / 17 | 1551 / 18 |
| wait-die | 1411 / 17 | 1559 / 18 |
| wound-wait | 1414 / 17 | 1562 / 18 |

Each passed + ignored equals that build's `runtime::transaction::` entries in
the test lists. For example, lock-based single-version has 1435 + 17 = 1452
listed. The last run of this script (2026-11-20, `501b2c2a55`) had 14 fewer
tests in each profile and failed wait-die-mvcc and wound-wait-mvcc; both now
pass.

### Compile policy (supported and rejected)

- `scripts/transaction-compile-policy-check.py --run`: default, default-mvcc,
  offset and offset-mvcc all rc=0. Sources and `Cargo.lock` were unchanged
  across the checks.
- Rejected, from the module check: no CC (`transaction requires one
  transaction concurrency-control feature`) and two CCs (`select exactly one
  ...`).
- Rejected, Undo + Redo: `cargo check --features
  transaction-logging-undo,transaction-logging-redo` fails in the build
  script (rc=101) with `select at most one primary logging scheme`, as
  intended.

### Offset-build integration tests (`crates/wasmtime/tests`)

The four `crates/wasmtime` integration targets (`transaction_persistence`,
`_conflict_generator`, `_exception_payload_cost`, `_offset_refs`).
`transaction_offset_refs` compiles only with `transaction-address-offset`.
The rows are the 8 of the 2026-11-20 final matrix, plus offset + undo,
offset + redo + mvcc and gcmoving + undo:

| row | passed / failed / ignored | 2026-11-20 |
| --- | --- | --- |
| zero, undo, redo | 38 / 0 / 1 each | 38 |
| mvcc, undo-mvcc, redo-mvcc | 41 / 0 / 1 each | 41 |
| offset | 40 / 0 / 1 | 40 |
| offset-mvcc | 43 / 0 / 1 | 43 |
| offset-undo | 40 / 0 / 1 | (new) |
| gcmoving-undo | 40 / 0 / 1 | (new) |
| **offset-redo-mvcc** | **42 / 1 / 1** | (new) |
| offset-undo-mvcc (triage run) | **42 / 1 / 1** | (new) |

### cc-bench runner tests

`python3 -m unittest discover -s scripts/tests -p
'test_transaction_cc_bench*.py'`: 30 tests, OK. The first invocation (with
`-t .`) could not import `scripts/tests`, which is not a package. That was a
harness error, kept as `ccbench/unittest-wrong-invocation.log`.

## B. Correctness, Selene

Selene (Optane PMEM + CXL), work dir
`/mnt/nvme-scratch/shisoft/final-matrix`. Tree: `git archive d614aabf48`
without `docs/shisoft`, as in the earlier rounds. An `rsync -rlcn` check
against the Genoa export found 0 differences. Toolchain from
`rust-toolchain.toml` (`RUSTUP_TOOLCHAIN` unset), Gradle required
(`PATH=$HOME/.cache/twasm-bin:$PATH TRANSACTION_KOTLIN_REQUIRE_GRADLE=1`).
Every row: rc=0, 0 failed, 0 skips.

| row | expected | actual (passed / ignored) |
| --- | --- | --- |
| PMEM Zero / Undo / Redo (real fsdax) | 7 / 7 / 7 | 7 / 7 / 7 |
| CXL | 20 (1 ignored) | 20 / 1 |
| root rows, lock-based: zero, undo, mvcc, offset-mvcc, offset-redo-mvcc, gcmoving-undo | 101/101/101/115/115/112 | 101/101/101/115/115/112 (6/6/6/7/7/7 ignored) |
| the same 6 rows, optimistic validation | 101/101/101/115/115/112 | same |
| the same 6 rows, timestamp ordering | 101/101/101/115/115/112 | same |
| extra lock-based root rows of the 2026-11-20 matrix: offset, redo, undo-mvcc, redo-mvcc | 112/101/101/101 | 112/101/101/101 |
| `wasmtime-transaction-tools` | 151 | 151 / 0 |
| `tools/transactional-kotlin` | 126 (3 ignored) | 126 / 3 |

The root rows ran through `scripts/transaction-root-integration-rows.py
--cc <policy> --rows zero undo mvcc offset-mvcc offset-redo-mvcc
gcmoving-undo`. Each of the 18 rows runs 18 binaries, among them Kotlin
toolset, collections and apps, which ran with Gradle (0 skips). There were 0
Gradle daemons after the correctness run and 0 before the A/B.

## C. Static

- **Gate count**: `grep -rcE 'feature *= *"transaction-' crates --include='*.rs'`
  = **1279** (expected 1279).
- **rustfmt** (report only): `cargo fmt --all --check` gives 679 hunks in
  155 files. Of these, 644 hunks in 139 files are transaction or `tmemory`
  paths. The largest are `in_place_mvcc_tests.rs` 44, `home_versions.rs` 39,
  `block_region.rs` 27 and `state.rs` 22. The rust-1.100 round counted 680
  hunks at `c7e276becc`.
- **clippy** (report only, `cargo clippy -p wasmtime --lib`): default
  `wasmtime` (lib) 222 warnings (35 duplicates); offset + MVCC 209 (35
  duplicates). After line numbers are erased, 114 and 108 distinct warnings
  remain, of which 87 and 88 are in transaction or `tmemory` files. The
  largest kinds are `allow` attributes without a reason, possibly truncating
  casts, unused imports and useless conversions.
- **Interface reference**: `bash scripts/interface-reference/build.sh`
  (output in the Genoa evidence `iref/`, not in the repository): `ok
  traits=72 methods=374 members=466 documented=100%`; 13 graphs, 168 nodes,
  141 edges, 0 label collisions.

## D. Performance (Selene)

The A/B binaries were built on Genoa in ONE path (`zt`, `rsync -rlc --delete`
of each tree), release CGU 16 as shipped: the offset-read-cost harness in
three Zero configs, offset, table and mvcc (= offset + MVCC). They were copied
unchanged. The md5s match on both machines:

| tree | offset | table | mvcc |
| --- | --- | --- | --- |
| tip (= aa) | `197d7177…` | `3ed75768…` | `24d724a0…` |
| fix | `6db2e547…` | `e7cdfb58…` | `1e3ac3b7…` |
| base | `628ea70c…` | `147de094…` | `d6473551…` |

Protocol: the zero-cc / DAX harness (`fm-ab*.sh`), CPU 14 pinned, Optane
fsdax data dir, tree order rotated per round, and an idle check (no harness
running, 1-min load < 0.5) before every batch. Full means cold 3 × 20 rounds
plus warm 3 × 6 rounds, pooled; the 14 Zero cases (`own_write` is left out:
it fails on `base`). The run started after all Selene correctness rows had
finished and Gradle had stopped. `fm-tipvs.py` gives tip relative to each
reference, (median tip / median ref − 1), with a bootstrap 95% CI of the
median ratio. Positive means tip is slower.

### 1. Zero A/B: tip vs fix and tip vs base

Two independent full runs (`ab-final`, `ab-final2`), pooled (n = 120 cold,
36 warm per tree):

| case | tip ns/call | A/A | tip vs fix | tip vs base |
| --- | ---: | --- | --- | --- |
| mvcc alias | 1234607 | −0.0 | −0.6 [−1.8, +0.8] | −0.8 [−1.8, −0.2] |
| mvcc array_scalar | 527038 | −1.6 | −0.6 [−2.4, +2.8] | +0.0 [−1.8, +3.2] |
| mvcc cold_transactions | 5450 | +0.4 | −0.1 [−0.8, +0.3] | +4.6 [+3.9, +5.1] |
| mvcc round_robin | 913061 | +1.1 | −3.8 [−4.6, −0.5] | −1.5 [−2.2, +1.5] |
| mvcc scalar_cast | 487283 | +1.1 | −0.6 [−3.7, +0.8] | −0.3 [−2.9, +1.2] |
| mvcc scalar_precast | 83646 | −0.3 | −0.3 [−1.1, +0.3] | +4.7 [+3.8, +5.4] |
| offset alias | 1915069 | −0.1 | +1.7 [+1.0, +2.3] | −2.7 [−3.2, −2.1] |
| offset array_scalar | 782541 | +0.1 | +1.8 [+1.2, +2.5] | −0.3 [−1.2, +1.0] |
| **offset cold_transactions** | 6804 | +0.1 | **+4.0 [+3.6, +4.5]** | +8.5 [+8.2, +9.0] |
| offset round_robin | 1411638 | −0.1 | +2.4 [+1.6, +2.8] | −4.7 [−5.5, −4.2] |
| offset scalar_cast | 771537 | +0.1 | +2.6 [+1.8, +3.4] | +10.3 [+9.4, +11.2] |
| offset scalar_precast | 76197 | +0.2 | −4.3 [−4.9, −3.6] | +0.7 [−0.3, +1.4] |
| table cold_transactions | 4513 | −0.1 | −1.9 [−2.4, −1.6] | +9.6 [+9.1, +10.1] |
| table scalar_cast | 994716 | +1.1 | −1.2 [−2.0, +0.1] | +3.8 [+2.9, +4.8] |

The A/A control (the `aa` copy vs tip) is within ±1.6% in every case.

Each run separately (tip vs fix):

| case | run 1 | run 2 |
| --- | --- | --- |
| offset cold_transactions | +4.0 [+3.5, +4.8] DRIFT | +4.0 [+3.5, +4.5] DRIFT |
| offset scalar_cast | +3.4 [+1.8, +3.8] DRIFT | +2.3 [+0.7, +3.1] |
| offset round_robin | +2.7 [+1.7, +3.6] | +1.9 [+1.4, +2.6] |
| offset array_scalar | +1.5 [+0.4, +2.1] | +2.6 [+1.4, +3.6] |
| worst other case | mvcc array_scalar +2.4 | offset alias +1.9 |

**CUMULATIVE DRIFT: `offset cold_transactions`, tip vs fix +4.0%**, in both
runs. Every merge since `fix` passed its own A/B within 3%, but the small
steps add up on this case. Two of them were measured as positive in earlier
evidence: the reference-word round final +1.9% (`ref-word/evidence/ab-final`)
and the DAX round final +2.6% (codegen-unit repartitioning,
`dax-flush/evidence/ab-fin`). `offset scalar_cast` is at the threshold:
+2.6% pooled, and one of two runs crossed it. The single-version offset
mutator and read paths are 1.7–2.6% slower than `fix`. The table and MVCC
cases are at or below `fix`, and `offset scalar_precast` is 4.3% faster. Not
attributed further, and no fix was attempted.

Tip vs `base` (the 2026-11-14 baseline; the gap includes the features added
since): cold transactions +8.5% offset, +9.6% table, +4.6% MVCC; offset
`scalar_cast` +10.3%. That is inside the +8–14% that the attribution round
measured before the CC fix. The other warm cases are within +5%, and offset
alias and round_robin are 2.7% and 4.7% faster.

### 2. Multi-worker commit scaling (tip vs fix)

`fm-scale.sh`: `optane_pmem_multi_worker_commit_profile`, 4000 commits per
worker, disjoint granules, release test build with
`transaction-storage-optane` (built on Genoa in one path, md5 `st-tip`
`279b65df…`, `st-fix` `0b76211f…`), `numactl` node 0, Optane fsdax, 5 reps,
tree order rotated, idle check before each rep. Median (min..max) of the
mean commit time:

| workers | tip | fix |
| --- | --- | --- |
| 1 | 28.1 µs (27.6..28.1) | 27.7 µs (27.7..28.1) |
| 2 | 31.4 µs (31.0..31.8) | 31.1 µs (30.7..31.2) |
| 4 | 36.2 µs (35.7..37.6) | 36.0 µs (34.8..37.5) |
| 8 | 46.7 µs (44.0..52.9) | 45.9 µs (42.8..50.6) |

Same within noise; 8 workers is bimodal in both trees, as in the zero-cc
round (base 51.9, c2 47.1, c1f 50.0 µs there).

### 3. CC benchmark (record only)

Superseded rows: the wait-die, wound-wait, mvcc-wait-die and mvcc-wound-wait rows below were measured with benchmark restarts that took fresh timestamps (not the textbook schemes), and wait-die livelocked; the rows of record are in `2026-11-25-final-matrix.md` (CC benchmark). The numbers here are unchanged.

`scripts/transaction-cc-bench.py` on tip, quick profile (100 ms warmup,
500 ms measurement, one repetition), 14 builds × {vmemory, file-backed} ×
{read-only, disjoint-writes, hot-key, write-skew} × {1, 2, 4, 8, 16}
workers, run after the A/Bs. The first run stopped at wait-die (see
"Failure 2"). The policies it did not reach (wound-wait and the seven
`mvcc-*`) ran in a second invocation: 40/40 cells each, 0 failures. That
invocation exits 1 only because its reporter wants each MVCC policy's
single-version baseline in the same run. In total, 14 policies give 554
cells and one failure. The committed operations per second of every cell
are in the Selene `ccbench/summary.txt`. These are single 500 ms
measurements, for the record only. A few rows:

| policy | vmemory disjoint w=1 / w=16 | vmemory hot-key w=1 / w=16 | file-backed hot-key w=1 / w=8 / w=16 |
| --- | --- | --- | --- |
| lockbased | 303377 / 55469 | 268558 / 500 | 2046 / 859 / 332 |
| optimistic | 202782 / 55495 | 271536 / 2819 | 2077 / 1298 / 730 |
| timestamp | 190991 / 63047 | 186359 / 2462 | 2044 / 1405 / 768 |
| wait-die | 270079 / 54273 | 161006 / 165 | 2074 / **60** / **hang** |
| wound-wait | 185499 / 56659 | 160923 / 865 | 2078 / 723 / 257 |
| mvcc-optimistic | 201894 / 50282 | 132879 / 6843 | 2060 / 1428 / 1054 |
| mvcc-wait-die | 203103 / 46839 | 203821 / 779 | 1787 / 541 / 245 |

## Failure 1: offset in-place homes under MVCC (`transaction_offset_refs`)

`native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery`
(`crates/wasmtime/tests/transaction_offset_refs.rs:317`) fails under offset
+ Redo + MVCC and under offset + Undo + MVCC:

```
assertion `left != right` failed
  left: 2097182
 right: 2097182
```

The test's MVCC arm asserts that, after an update, the root read returns a
different raw word than before (`assert_ne!(updated_raw, first_raw)`): "each
read names the newest committed record of the chain". That holds for Zero
(forward-chain publication appends a fresh record), and offset + MVCC (Zero)
passes. Undo and Redo on offsets overwrite the object's home in place
(in-place offset design, D1). The same test's logging arm already expects
this ("the in-place home was overwritten"). So under MVCC with Undo or Redo
the newest committed record has the same address, and the assertion cannot
hold. It looks like a test expectation that predates the in-place schemes'
MVCC rows. The assertion dates from `2f55c8040d` and the in-place arm from
`f7272f9c00`, both 2026-11-20. It was not investigated further (measure-only).

- **Deterministic**: 20/20 failures in isolation on tip and 20/20 on `prev`
  (`849a559332`).
- **Pre-existing**: it fails on `fix` (`04c781b49d`, same test file) under
  both in-place schemes.
- **Never run before**: the earlier matrices ran this target under Zero,
  Undo, Redo (table) and offset (Zero), single-version and MVCC, but never
  offset + Undo/Redo + MVCC. The lib suites do run
  offset + Undo/Redo + MVCC, and they pass.
- Repro (any tree with `../wasm-tools-transaction`):

  ```
  cargo test -p wasmtime \
    --features transaction-address-offset,transaction-logging-redo,transaction-mvcc \
    --test transaction_offset_refs -- --exact \
    native_wasm_cyclic_direct_graph_survives_updates_and_cold_recovery
  ```

## Failure 2: wait-die starves on the file-backed hot key (CC benchmark)

In the first CC-benchmark run on tip, wait-die (single-version, Zero) failed
at file-backed / hot-key / 16 workers:

```
cell watchdog timed out; unfinished workers: worker-0, ..., worker-15;
last progress: worker-0=0, ..., worker-15=0
```

The same row of that run degrades steadily before the hang: 2074, 1971 and
1530 committed ops/s at 1, 2 and 4 workers, then 60 at 8 workers (34 commits
in 10,972 attempts, all other attempts conflict aborts), then the hang at
16. The vmemory hot-key cell at 16 workers does finish, at 165 ops/s. Every
other policy, including wound-wait and mvcc-wait-die, completes all 40
cells.

- **Deterministic on Selene**: the one cell alone, 20 runs per tree, idle
  check before each: tip 0/20 (20 watchdog), `prev` 0/20, `fix` 0/20.
- **Host-dependent**: on Genoa (192 cores, no PMEM; the file-backed backend is
  a plain file there too), tip passes 3/3. It still commits only 16–20
  operations in 27,000–42,000 attempts.
- **Behaviour change since `base`**: the same cell on `base` (`96a1ab92dd`,
  before textbook wait-die, 2026-11-18) passes 5/5 with 300–306 commits in
  304–421 attempts.

So textbook wait-die on a single hot key with slow (file-backed) commits
aborts almost every attempt at 8+ workers, and on Selene no worker gets
through at 16. The textbook design note (2026-11-18) says restarts keep their
timestamp, which should guarantee eventual progress for the oldest
transaction; the observation does not match that. No stacks were taken:
Selene has no gdb, and on Genoa, where the cell does not hang, the attach
script attached to its own shell. Not investigated further (measure-only).
Repro (Selene, tree root, git stand-in or a checkout):

```
python3 scripts/transaction-cc-bench.py --policies wait-die \
  --backends file-backed --workloads hot-key --workers 16 \
  --output-dir target/transaction-bench/ccwd
```

## Harness notes (not product failures)

- The Selene tree copy first carried `docs/shisoft`, which is several hundred
  MB of evidence over a slow link. It was stopped and redone without it
  (`rsync -rlc`, verified).
- The CC benchmark records `git rev-parse HEAD` and `git status` as
  provenance, and the trees are archives. It ran with a git stand-in that
  answers the commit and reports ` D docs/shisoft`, the one real difference.
  So the run is recorded as dirty with `changed_paths = [docs/shisoft]`. The
  two attempts without it are kept (`run-nogit.log`, `run-nostatus.log`).
- No flakes were seen. Each row ran once, except the reruns of the two
  deterministic failures.

## Evidence

- Genoa `~/.cache/wasmtime-final-matrix-20261123/evidence`: README.txt,
  TREES, `scripts/` (`fm-*`), `suites-final/`, `chk-final/`, `lists-final/`,
  `int-final/`, `verdict/summary` (comparison with the DAX and global-read
  finals), `modules/` + `modules.out`, `policy/`, `reject-undo-redo.log`,
  `crate/`, `rerun-orm/` (failure 1 triage), `ccwd-genoa/` (failure 2 on
  Genoa and `base`), `ccbench/` (runner tests),
  `static/` (gates, fmt, clippy), `iref/` (the interface reference page and
  `src.json`), `zero/` and `scale/` (build logs, `binaries.md5`), disk.log.
- Selene `/mnt/nvme-scratch/shisoft/final-matrix/evidence`: README.txt,
  COMMIT, TREE.txt, `scripts/`, `out/` (PMEM, CXL, root rows per policy,
  extra rows, tools), `ab-final/` and `ab-final2/` (`matrix.txt` vs tip,
  `tipvs.txt`, `tipvs-pooled.txt`, idle.log), `ab-md5.txt`, `st-md5.txt`,
  `scale-final/`, `ccbench/` (`summary.txt`: all 554 cells), `ccwd/`
  (failure 2 reruns per tree), disk.log.

Peak disk: Genoa 26G (5-minute samples, cap 150G). Selene 110G sampled,
with the lock-based root-row target alone at 119G (cap 300G).
