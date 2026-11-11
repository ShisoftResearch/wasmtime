# Benchmark source review

Current follow-up verdict: source GO for rebuilt-binary smoke qualification and
calibration. All four initial findings are resolved in the inspected driver.
Sections1-4 preserve the initial findings and their rationale; they are not
outstanding defects. The follow-up below records the actual fixes and source
hashes. No driver/native edits, builds, Cargo runs or benchmark executions by
this reviewer. This review covers source semantics, not remote execution or
hardware qualification.

## 1. High: open-returning calls disappear from unavailable windows

`src/main.rs:396-408` initializes window_start for the first call or a call whose
REPORT is closed. After an open return closes the window, a later API call that
also returns open starts no window. It still blocks the sole Store for its full
duration. That call disappears from application_unavailable_windows count,
total and potentially max. Reference's single call is counted, whereas many
Retained/Parallel calls are omitted, biasing the comparison.

Concrete counterexample: an initial open-returning call takes5ms, a second
open-returning call takes20ms, then a closed7ms call is followed by an open3ms
call. Current code reports only the first5ms and last roughly10ms window, omitting
the20ms call. Its max unavailable window can be BELOW max_public_call_ns, which
cannot be true under the stated sole-Store availability definition.

Minimal fix: execute `window_start.get_or_insert(started)` at EVERY API call
start (or against that captured start immediately after return). When the report
allows transactions, close at finished and record; otherwise retain the start
through subsequent calls. Keep gaps inside the window only while admission is
closed. Remove the first-call/closed-return-only initialization special case.
A useful consistency assertion is unavailable.max_ns >= max_public_call_ns and
unavailable.total_ns >= api_time_sum_ns; when every call returns open, count must
be calls and total must be summed API durations. No artificial timing or hold is
needed. max_public_call_ns itself already covers all calls and is unaffected.

## 2. Medium: distinct oracle does not validate indexed identities/edges

`src/main.rs:159-179,193-228` checks only scalar sums, cycle count/closure and
number of root aliases. For distinct graphs with N>=3, swapping array[1] and
array[2] leaves ALL current Check fields unchanged. The independent cycle walk
is untouched. A collector/addressing defect that permutes those entries can
therefore pass before/after/reopen checks despite changing the graph.

Minimal robust fix in the outside-timing check function: require array[0]==root;
for every i>0 require value(array[i])==i and next(array[i])==array[i-1]; require
root.next==array[N-1]. Retain the root scalar, count and cycle assertions. These
checks validate the expected identity relationship, not just a checksum. A
narrower indexed scalar test catches the permutation but leaves more topology
errors undetected. Alias shape's all-root aliases plus its two-node cycle are
already checked meaningfully. No change to the timed seed/mutation workload is
required.

## 3. Reporting: source-preparation counters have unequal coverage

`src/main.rs:317-318` exports source_preparation_bytes/work as numeric values for
all collectors. Current `state/retained_graph.rs` and `state/reference.rs` charge
those reports; `state/parallel_snapshot.rs` does not export the corresponding
worker preparation totals. A zero Parallel value is therefore not evidence of
zero source validation or zero reads. The generic counter_scope string does not
state that per-collector instrumentation gap.

Minimal driver/report fix: mark unsupported coverage as null/unavailable or emit
an explicit coverage flag, and state that these native preparation counters are
not an equivalent all-collector read-work metric. No native instrumentation change
is required for this bounded benchmark review. Wall/API metrics remain useful.

## 4. Low: effective requested commits mislabeled in quiescent rows

`src/main.rs:373-377` correctly sets wanted=0 for quiescent trials, but JSON at
line464 reports requested_commits=args.commits (default64), alongside performed0.
The mode disambiguates it, but downstream throughput code could treat a
quiescent row as64 requested application commits.

Use requested_commits=wanted and preserve the command-line value separately as
commits_argument/configured_commits if desired. The actual mutating loop already
performs the fixed count, interleaved when admitted and caught up after GC.

