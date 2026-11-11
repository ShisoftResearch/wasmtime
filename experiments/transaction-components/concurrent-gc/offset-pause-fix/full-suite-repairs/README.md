# Full-suite repair evidence

Current qualification is **PASSED**: actual final-v3 completed all twelve full
regular `--lib` profiles with zero failures, zero filtered-out tests and unchanged
captured source inputs. Aggregate: **28,291 passing test executions, 253 ignored**
across profiles (not distinct tests). See [final counts](final-v3-profile-counts.csv)
and [final ledger](ledger-final-v3.json). Earlier OPEN/red/interrupted checkpoints
below remain historical evidence, not the current qualification status.

All archived raw logs and failure JSON are byte-preserved in `raw/*.gz`.
[artifacts.json](artifacts.json) records original paths, raw and compressed SHA-256,
byte counts, observed filesystem mtimes, summaries and compiler diagnostics. Gzip
headers use mtime zero. Filesystem mtimes are not execution timestamps. Invoking
Cargo commands and executed-source manifests were not present in these logs and
are explicitly null; they have not been reconstructed from current source.

| Evidence | Passed | Failed | Ignored | Seconds | Meaning |
| --- | ---: | ---: | ---: | ---: | --- |
| Historical TABLE v7 | 2235 | 0 | 23 | 42.52 | Earlier-source receipt only |
| Historical TABLE+MVCC | 2377 | 0 | 24 | 65.76 | Earlier-source receipt only |
| Initial offset+MVCC | 2179 | 268 | 24 | 38.84 | Initial complete red ledger |
| Offset+MVCC v3 | 2426 | 43 | 24 | 37.64 | Later complete red ledger; later edits unqualified |
| TABLE v5 | 2239 | 0 | 23 | 40.58 | New passing source checkpoint; not final freeze |

Each test run reports zero measured and zero filtered-out tests. Ignored tests did
not execute. The registered universes differ (initial 2471, v3 2493); renamed and
newly restored cases prevent interpreting 268 minus 43 as a count of repaired
current-source tests. V3 may show an old exact name passing; that observation is
preserved without promoting it to a current-source "fixed" claim.

## Compile attempts are not test-failure counts

| Attempt | Compiler errors | Native test outcome |
| --- | ---: | --- |
| Offset+MVCC v1 | 7 type/name/method/privacy errors | Suite did not execute |
| Offset+MVCC v2 | 8 private-field initialization errors | Suite did not execute |
| TABLE v4 | 1 cfg-gated path error | Suite did not execute; later TABLE v5 passes |

Parent reports those compile issues repaired in source. V3 establishes that its
own offset binary subsequently built and ran; it does not bind later edits or
prove any current-source test passes. TABLE v5 likewise precedes two pending
semantic runtime fixes and the latest selection-fixture edits. It is a passing
checkpoint, not current final qualification. No v3 source-freeze claim is made:
fixtures changed after its compilation. The preserved compile logs retain exact
diagnostics and are never added to the 268/43 runtime failure totals.

## Every failure has an explicit status

- [v3-ledger.csv](v3-ledger.csv) lists all 43 exact failing names, parent-confirmed
  owner, observed failure kind, repair receipt and verification status.
- [initial-ledger.csv](initial-ledger.csv) retains all 268 initial names, historical
  and current routing, and the exact-name v3 observation. Absence is not a pass.
- [ledger.json](ledger.json) includes evidence indices, failure-body hashes,
  summaries and the same complete inventories. All current-source verification
  fields remain pending; no repair is marked fixed without a later native run.

Sol's six copy/retirement repairs and two selected-source test repairs are source
patch receipts only. Their observed file hashes are not execution source hashes.
Darwin's three retirement-repair and Carver's four paged-fixture repair handoffs
are also owner reports awaiting native verification. Other entries remain routed
without an invented completion status. Production semantic changes require Astra
model GO before implementation; source audit remains separately tracked by Astra.

