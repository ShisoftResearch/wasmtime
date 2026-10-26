# Fixed scan/graph recovery increment

This new subtree leaves the checked copy model, configs, manifest and runner
unchanged. It models a fully resident final ObjectTable, not a cache, radix,
lookup checkpoint, admission cap or spill mechanism.

The inputs are **fixed semantic fixtures**: eligible committed metadata for
object 1/version 1, object 17/versions 1 and 2; an older version-1 body remains
stored; raw object 17/version 9 has no commit proof. Root history has a committed
replacement/clear. Candidate selection, LP eligibility and body availability
are abstracted inputs/functions, not actual parsers or provenance-construction
code. Copy eligibility is a separate checked protocol; these modules are not
claimed to be a machine-checked composition.

| Scenario | Roots / graph | Expected result | Safe and liveness states |
| --- | --- | --- | --- |
| live | New root 17; version-2 object 17 references 1 | Complete table `{1,17}` | 16 / 16 |
| dead | Root cleared; current 17 body reclaimed; old accepted version-1 body remains | Empty table, no payload reads | 12 / 12 |
| edge | New root 1; object 1 references 17 | Complete table `{1,17}` | 16 / 16 |
| missing | Root 17, current version-2 body missing, old version-1 body readable | Explicit error, no table admission or fallback | 14 / 14 |

Each case has two keys, two eligible versions for 17, one raw orphan, phases
0..5 and at most one crash. Crash discards volatile scan/trace state and repeats
recovery from the fixed durable inputs. Trace uses a visited set and processes
the lowest pending ID; these are fixed graphs, not all graph shapes/histories.
The metadata/root phases must complete and the reachable queue must drain before
admission. Missing reachable data cannot become absence. A readable older body
cannot replace a missing committed current body. Conversely, unreachable dead
candidates are not payload-read or installed merely because they remain stored.

Weak fairness forces the scan/root/trace/install steps. Liveness is termination
in success **or the required explicit error**, not admission of malformed state.
The eight positive searches drain their queues. This does not model mixed
root/layout/undo transaction retirement, receipt construction/rollover, byte
framing/flushes, arbitrary concurrent roots, or production graph traversal.
Those remain separate integration obligations.

## Executed outcomes and reproducibility

Local snapshot execution matched **21/21: 8 positive, 10 fault controls,
3 witnesses**, in 11.865 seconds. No simulation, depth/state constraint or
symmetry reduction was used. TLC uses fingerprints, not a collision-free proof.
All **24 executable input hashes** and log hashes were verified afterward.

```sh
python3 tests/transaction_gc_tla/scan_recovery/graph/check.py \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-graph-reproduce
```

Choose a fresh output directory. The independent runner captures all source
bytes, manifest, runner and jar once; executes the captured runner and TLC from
an immutable snapshot; rejects nonempty output; and records commands, versions,
hashes, exact invariant names, exit codes, counts and timings. Parser errors,
timeouts or a different invariant cannot satisfy a control. Evidence:
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-graph-increment-final/`.

* Model SHA-256: `e33bb43e137f1f848337e6c595cf4370d2b665363e64205596c8212abaaf23a6`
* Freeze SHA-256: `de900a1bc29991fa92153fae60aa4a60f9ea6901e26bf879057ea92a5286ce9e`
* Report SHA-256: `b76bd60e994157f17942f2120475b6a692fe62093bff326fd9f501a5a35513fc`

## Named outcomes

### Positive checks

| Configuration | Expected result |
| --- | --- |
| LiveSafe | Complete successfully |
| LiveLiveness | Complete successfully |
| DeadSafe | Complete successfully |
| DeadLiveness | Complete successfully |
| EdgeSafe | Complete successfully |
| EdgeLiveness | Complete successfully |
| MissingSafe | Complete successfully |
| MissingLiveness | Complete successfully |

### Fault controls

| Configuration | Expected result |
| --- | --- |
| RawOrphanSelected | LatestCommittedSelection |
| NewRootIgnored | CommittedRootsExact |
| RootClearIgnored | CommittedRootsExact |
| HighestRemainingIsLive | FinalTableExact |
| OlderDeadResurrected | FinalTableExact |
| MissingBodyAsAbsence | MissingReachableBodyErrors |
| FallbackToOlderBody | MissingReachableBodyErrors |
| EarlyAdmission | AdmissionAfterComplete |
| ReadDeadBeforeTrace | NoDeadPayloadReads |
| DirectRootsOnly | ValidRecoverySucceeds |

### Reachability witnesses

| Configuration | Expected result |
| --- | --- |
| WitnessDeadFiltered | NoDeadFilterWitness |
| WitnessMissingError | NoMissingErrorWitness |
| WitnessEdgeClosure | NoEdgeClosureWitness |

Witnesses negate desired reachable states and are not unsafe controls.
All files in this subtree are new. No copy-input change, runtime, Cargo,
staging, commit or root-runner edit accompanies this increment.