## Reviewed fairness/accounting that is consistent

All collector choices use the same module, initial seed, eight root rewrites/
garbage allocations, clearing of the garbage root and pre-GC graph verification.
Within each shape and mode the logical initial graph and requested mutation
count match. Alias and distinct are deliberately different shapes, not equal
object-count comparisons. Natural uses bounded interleaving only where supported;
full uses the same exclusive/unbounded caller configuration across collectors.
The resulting scheduling difference is intentional and separately labeled.

For mutating trials, after-GC catch-up completes every remaining requested
increment before gc_plus_all_transactions_wall_ns stops. Thus GC wall time alone
is not the matched-work comparison. gc_interval_cpu deliberately includes driver
and interleaved application work; matched_interval_cpu is the comparable whole
interval. Whole-process RUSAGE_SELF includes worker threads. RSS/HWM are explicitly
lifetime/process observations that include setup, not GC-exclusive peaks.

The root scalar bound and the positive i64 checksum arithmetic fit the admitted
argument limits. Expected live identity count is N+1 for distinct and3 for alias;
the array is included and the cleared churn objects are excluded. Fresh Store
reopen and repeat verification happen outside GC/transaction timing; they are
not cold-device or power-loss tests. Logical payload/control/chunk-entry counters
are not claimed to be physical Optane traffic. Fix1 does not invalidate summed
GC API latency or max API measurements, but unavailable metrics need correction.

The manifest explicitly selects all three GC implementations and custom sibling
wasm-tools patches; no missing default collector selection was found. Hardware
XFS-DAX/Optane is accepted from the parent's verified setup. This source audit
does not independently re-verify the mount/namespace/NUMA placement. Actual file
DAX, source and toolchain hashes, executable copies per feature set, randomized
run order, discarded warmups and repeated trials are orchestration obligations
from PROTOCOL.md; the one-trial binary does not implement that orchestration.
No global cache-drop or unrelated machine mutation is necessary.

## Scope and provenance

Parent-provided source revision:8795edc61a; proof revision:d60d1b2a82. Driver files
were being integrated in the shared worktree during this review. Findings refer
to the inspected492-line driver snapshot; later fixes need a small follow-up
source check rather than changing this review into an execution claim.

Receipt UTC: 2026-11-11T05:57:33.500802+00:00
Worktree HEAD: d60d1b2a820b02cdfc6563a63cffa7bfbcaedb28

| Source | SHA256 at review finalization |
|---|---|
| Cargo.toml | `049ed6999d2c911aa74b408119556501f068155122f6dc1d1a6ffe7451801afb` |
| src/main.rs | `a8e6d739e35464942c5b702b0cbb28f6a41293fb1522d6359de1ac59a134c6e9` |
| PROTOCOL.md | `99b5040f6a23f375135c4663863917734de92a5a791a950e3061695eae4ab039` |

## Follow-up: all findings resolved in source

1. Every API call now calls window_start.get_or_insert(started), regardless of
   its return's admission state. Open returns close at finished; closed returns
   retain the prior start. This includes each open-returning call's blocking
   duration while excluding application time at open boundaries. Completed calls
   must allow admission; no open-ended window remains on successful completion.
   The new max>=max API and total>=summed API assertions enforce the key
   measurement consistency conditions. The duplicate get_or_insert inside the
   closed branch is harmless; it does not reset the original window start.
2. The distinct check verifies array[0]==root, each i>0 value==i and its next
   pointer==array[i-1], plus root.next==array[last]. A mismatch traps, so checksum-
   preserving array permutations and wrong edge topology no longer pass. The
   original checksum/count/cycle checks remain. These checks run only in the
   before/after/reopen oracle, outside the timed GC and mutation interval. A
   static parenthesis-balance inspection of the inserted WAT fragment found it
   balanced; no Wasm parser or compiler was executed by this reviewer.