## Integrity and future updates

From this directory, run `sha256sum -c SHA256SUMS`. To inspect an original log,
use `gzip -dc raw/offset-mvcc-v3.log.gz`; decompressed bytes must match the raw
SHA-256 in `artifacts.json`. Raw evidence is immutable: append a new numbered log,
metadata receipt and ledger checkpoint for the next native run. Keep previous
failures and compile attempts. New passes must identify their actual tested
source/profile scope; never silently backfill an older pass over a later failure.

This evidence capture ran no Cargo, native tests, remote commands or commits and
made no Rust changes.

## Appended offset single-version v6 checkpoint

[ledger-v6.json](ledger-v6.json), [v6-ledger.csv](v6-ledger.csv) and
[artifacts-v6.json](artifacts-v6.json) preserve the complete v6 log and five-name
failure JSON with raw/compressed hashes. The full regular single-version offset
suite reports **2320 passed, 5 failed, 23 ignored, 0 filtered, 37.63 seconds**.
This is a different compile-selected universe from offset+MVCC v3. It does not
reduce the MVCC ledger's 43 failures to five or qualify the modeled MVCC fixes.

All six previously failing Sol copy/retirement tests have exact-name `ok` results
in v6. This is scoped native evidence for that single-version binary, not a
current-source matrix pass. The two selection tests still fail in v6 before their
main assertions: the old raw fixture used application LP stream IDs for native
ObjectData headers. The post-v6 fixture correction uses the actual physical data
stream namespace, a separate LP cursor, and verifies the issued header identity;
its capture sequences remain derived from actual inventory. Native rerun is
pending. Carver reports the paged stale-policy fixture repair; scan-oracle fixture
and the modeled unwind/RAII fix remain pending per parent.

[v3-to-v6-observations.csv](v3-to-v6-observations.csv) preserves all 43 earlier
names and their exact-name single-version observations. Absent/renamed cases are
not counted as passes. Prior raw evidence and the initial ledger remain intact.
Neither v6 nor TABLE v5 is a final frozen-source qualification receipt.

## Appended Reference TABLE v7 checkpoint

[ledger-v7.json](ledger-v7.json), [v7-ledger.csv](v7-ledger.csv) and
[artifacts-v7.json](artifacts-v7.json) retain the full Reference TABLE log and
31-name failure JSON. The **LAST parent summary** reports **2204 passed, 31
failed, 20 ignored, 0 filtered, 32.38 seconds**. Earlier filtered child harness
summaries and their stdout remain raw evidence; they are not the parent totals.
The archive metadata lists every summary with its log line and explicitly selects
the last. Three nested crash-child diagnostic names are preserved separately and
are not added to the 31 failing parent tests.

Parent confirms repair ownership: scheduler 10 Darwin, integration 18 Carver,
and control retention/space/protection 3 Parent. Parent reports source settings
repaired for the feature capabilities; all 31 remain failed in this run and await
native requalification. This profile does not establish MVCC or offset results.

The runner already selected the last summary correctly. The review found its
failure-name union included three child diagnostic names; the corrected parser
uses a count-matching final parent footer. Raw observational test statuses still
retain child output. Full-suite eligibility additionally requires zero filtered
out, so a filtered child success without a parent summary cannot become final GO.
Ten pure-Python runner tests pass, including nested-summary/footer and child-only
success cases. No Cargo was run by this evidence/test lane.

## Appended TABLE+MVCC v8 passing checkpoint

[artifacts-v8.json](artifacts-v8.json) and [ledger-v8.json](ledger-v8.json)
archive the complete native log and its last parent summary: **2391 passed,
0 failed, 25 ignored, 0 filtered, 61.24 seconds**. The eight new unwind unit
tests and the existing strengthened dynamic/typed host-panic integration test
have explicit `ok` lines; [unwind-v8.csv](unwind-v8.csv) preserves all nine names
and their scoped observations.

