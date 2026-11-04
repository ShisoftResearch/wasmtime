# Automatic persistent GC scheduling: finite component checks

These models compare periodic outer-call scheduling, advisory sampled pressure,
and sampled pressure that gates subsequent application entries. They model one
Store and existing durable GC manifests, with no new durable scheduling state,
native GC changes, persisted directory, cache, or RAM limit. They are component
models, not a refinement proof of the Rust scheduler or its storage allocator.

Run from the checkout with Python and Java, using the existing cached TLC jar:

```sh
python3 tests/transaction_gc_tla/automatic_scheduling/check.py \
  --output-dir /tmp/automatic-scheduling-check
```

Use a fresh external output directory. `--jar`, `--workers`, and `--timeout`
override defaults. The runner freezes and hashes the models, all configurations,
manifest, runner, and jar before executing the captured inputs. Every expected
invariant violation must have its exact name, TLC exit code 12, and a real trace.
Temporal controls require exit code 13 and a counterexample lasso/stutter. Parser
errors, timeouts, and other failures cannot satisfy a control. Positive checks
require full queue exhaustion. Cost witnesses additionally require exact counters.

## Findings for the proposed Store scheduler

The cheapest supported candidate is a configurable periodic trigger with an
optional metadata probe and pressure gate. Ordinary calls continue during open
marking. Capture, final sealing, cleanup, and unresolved maintenance errors can
defer a new entry before it executes. Each invocation performs bounded work;
more host attempts can be required. Instance setup must service an existing
closed durable stage before allocating/starting an Instance after reopen.

Returned values must be registered roots before post-call maintenance. A
maintenance error updates observable status and can gate the next entry; it
must preserve the completed call's original result. The model deliberately
separates commit, root registration, maintenance, and result delivery.

Neither periodic nor sampled scheduling reserves checkpoint space. A single
large call, a sampling gap, fragmentation, or the need to keep the previous
checkpoint until its successor commits can prevent an increment. Sampling
actual mapped metadata is a scan, not an O(1) counter. Its cost is outside the
slice abstraction; no model step proves a wall-clock or RAM bound.

The native allocator's checked reservation/refusal remains the physical safety
boundary. A reserve for one concrete allocation request does not establish a
bound on all remaining marking, F, copying, control, and retirement dependencies.
These models do not supply such a bound or propose a hard reserve constant.

If the watermark remains unmet after a completed cycle, repeated successful GC
cycles alone cannot guarantee reopening admission. The adopted Rust policy
latches process-local `pressure_hold` after its forced completion sample and
refuses subsequent entries before guest execution without repeating GC against
unchanged geometry. `SpacePolicy` records this unchanged-resource terminal case
as `watermark-unrecovered`. `PressureHold` checks how observation or an explicit
retry releases it; the components are not a machine-checked composition.

Probe age counts ATTEMPTS, including refused entries and explicit polls, rather
than only completed application calls. Thus held admission cannot prevent the
probe needed to discover recovery. A probe clears hold on observed geometry
change or watermark recovery. A change that remains below the watermark permits
another maintenance attempt; it does not itself promise guest admission.
Explicit requests/reconfiguration also permit retry. These are abstract
environment actions in the model, not new runtime allocation mechanisms.
Geometry change does not prove sufficient contiguous capacity or a hard reserve.

Hold is not durable. Crash recovery loses it and forces a new authoritative
probe before admission/retry; existing durable GC phases still resume according
to `BoundaryScheduler`. The completion sample becomes the hold's comparison
baseline, so that cycle's own reclamation cannot appear as a later resource
change and spuriously trigger an immediate repeat.

## Components and finite bounds

* `BoundaryScheduler.tla`: three offered calls, two marking units, one possible
  crash, one retryable maintenance error, one possible source pin. Capture and
  F/cleanup are closed stages; marking can reopen. A crash loses counters,
  requests, and RAM phase, then selects the existing durable phase/cursor.
  The pre-capture RAM request may be lost; no new durable intent is fabricated.
  An error before a modeled maintenance publication leaves the old durable
  state. Physical I/O uncertainty is outside this component.
