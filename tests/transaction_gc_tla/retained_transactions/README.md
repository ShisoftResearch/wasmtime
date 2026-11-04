# Retained transaction lifecycle: bounded logical check

Run from the worktree root with Python, Java and the cached TLC jar:

```sh
python3 tests/transaction_gc_tla/retained_transactions/check.py \
  --workers 2 --timeout 90 --output-dir /tmp/retained-transactions-review
```

Use a fresh output directory outside the repository. `--check NAME` is
repeatable; `--jar PATH` overrides the cached jar. There are no downloads,
Cargo/Rust changes, or independent Python graph oracle. The runner snapshots
its executable inputs, twelve configs, manifest, iteration ledger and jar, executes
the captured runner, and writes `freeze.json`, `report.json` and per-case logs.
It checks exact exit/invariant/counterexample/action-sequence outcomes, empty
queues for passing checks, completed temporal checking for Progress, hashes,
config/manifest constants and unchanged frozen inputs. README is informational.

The captured `report.json` records twelve expected outcomes and includes the
actual four constants, including Boolean `UseDelta`, checked against the
manifest. The earlier ten-case run is the cached-baseline comparison, not
validation of the selected derived-delta mechanism.

Frozen selected-design run: runner exit **0**, **12/12 expected outcomes**:
`/home/shisoft/.cache/wasmtime-gc-tlc/retained-transactions-derived-parent-final-2026-11-04/report.json`.
DerivedSafe: 168,106 generated / 85,318 distinct states. DerivedRecovery:
170,174 generated / 86,869 distinct states, with both temporal checks completed.
Both queues drained; all safe invariants held, including independent
DeltaEqualsPublications. The cached-baseline LostPostE control still failed
exactly LiveSafety. All 16 frozen inputs, twelve logs, four config constants
and ledger/report hash bindings were verified; executable sources are frozen.
Report SHA-256: `2bcbb6d9a343bd623d855f0a05541d8991b4af840ad9419d58538ecf823bd29e`.
Freeze SHA-256: `350f905776f825147b38cdf3136e18369419554202352b1ef25aabd56d53749c`.

`iterations.json` binds five actual rejected protocol variants to their frozen
TLC traces and records repaired-candidate validation. It also records a real
witness-checker correction: an E read can select A@0 after A@1 has committed,
so the intermediate-prune witness must not impose the opposite action order.
Later checker partial-order fixes and recovery-observation instrumentation are
recorded separately from unsafe candidate algorithms.
Variants share one parameterized module; the ledger does not invent a source-
editing chronology. The selected protection mechanism is `UseDelta = TRUE`; `Fault = "none"` is normal execution, while DerivedRecovery deliberately erases the unused cache.

## Checked scope

Six IDs: A=1 (two array slots), B=2, X=3, promoted V=4, dead D=5,
fresh N=6. The next-ID cut is 6. The accepted initial baseline occupies
position 0; there are at most three subsequent accepted commit positions,
four host mutator intervals, one explicit abort and one process crash.
Each per-object semantic record version is normalized to its accepted commit
index; GC references preserve that version. This is a finite normalization,
not a requirement for the runtime's physical log/record numbering.
Two ordinary histories cover the A-to-B edge move and V promotion followed by
fresh N publication. An aborted private N record is never an accepted object.
Candidate bytes are fixed finite fixtures; retrying an aborted candidate uses
the same bytes. This does not model allocator generations or arbitrary writes.

The active interval represents an entire OneStore mutator call returning to
the host. No transaction/frame is active at the initial E cut. RequestGC may
latch while that interval is active; it gates **new host calls**, not nested
transaction begins inside a running Wasm frame. GC increments run only at an
inactive host boundary. There is no suspended-frame scan or interruption.

Begin, private candidate, prepared bodies, prepared manifest/certificate/layout,
durable commit, RAM visibility and Ack are separate actions. Abort and crash
can leave raw uncommitted bodies. Durable accepted history changes before RAM
visibility. Recovery drops only the in-flight interval, rebuilds E context and
publication protection, and permits later writers while marking remains open.
The lifecycle witness specifically commits before visibility, crashes, starts
another writer after recovery, publishes fresh N, and completes with another
write slot and host-call capacity unused.

E stores a cut and root IDs, **not a copied graph**. Readers select the greatest
accepted per-object version at/before their cut from the committed history,
then require its body, manifest, certificate and layout resources to exist.
Pruning keeps selected E/current bodies and their coarse source dependencies;
an intermediate logical body can disappear. Accepted commit markers/manifests
are conservatively retained for this cycle. Position 0 can denote a certified
carried baseline: its evidence tokens do not require every original physical
LP to exist. Stream positions, carried-baseline construction and closed suffix
validation belong to a separate storage model, not this lifecycle proof.