This supersedes the historical 2377-pass TABLE+MVCC receipt as the latest
passing checkpoint for that profile in this archive, while retaining the old
raw log and metadata. Counts differ because the registered test universe evolved;
no subtraction is used to infer how many failures were repaired.

V8 is **not a final source freeze**. Parent reports offset extern/prune/root-guard
model-backed implementations still in progress. No executed-source manifest
was supplied. Neither this TABLE+MVCC pass nor its panic coverage clears the
older offset+MVCC, single-version offset, Reference or twelve-profile obligations.
All earlier red logs and per-failure ledgers remain preserved.

This append read and compressed existing evidence only. It ran no Cargo, native
tests, remote commands or commits and changed no Rust source.

## Appended offset+MVCC v9 compile and v10 native checkpoints

[artifacts-v9-v10.json](artifacts-v9-v10.json) preserves v9's two E0603 private
import diagnostics separately from native test counts. V9 ran no test suite;
the import repairs allowed the later v10 binary to build and run.

The last v10 parent summary is **2481 passed, 2 failed, 25 ignored, 0 filtered,
38.11 seconds**. [ledger-v10.json](ledger-v10.json) and
[v10-ledger.csv](v10-ledger.csv) preserve both failures and their exact bodies:
Darwin's scan-oracle framing/tail fixture (current parent delegation) and Sol's obsolete-selection fixture.
The selected-latest-missing test now passes, including its hard no-fallback
obligation. The obsolete-selection failure occurs before object reads: a born
append after a valid seal lacks the installed selected append policy. The
post-v10 fixture correction installs the policy from that exact validated seal
and refreshes before appending; missing/corrupt obsolete-body guards and exact
newest-value/frontier assertions remain. Native rerun is pending.

[v10-scoped-passes.csv](v10-scoped-passes.csv) records eight unwind units plus
seven explicit regression passes: host panic, both exact external global roots,
retained-terminal retry, two new native commit-retry cases, and selected-latest
missing-source rejection. These are native passes for the executed v10 binary,
not a final frozen-source or twelve-profile GO.
[v3-to-v10-observations.csv](v3-to-v10-observations.csv) retains all 43 v3 names
and their exact-name v10 observations; absent/renamed names are not converted to
passes. The test universe and sources evolved, and source fixes followed v10's
compilation. All earlier red evidence remains intact.

## Appended offset+MVCC v11 compile attempt

[artifacts-v11.json](artifacts-v11.json) preserves the complete v11 compile log:
one E0308 type mismatch in the new native extern child fixture. No test suite
executed, so the test-failure count is **not applicable**, not one or zero.
Parent reports the public `TransactionExternRef.get` / rooted-value API fixture
correction applied; source/model review GO is unchanged per parent.
[ledger-v11.json](ledger-v11.json) records v12 compiling with no result claimed.
V10 remains the latest archived offset+MVCC native receipt until a later run is
archived. The source freeze remains in force; this append changed evidence/docs
only and ran no Cargo.

## Appended offset+MVCC v12 native checkpoint

[artifacts-v12.json](artifacts-v12.json), [ledger-v12.json](ledger-v12.json) and
[v12-ledger.csv](v12-ledger.csv) preserve the full log and exact seven-failure
JSON. The last parent summary reports **2484 passed, 7 failed, 25 ignored,
0 filtered, 37.69 seconds**. This latest result remains failed; an older run
with fewer failures is not substituted for it.

Both failures from v10 now have actual exact-name `ok` lines: the scan-oracle
ordinary histories and obsolete-selection case. The selected-current-missing
case also passes. No exclusions were introduced. The earlier panic, exact-extern
roots, retained-terminal retry, two new native commit-retry regressions and eight
unwind units retain explicit `ok` results, listed in
[v12-scoped-passes.csv](v12-scoped-passes.csv).

