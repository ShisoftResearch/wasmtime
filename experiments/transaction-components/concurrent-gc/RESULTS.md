# TLC evidence

Final model-check run: 2026-11-10. All **24 checks matched**: seven exhaustive safety configurations, eight intentional-fault counterexamples, and nine positive execution witnesses tested by negating their target property. No runtime code was needed for these checks.

The archive contains the final 24-case run. Its compressed logs preserve
the original TLC output. Report and freeze JSON record the exact commands,
Java version, input and jar hashes, durations, trace actions, and return codes.

Reproduce from the worktree root into a **new** directory:

```sh
python3 experiments/transaction-components/concurrent-gc/check.py \
  --output-dir experiments/transaction-components/concurrent-gc/recheck \
  --jar /home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar
```

The runner freezes all model/config inputs before launching TLC, runs at most four independent JVMs, and verifies frozen input and jar hashes afterward. A timeout, parse error, wrong invariant, or unexpected exit code fails the gate. Success cases require return code 0 and an empty state queue; expected counterexamples require code 12, exactly the named invariant, and a multi-state trace. Default timeout is 120 seconds per JVM. It does not download tools.

TLC: **2.19, 08 August 2024, revision 5a47802**. Jar SHA-256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`. Java version details are in `evidence-final/freeze.json`; runtime was OpenJDK 25.0.5.0.3 on Linux. Each JVM uses `-Xmx512m -XX:+UseParallelGC`, TLC `-workers 2 -seed 1 -fp 0`. The two model workers are separate TLA process identities, not the TLC implementation threads.

Model SHA-256: `f2c93d1877fe6c0b4c04e5a8981def10381263727ce27a2cfa48c787a7086376`.

## Exhaustive safety results

| Configuration | Generated | Distinct | Remaining | Depth |
|---|---:|---:|---:|---:|
| SafeSV | 341489 | 141134 | 0 | 39 |
| SafeMVCC | 354567 | 141134 | 0 | 39 |
| SafeOffsetSV | 340769 | 140630 | 0 | 38 |
| SafeOffsetMVCC | 353847 | 140630 | 0 | 38 |
| SafeTwoCommits | 108454 | 44850 | 0 | 32 |
| SafeTwoCommitsCrash | 546555 | 211698 | 0 | 40 |
| SafeOffsetTwoCommitsCrash | 545355 | 210858 | 0 | 39 |

`SafeSV`/`SafeMVCC` use per-object changed-version retention; `SafeOffset*` use whole-cohort retention. The four basic runs allow one commit and one crash. `SafeTwoCommits` allows two commits, no crash; the last two configurations combine two commits and one crash with MVCC reads. All use two workers and six identities. Counts are for the frozen final run; generated counts and fault search cutoffs can vary with TLC scheduling.

Checked invariants: type/subset sanity; an exact protected source generation for every worker-owned object; no readiness with queued/in-flight work; independent F reachability included in sealed keep; no freeing an F-reachable object; no freeing before seal; durable E completion contains the E closure.

## Required fault counterexamples

| Case | Named violated invariant | Generated | Distinct | Remaining at first violation |
|---|---|---:|---:|---:|
| MissFlight | WorkersDrained | 18 | 18 | 13 |
| MissEdge | FReachable | 3335 | 1604 | 148 |
| MissImport | FReachable | 94502 | 38208 | 7184 |
| MissDelta | FReachable | 238780 | 99957 | 8777 |
| ForeignOldDescendant | FReachable | 369343 | 152684 | 14177 |
| CrashSubset | FReachable | 601 | 336 | 169 |
| PinReleased | SourceProtected | 109 | 72 | 50 |
| GenerationReused | SourceProtected | 24 | 22 | 17 |

* `MissFlight`: a root is claimed and the queue is empty, but its object/edges remain owned by a worker. Completing tracing then violates `WorkersDrained`.
* `MissEdge`: suppressing child publication loses descendants, despite empty queues and completed parent scans. The independently computed F closure detects the loss.
* `MissImport`: workers finish but the durable mark subset is incomplete. Premature import completion lets F seal without reachable E objects.
* `MissDelta`: a new accepted object can become a root after E; omitting post-E versions loses it at F.
* `ForeignOldDescendant`: a transaction introduces old object 4, recording changed objects 1 and 4; 4 points to unchanged old 5. Root membership and changed-ID retention do not keep 5.
* `CrashSubset`: treating an incomplete durable subset as complete after crash loses the rest of E.
* `PinReleased`: cancellation is requested but a worker still owns a source; releasing its pin is premature.
* `GenerationReused`: changing the exact generation of a worker-owned E source violates read protection.

## Required execution witnesses

Each row intentionally violates a `No...Witness` invariant, proving an execution actually reaches the indicated event. These are coverage checks, not safety failures.

| Case | Negated invariant | Trace transitions |
|---|---|---:|
| WitnessOverlap | NoOverlapWitness | 2 |
| WitnessParallel | NoParallelWitness | 4 |
| WitnessFinish | NoFinishWitness | 27 |
| WitnessRecovery | NoRecoveryFinishWitness | 29 |
| WitnessCompleteRecovery | NoCompletedRecoveryWitness | 29 |
| WitnessSealRecovery | NoSealedRecoveryWitness | 29 |
| WitnessSubsetRecovery | NoSubsetRecoveryWitness | 35 |
| WitnessPreparedRecovery | NoPreparedRecoveryWitness | 30 |
| WitnessReclaimRecovery | NoReclaimRecoveryWitness | 29 |

These include an accepted commit while a worker owns a source, two simultaneous worker claims, completion/reclamation, recovery after incomplete tracing, a **nonempty** durable imported subset, completed E, prepared F without seal, and selected F/reclamation. A generic crash witness alone could pick an initial empty subset; `WitnessSubsetRecovery` specifically closes that coverage gap.

The oracle is the set intersection of every edge-closed superset of the current roots plus modeled mutator-held references. Its implementation quantifies over subsets; it never reads marks, queues, imported pages, or post-E delta. Held references are conservatively kept across the abstract process crash; clearing volatile host references would only weaken the safety obligation.

The initial heap has E root 1, edges 1→{2,3}, 2→1, 3→2, an unreachable component 4→5, and reserved fresh identity 6. Publication can delete an E edge, publish 6→2 after an admitted read obtains 2, or redirect 1→6. Read steps may interleave anywhere in OpenTrace; MVCC mode additionally permits E-version reads. Whole-cohort mode expands the retained delta to all currently allocated identities on every accepted commit. These are representative bounded mutations, not all possible graph updates.

`check.py` also records exact fault action sequences in the JSON report; full state records are in each `tlc.log`. The model begins after E is durably captured. It abstracts I/O atomicity at selected durable-manifest/seal boundaries, existing version/offset encoding, generation span validation, and admission. It does not verify CRC implementations, torn-write selection, OS memory ordering, feature compilation, arbitrary generation reuse, or performance. No temporal liveness property is claimed.