Every partial array checkpoint persists its cursor and selected semantic
version together. A crash loses uncommitted scan work. Durable E pins survive
until final authority is durable. At mark completion Begin is disabled and
admission closes **without testing the writer quota**. Finalization publishes
latest-F references for `Keep = MarkedE union committedPostE`, then releases E
pins and reclaims unkept objects. Current reachability is checked independently;
it is not a collector or pruning guard. Pruning retains all selected current
records, including D until final authority, rather than using a liveness oracle.

`DeltaEqualsPublications` independently checks
`CurrentDelta = {o in CurrentIds : Select(Latest,o) != Select(E,o)}` equals
accepted post-E publication IDs. The selected design has `UseDelta = TRUE`:
`EffectivePost = CurrentDelta`. PrepareFinal uses EffectivePost directly and
ProtectionReady compares it with the independently defined publication history.
This removes a separate cached PostE correctness/reconstruction requirement at
final capture. The volatile `s.post` remains for comparison and can be wiped
by lost-poste recovery without losing protection in the selected design.
Visibility/recovery cache maintenance is not required by that final capture.

The original ten configurations explicitly use `UseDelta = FALSE`, selecting
`EffectivePost = s.post`; their LostPostE control must still fail. DerivedSafe
checks both histories with the derived mechanism and no fault. DerivedRecovery
checks both histories with the cache-erasing restart fault, all safe invariants,
termination and dead-D reclamation. Both must exit 0. This is an implemented
logical refinement, not an implementation of physical E/current indexes.
Equality requires monotone semantic
versions, no logical ID deletion/reuse through F, and version-preserving copies.
Both inventories are complete, unfiltered committed inventories, independent
of marks/Keep. Physical record locations are not semantic versions. Legacy
compactors that rewrite/drop those logical versions are excluded.

Weak fairness is required separately for the request latch, in-flight interval
progress, and GC/recovery steps. A latched request remains set through the
active interval and checkpoint; new host calls cannot repeatedly preempt that
slice. Crashes are bounded. TLC checks termination and eventual reclamation of
definitely dead D. Floating garbage may remain. These finite bounds do not
prove unlimited-writer progress or compose other models automatically.

## Twelve configurations

The first ten are the cached-baseline variants and controls (`UseDelta = FALSE`);
the last two check the selected design (`UseDelta = TRUE`).

| Config | Exact outcome |
| --- | --- |
| Safe | Exit 0: both histories, safety, source/cursor/pin/isolation and Delta invariants |
| Progress | Exit 0: same plus eventual completion and reclamation under the stated fairness |
| PruneE | Exit 12, EReadAvailable: latest-only pruning removes an E body before an actual E read |
| LostPostE | Exit 12, LiveSafety: durable promotion before visibility, restart forgets protection, reclaims V |
| UnanchoredProgress | Exit 12, RecoveredCursorSource: unanchored durable partial cursor, update/prune its E body, restart loses the remaining array source |
| CursorLatest | Exit 12, LiveSafety: resume a partial E array against latest body and miss X |
| StaleFinal | Exit 12, LatestFinalAuthority: publish E versions over newer committed values |
| WitnessLifecycle | Exit 12, NoLifecycleWitness: prepared abort/private allocation, lost pre-visibility commit, later restart writer/fresh allocation, completion with unused capacity |
| WitnessEarlyClose | Exit 12, NoEarlyCloseWitness: finish with no writer quota consumed |
| WitnessIntermediatePrune | Exit 12, NoIntermediatePruneWitness: partial A cursor retains E@0/current@2 while intermediate A@1 has been pruned |
| DerivedSafe | Exit 0: both histories, all safe invariants, EffectivePost derived from E/current winners |
| DerivedRecovery | Exit 0: both histories, restart erases the unused cache; all safe invariants plus termination/dead-D reclamation |

Witness invariants negate desired reachable states; their failures are expected.
UnanchoredProgress does not claim early admission alone is unsafe: an uncaptured
cycle with no durable progress can restart. The control requires an actual lost
source for a durable partial cursor after recovery; an unreconstructible cycle
fails closed (`blocked`) rather than reading invented bytes.

This is a logical model, not a runtime, full-concurrency, physical-persistence
or resource-bound proof. It assumes a closed reference API, complete initial
root/volatile-bridge capture, canonical accepted-history selection and coherent
resource/commit/context/checkpoint publication. It does not implement physical
source pins, stream recovery, torn writes, checksums, rollback undo, host handle
reattachment, allocator reuse or concurrent stores. Source/index feasibility
and composition with storage and unbounded-arrival progress remain open.

The intermediate-prune witness checks logical resources. Existing physical replay/canonical joins may still need intermediate records and grouped commit evidence. The initial runtime policy conservatively retains C and the required complete suffix dependency closure until F; this model does not authorize physical retirement from logical redundancy alone.