The seven v12 failures are three native CheckedModule setup refusals, three
nullable-result typed-function fixture mismatches and one old raw bridge-history
fixture rejected by canonical MVCC SelectedExtern identity. Parent confirms
ownership: native three Carver tests/Boyle predicate, old history Parent, portable
two Kepler, staged one Boyle. Parent reports all source corrections applied,
including the small nullable exact-extern admission predicate under Astra9 and
two registered static no-I/O rejection tests. These are source/model reports,
not native passes: v12 did not reach the intended assertions behind those gates.
V13 is compiling per parent, with no result claimed here.

All prior logs and per-failure ledgers remain intact. The source remains frozen;
this append changed only docs/evidence and ran no Cargo. Final current-source
qualification still requires the complete twelve-profile native matrix and its
source fingerprint.

## Appended full green offset+MVCC v13 checkpoint

[artifacts-v13.json](artifacts-v13.json) and [ledger-v13.json](ledger-v13.json)
retain the complete native v13 log. Its last parent summary reports **2493
passed, 0 failed, 25 ignored, 0 filtered, 37.33 seconds**. Every one of v12's seven
failing tests now has an exact-name `ok` receipt in
[v12-to-v13-native-passes.csv](v12-to-v13-native-passes.csv). Earlier red logs,
compile errors and their contemporaneous ledgers are preserved.

[v13-new-native-cases.csv](v13-new-native-cases.csv) lists all 20 passing cases in
the new native modules: native extern roots/static no-I/O refusals (5), portable
extern identity (2), staged extern lifecycle/foreign Store/prune coverage (3),
commit retry (2), and unwind cleanup (8). Exact prior regression passes are also
retained in [v13-scoped-passes.csv](v13-scoped-passes.csv). These observations come
from actual native test lines, not a source-audit GO or inferred feature flag.

Before the final matrix, the runner input manifest was expanded to hash all
git-visible `.py` and `.jsonl` assets under `tests/transaction_gc_scan_oracle`,
including both compiled-in JSONL sets and imported Python reference/generation/
comparison/test dependencies. Initial and per-profile before/after hashes use
the same expanded function. Thirteen runner Python tests pass, including a real
scoped-fixture mutation that invalidates an otherwise green fake subprocess.
Rust and oracle fixtures were not edited by this runner change.

The final full twelve-profile matrix is now running under
`/home/shisoft/.cache/wasmtime-gc-full-suite-20261111-final-v1`, with its parent
input freeze already captured. **No final matrix result is claimed here.** V13
is a passing offset+MVCC checkpoint; final qualification still requires actual
matrix completion and an unchanged fingerprint across all twelve runs. All
Rust/Cargo/oracle Python/JSONL/runner files remain frozen. This append modified
only docs/evidence and ran no Cargo or tests.

## Stopped final-matrix v1/v2 diagnostics

[artifacts-full12-v1-v2.json](artifacts-full12-v1-v2.json) archives every top-level
report/operator receipt/input manifest, every native log, both progress logs, and
five moving perf/gdb files including binary `perf.data`. Temporary mapped test
stores are excluded. Raw/compressed hashes preserve all evidence.

V1 was deliberately SIGINT-interrupted for ext4/NVMe harness placement: code130,
no completed summary, no observed FAILED test lines, source unchanged. It is an
interruption non-pass, not a fabricated assertion failure.

V2 completed eight full no-filter profiles: **two passed, six failed**, with ten
actual completed-profile assertion-failure observations. The complete results
and names remain in [full12-v2-completed-profiles.csv](full12-v2-completed-profiles.csv)
and [full12-v2-completed-failures.csv](full12-v2-completed-failures.csv).
Parent then deliberately stopped the verified runner PGID because the 8200-root
moving test exceeded twenty minutes with repeated Catalog rebuilding.
`moving-reference` has code130, **counts null**, source unchanged, and no final
libtest summary. Its eight direct FAILED lines are retained independently in
[full12-v2-moving-failed-observations.csv](full12-v2-moving-failed-observations.csv);
partial ok/ignored observations are not promoted to final counts. The interrupt
itself is a typed performance diagnostic, not a made-up timeout test assertion.
Three remaining profiles were not executed. The v2 raw runner `failed` status is
preserved alongside this interpretation; no report is rewritten to green.