* `OngoingCalls.tla`: no call quota; committed values toggle in a finite graph.
  Every returning call owes at most one rooted post-call marking unit. F gates
  new entrants. Under weak fairness, marking and F finish while calls keep
  returning. Skipping owed work permits an actual fair starvation cycle.
* `SpacePolicy.tla`: three offered demands, two live blocks, initially three
  occupied blocks, and configurations with 8--12 total blocks. Exact modeled
  requests are capture=2, mark=1 then 2, F=2. A new checkpoint must fit before
  its predecessor is released. Only F permits reclaiming protected old sources;
  pins can still block cleanup. These are explicit finite image parameters,
  **not bounds derived for native Wasmtime allocation**. The fragmented image
  has only isolated free blocks. Application allocation failure is checked
  before commit; scheduler refusal precedes execution.
* `PressureHold.tla`: two geometry identities after completion, probe interval
  two attempts, one possible external resource change, explicit request or
  reconfiguration, or crash. Unchanged geometry loops through refusals/polls
  without a fresh cycle. Changes are observed on a later scheduled probe;
  manual retries clear hold directly. Crash forces a fresh probe. Controls
  expose completed-call-only probes, retrying while held, and comparison with
  the stale pre-completion sample.

Space samples occur before attempts, initially and at the configured ATTEMPT interval,
plus a forced sample after pressured completion. Counters distinguish samples,
cycle starts, committed checkpoint writes, physical allocation requests, peak
occupancy, committed offers, and refusals. The ungated advisory alternative is
intentionally weaker than the proposed pressure gate. Scheduler Start and each
storage stage are separate bounded units; these counts are not Rust invocation
or I/O counts. Space probe telemetry saturates at 30 only to keep arbitrary pin
delays finite; the unpinned exact-cost witnesses remain below that ghost ceiling.

Positive liveness assumes that admitted guest intervals return, maintenance gets
fair host-boundary opportunities, retryable errors/crashes are finite, and pins
eventually release. Finite offered mutator work does not imply autonomous GC
after the host stops calling. `NoFutureBoundary` and `PinsNeverReleased` remove
those fairness assumptions and produce temporal counterexamples. Space safety
and explicit refusal remain meaningful when completion is impossible.
Hold progress cases assume their selected abstract environment action eventually
occurs and attempts continue. The unchanged-resource hold case checks safety
without assuming such a release. Reconfiguration here retains the same sampling
policy and forces a new initial observation; arbitrary policy changes are outside
this component.

## Checks and evidence

`checks.json` specifies every expected outcome. The controls cover premature
root use, nested maintenance, retroactive application failure, forgotten durable
intent, ungated capture, periodic/advisory/burst/sampling-gap/fragmentation
exhaustion, deletion of protected sources, ignored pins, unmet watermarks,
missing host opportunities, and skipped post-call work. Witness controls require
error -> crash -> recovery -> completion and actual pinned backpressure.
Hold controls additionally reject repeat cycles against unchanged geometry and
stale completion baselines; completed-call-only probe aging has a starvation
counterexample even after an external resource change.

Five terminal witnesses compare exact toy costs for the same three unit demands
or three zero-allocation reads. A terminal witness is an intentional invariant
violation, not a safety failure. The costs describe only those finite traces;
TLC does not prove throughput, latency, realistic space amplification, or a
globally cheapest schedule.

To package a successful run, including compressed raw logs and input hashes:

```sh
python3 tests/transaction_gc_tla/automatic_scheduling/summarize.py \
  --run-dir /tmp/automatic-scheduling-check \
  --output-dir /tmp/automatic-scheduling-evidence
```

The checked run and measured toy counters are summarized in `RESULTS.md`.
