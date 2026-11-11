# Collector-aware semantic test waits

Astra matched all 42 expected TLC outcomes before the native test edits.
The final nine-profile matrix passed 426 test executions. The independent
storage and recovery selection passed 76 tests. Exact commands, source hashes
and compressed native logs are recorded in the
[final verification archive](../optimization-verification/RESULTS.json).

## Diagnosis

A bounded parallel collection call can start a worker and return immediately.
While the worker is running, later calls can report incomplete work with zero
slices. Several tests inferred completion from one call or exhausted a fixed
poll quota before the marker had time to finish. The scheduler only counts a
completed cycle when `report.complete` is true.

The automatic crash observer also missed genuine parallel checkpoints.
After a completed E mark has been published and before F finalization,
`durable_gc_phase` reports `seal`. The old observer accepted `mark | capture`.
One inspected failure log contained 483 publications and 240 completed cycles
while the observer kept rejecting `seal` publications. This evidence led to a
harness model and corrections to completion and checkpoint observation.
[Initial inspection and hashes](native-evidence.json)

## Implementation

Two test-only helpers drive the existing bounded entry points.
`wait_for_automatic_gc` observes scheduler status.
`wait_for_direct_gc` observes direct collection reports. Each uses a semantic
success predicate, a 60-second diagnostic deadline, and a poll count in timeout
messages. Incomplete zero-slice reports yield to the OS scheduler. The status
helper requires a fresh maintenance observation before yielding. Productive
reports continue immediately.

The native changes preserve the following assertions.

| Test family | Completion boundary and checks |
| --- | --- |
| Returned references | The RootScope stays alive across at least two completed cycles. A subsequent typed read of each typed/untyped returned child must still produce 42. |
| Reentrant calls | Maintenance starts after the outer return. Nested frames observe zero application and maintenance calls. Exactly one outer application call precedes idle polling. |
| Pressure admission | The guest stays unentered until configured relief. One cycle reaches pressure hold. Unchanged geometry keeps the hold and prevents repeated collection. The original value remains 10. |
| Pinned source | Three actual reclaim observations occur while the lease remains held. The exact source generation and value survive. Releasing the lease permits completion and offset physical-source reclamation. |
| Retry and idle drain | Only typed pre-entry Backpressure is retried. Unexpected errors propagate. Exact application values, overlap, completed cycles, admission and reopen checks remain. |
| Maintenance error | An injected post-call fault follows a successful result. A later admission attempt recovers and returns the original value. |
| Direct collection | Completion replaces the old 2,000-poll quota. Existing copied-byte, graph, identity, E retention, source retirement and cold-reopen assertions remain. |
| Direct crash cuts | All four first/reused before/after-seal cuts retain their carrier growth, exact selected-head and certificate predicates. |

The automatic crash observer checks every advancing attempt. It accepts an
unfinished cycle at `mark | seal` only when the report has durable batches and
an actual same-epoch committed manifest. It reads back the addressed page and
envelope. The child acknowledges the application write before exiting without
destructors. The parent checks the exit code, committed value, aliases and
recovery completion.

The default collector is RetainedGraph when that feature is present.
Parallel-only table and offset builds therefore qualify the automatic
scheduler's parallel selection explicitly. Dedicated parallel tests also
exercise that collector in builds containing both implementations.

## Model and evidence

`WaitHarness.tla` separates nested and outer application calls, result
registration, post-call scheduling, bounded host slices, independent worker
steps, mark/seal/reclaim, source pins, pressure hold and semantic completion.
Ten safe configurations check invariants and `EventuallyDone` under weak
fairness of the host, application and worker actions.

`CrashObserver.tla` separates the committed application value, manifest log
position and readback, epoch, phase, carriers, selected head, crash and reopen.
Twelve safe configurations cover automatic, before-seal and after-seal cuts
for both collectors, with first and reused selected heads.

Eleven negative controls detect immediate-completion assumptions, fixed poll
quotas, nested scheduling, late result rooting, pressure admission, pinned
retirement, lost roots, delays during productive work, missing manifest
commitment, bad readback and wrong epochs. One temporal counterexample shows
the old retained-only observer missing a parallel publication. Eight witnesses
reach asynchronous return, eventual completion, pinned reclamation, pressure
hold and the actual durable crash cuts.

All 42 outcomes matched. Frozen inputs and full traces are retained in
[evidence/report.json](evidence/report.json). Input and log SHA-256 hashes
were rechecked during final integration.

The finite models omit the physical clock, device I/O, Rust rooting
implementation and full storage format. Weak fairness permits arbitrarily
long finite worker delays. The native deadline provides failure diagnostics.
Actual OS fairness and a 60-second completion guarantee require separate
assumptions and measurements.

Reproduce the model into a fresh output directory.

```sh
python3 experiments/transaction-components/concurrent-gc/collector-aware-test-waits/check.py \
  --output-dir /tmp/collector-aware-test-waits-rerun \
  --jar /home/shisoft/.cache/wasmtime-component-policies/2026-11-10-final/tla2tools.jar
```

The native edits are confined to scheduler tests, their crash tests, and the
test module of `transaction/direct_gc.rs`. Formatting and diff checks passed.
Production collection and admission logic retain their existing semantics.