3. Output now explicitly marks Parallel preparation totals unavailable and states
   that zero is not zero reads. Raw report fields remain present but must not be
   compared as total validation/read work. Reference/Retained report adapter
   preparation accounting rather than all I/O, consistent with the stated scope.
4. requested_commits now uses effective wanted, with commits_argument retaining
   the CLI setting. Quiescent rows therefore request/perform0; mutating rows
   retain the fixed commit count and after-GC catch-up.

Natural mode now applies slice_bytes4096 and slice_work128 to ALL collectors.
Only supported interleaving/max_slices differ: Reference remains unbounded and
exclusive; Retained/Parallel use Some(1) and interleaving. Other common policy
fields retain the same defaults and are emitted in parameters. Full mode leaves
identical defaults for every collector. This avoids conflating the scheduling
comparison with different common maintenance budgets.

No additional concrete source blocker found in this follow-up. There are no
recorded benchmark results yet. Parent reports the four already compiled remote
binaries are old build smoke, not qualification of this corrected source; all
four feature profiles will be rebuilt and smoked before calibration. Runtime
oracle/window assertions, successful JSON, file DAX/machine placement, run order,
warmups and repetitions remain parent-run qualification obligations. This source
GO is not an execution/performance claim. No changes to the driver, Cargo files,
protocol or native runtime by this lane.

Follow-up UTC: 2026-11-11T05:59:32.239521+00:00
Follow-up worktree HEAD: d60d1b2a820b02cdfc6563a63cffa7bfbcaedb28

| Follow-up source | SHA256 |
|---|---|
| Cargo.toml | `049ed6999d2c911aa74b408119556501f068155122f6dc1d1a6ffe7451801afb` |
| src/main.rs | `88a480bf7a18fd9ff22f7a2bd31c874b818cf9c63fa2468fea350280eb3efa2f` |
| PROTOCOL.md | `99b5040f6a23f375135c4663863917734de92a5a791a950e3061695eae4ab039` |

## Final frozen-driver follow-up

Final bounded source GO; no remaining concrete blocker found in the exact current
driver file. Read the whole current src/main.rs after the WAT parentheses fix and
phase-wall counter addition. All four finding resolutions and common natural
budgets remain present. Natural uses4096-byte/128-work budgets for every
collector; only supported interleaving and max_slices differ. Full mode still
uses identical defaults. The indexed topology/value checks remain untimed.

The new counters directly aggregate native retained-close, resident-cleanup,
whole-dead, mixed-clean, control-prepare/finalize/retire, forget-control and control-
capture-synchronous wall nanoseconds. These are attribution fields, not CPU time,
persistence latency or physical traffic. They are not an exclusive additive
partition: control_capture_synchronous_ns can overlap the broader native phase
wall times. Do not sum all fields to infer total GC time. Existing wall interval
and API sum remain the direct timing measures; CPU/HWM scope is unchanged.

Verified Cargo.toml, Cargo.lock and src/main.rs against every driver_files hash
in [build-inputs.json](build-inputs.json). Exact reviewed final main SHA256:
`88a480bf7a18fd9ff22f7a2bd31c874b818cf9c63fa2468fea350280eb3efa2f`.
The build receipt selects runtime commit `8795edc61a`, proof
commit `d60d1b2a82` and the explicit custom wasm-tools source.
The source archive hashes/binary rebuild provenance remain in that receipt and
the parent's execution records; this reviewer did not independently rebuild.

Parent reports12 final smoke cases in flight. No success, benchmark number or
performance result is inferred from that report or the four old build-smoke
binaries. Calibration/measurement should use the newly rebuilt binaries after
those runtime oracle/window checks pass. This review is complete at source level.
Only REVIEW.md changed in this follow-up; no driver/native edits, Cargo, builds
or benchmark executions by this lane.

Final source-review UTC: 2026-11-11T06:00:24.617656+00:00