The recorded before/after source manifests match their initial manifests for
all attempted profiles; v1 and v2 initial manifest hashes also match. A subsequent
read-only process observation confirms no remaining process in PGID52551.
Astra model-first repair and a fresh full twelve-profile no-filter run are
required. No signals, Cargo, native tests, or runner/source edits were performed
by this archival lane. Earlier red/green checkpoints remain immutable evidence.

## Final repair-batch source readiness before full12 v3

[final-batch-source-ready.json](final-batch-source-ready.json) records all four
source-ready lanes and independently rechecks their 11 applied file hashes.
The three model reports match all 30 expected outcomes (Catalog13, adapter10,
epoch7); all 30 compressed TLC log hashes verify. Parent's Python-only receipts
are 37 GC-comparison +13 qualifier +35 scan-oracle =85 passing checks, separate
from native qualification. Qualifier tools remain unchanged.

The unchanged 8200-root moving case retains complete-mark/cold-reopen/value
oracles. No timed assertion is introduced. A completed moving-first profile
provides a conservative case-duration upper bound; isolated repeated diagnostics
can use existing libtest `--report-time` without `--ensure-time` to report a
maximum observed duration separately from all12 no-filter qualification. No
latency or speedup is inferred before the actual parent native receipts.
Full12 v3 is parent-owned at `/tmp/wasmtime-gc-full-suite-20261111-final-v3`.
Global source freeze is in force; this readiness observation is not a native
pass or the final whole-workspace fingerprint.

The consolidated Astra applied-batch receipt adds the parent's libcall dispatch
file: all 12 recorded source hashes and the three model receipt hashes were
independently rechecked. The first completed v3 moving profile now has an actual
[receipt](final-v3-moving-first-receipt.json): **2369 passed, 0 failed, 24 ignored,
0 filtered; native suite54.91 seconds**. The unchanged 8200-root case has an
explicit `ok` line, so its duration is bounded by that suite interval. Runner
wall time also includes build/setup and is recorded separately. No isolated GC
pause, benchmark speedup or all12 pass is inferred. Parent requests no timed
repeat; actual GC performance measurements remain for the Optane campaign.

## Final full12 v3 native receipt — archive complete

[artifacts-full12-final-v3.json](artifacts-full12-final-v3.json) binds the original
report, all12 raw logs, initial manifest and all24 before/after manifests.
Every log hash and last parent summary matches its passing profile record;
every before/after manifest equals the initial 2723-entry captured input set.
The source manifest SHA-256 is
`f9ff5740745922c62db63083d4ef8e443568caf453488d34050ae08f70321ec8`.
All18 earlier v2 completed/partial FAILED observations have final profile/name
reconciliation in [v2-to-final-v3-native-passes.csv](v2-to-final-v3-native-passes.csv).
The complete initial268 and v3-43 named inventories remain in the historical
reconciliation CSV; renamed/absent legacy names are not invented individual passes.

The raw report still records its original HEAD
`704bf5a25d992577d5014398acbc0ed7c75d5bd8`. Parent subsequently committed runtime
and oracle sources as `a7abf96d2e` and independently verified the same tested file
hashes. The raw report is not rewritten. This native receipt covers its captured
Wasmtime/Rust/Cargo/scoped-oracle inputs, not every external dependency source;
parent's entire Git-visible packaging freeze supplies the broader archive scope.
Optane/DAX performance and durability claims remain separate. All original red
and interrupted runs remain preserved. This archival lane ran no Cargo/tests,
made no source/qualifier edits, and created no commits.
