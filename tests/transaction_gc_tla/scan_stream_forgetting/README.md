# Captured stream descriptor forgetting: finite extension proposal

This gate changes **only the proposed model**, not runtime behavior. The accepted
68-check `scan_stream_birth` gate and its unconditional previous-inventory union
rule are unchanged. Acceptance of this independent extension is required before
changing `ValidatedControlBundle::validate_transition` to permit omission.
Original Wasmtime/WasmGC collectors are outside this work.

## State transition and durable ordering

For each cycle, issue one fresh application name, then commit authority A that
retains its descriptor and permits physical absence. A contains the cumulative
application count and a global allocation frontier F strictly above the issued
name, including a headerless assignment. Close admission, release the assignment,
drain read pins, and establish semantic discharge **before** authorizing physical
retirement. Any live canonical copy-origin dependency must be discharged before
A is captured; absence of original bytes alone is not discharge.

Submit and fence retirement separately for log, object-data and undo headers.
Submission is not absence: a crash before its fence preserves the durable header.
All six role orders and intermediate subsets are explored. After all headers are
durably absent, A remains selected and must recover without its old boundary.
Only then commit B without the descriptor. B preserves F and cumulative counts.
The next cycle allocates at F. Two cycles use names 1 and 2 and four seal commits
(A1, B1, A2, B2). There is no per-name persistent tombstone or forgotten-name set.

`descriptor`, `absence`, `floor`, `count`, `seal`, and `body` abstract the selected
durable authority. The physical header set abstracts all three allocation roles.
`lease`, `pin`, `pending`, and `ack` model coordination/attempt state. `retiredName`,
`expected`, `violations`, and `witnesses` are **specification-only monitors**, not
persistent indexes or proposed runtime fields. No next-state admission decision
consults `retiredName` or the monitor sets. The historical violation monitor
records an unsafe operation when it occurs, even if a later operation could hide
its consequences.

Seal publication is one atomic committed-final-LP action with complete closure;
`Acknowledge` is separate and optional. Recovery always consults the newest
committed authority. Missing newest bytes reject, not fall back. Reclaiming A
before B commits is a named fault. This gate does not re-prove the carrier codec,
final-LP atomicity, checksums, or closure proof from earlier gates.

## Change to the accepted union assumption

Replace `previous_names subset next_names` only with
`previous_names subset (next_names union safely_forgotten_names)` in a future
writer-transition implementation. `safely_forgotten` must be derived from:

* committed prior authority that already permits total absence;
* complete, durably fenced physical retirement in every mapped region;
* excluded assignments/in-flight appends and source/copy-read acquisitions;
* no remaining semantic references, with replacement evidence carried forward;
* preserved global F above every forgotten name, restored before admission.

It is not a caller boolean, reader oracle, or durable per-name tombstone. Runtime
`DurableLogSegmentRegistry::owns` must reject stale lease identities before
allocation/write. Source retirement intents must exclude new reads; the
`span_is_pinned` probe alone is insufficient. Quarantined retirement outcomes
block forgetting until resolved. Unknown physical names below F reject; retained
known names below F remain valid. The survivor scenario injects an illegal undo
header after omission to check this reader rejection separately from writer safety.

The current carried-copy reader requires the canonical origin stream to remain
inventoried. This model's `Discharge` action is an abstraction of eliminating that
last dependency through independently valid semantic evidence, **not permission
to remove a still-referenced origin descriptor**. Immutable layouts and retained
PGC authority are not forgotten here. Full PGC/control rollover remains separate.

## Checks and fault controls

`checks.json` names 40 exact outcomes:

* 12 positive checks: ordinary, headerless, pinned, copy-origin and combined
  copy/pin safety plus fair completion; missing-newest and surviving-unknown
  rejection safety.
* 16 negative controls, each requiring exactly `Safe` to fail: early omission;
  retirement before authority; ignoring a headerless lease, read pin or live copy
  dependency; reacquiring a pin during retirement; invalid prior absence;
  regressing F or cumulative count; newest fallback; stale lease acceptance;
  unknown-below-F admission; premature prior-authority reclamation; and omission
  with exactly one remaining log, object or undo header.
* 12 reachability checks: negated named witness invariants must fail, proving
  two completed cycles/four seals with no descriptor, absence under retained A,
  all three roles retired, lost acknowledgment recovery, headerless forgetting,
  pin drain, copy discharge, stale rejection, missing-newest rejection,
  unknown-below-F rejection, pre-fence crash followed by forgetting, and a live
  copy dependency plus pin. These expected counterexamples are reachability
  evidence, not safety failures.

Safety makes no fairness assumption. The five liveness checks assume weak
fairness for ordinary protocol progress/release/discharge and strong fairness for
retirement fences: arbitrarily repeated pre-fence crashes must not prevent every
fence forever. Missing-newest and injected-survivor rejection scenarios do not
claim successful recovery or liveness.

## Bounds and limitations

All configurations use one authenticated scope, two globally fresh names, one
current lease token, one read pin, one aggregate semantic dependency, one header
per role, two completed cycles, four seals, count 0..2, and F 1..3. The previous
seal's complete semantic effect is abstracted by the selected count/absence facts;
this is not a byte-level history of multiple seal payloads. There is no arithmetic
wrap in this bound; checked exhaustion remains an implementation/earlier-gate
obligation. `TypeOK` constrains the explored finite domains.

This checks ordering and local forgetting eligibility, not unbounded operation,
multi-region interference, arbitrary object graphs, terabyte storage, or an
end-to-end storage envelope. In particular, scalar F still has finite runtime
width; safe name exhaustion must fail. Dependency discharge and fair pin release
are explicit assumptions, not guaranteed progress for permanently live origins.
A general bound would also need completed-epoch/maintenance replacement and
bounds on simultaneously live streams and semantic facts.

## Reproducible frozen runner

Run (no Cargo):

```sh
python3 tests/transaction_gc_tla/scan_stream_forgetting/check.py \
  --workers 1 --timeout 60 \
  --output-dir "$HOME/.cache/wasmtime-gc-tlc/scan-stream-forgetting-review"
```

The output directory must be new/empty and outside the repository. `--check NAME`
selects named cases. The runner copies and hashes the model, all configurations,
manifest, this README, runner, and TLC jar; executes the captured runner against
read-only captured inputs; records exact commands, exit codes, named violations,
state counts and log hashes; then verifies frozen inputs did not change. Logs,
`freeze.json`, and `report.json` stay outside source control. A positive result
requires terminal success; a fault/witness requires exit 12 with exactly its
named invariant. Parse failures, timeouts, or unrelated violations never pass.

Local results are reported with the final frozen report path by the worker;
parent independent reproduction/review remains required before runtime changes.
