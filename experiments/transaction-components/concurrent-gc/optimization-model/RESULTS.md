# Final finite TLC results

All **37 checks matched**: eight exhaustive safety checks, sixteen intentional
fault counterexamples, and thirteen positive witnesses checked by negating
the target property. This is a design gate, not verification of runtime code.

Only the final reviewed run is archived. Parse/semantic setup failures and
superseded development runs were removed as requested. The first successful
23-case run was reported before expanding the matrix. Final model also keeps
committed marks unchanged for a manifest-only boundary with unchanged root.

## Safety runs

| Configuration | Generated | Distinct | Queue | Depth |
|---|---:|---:|---:|---:|
| SafeAllMasks | 12439 | 4704 | 0 | 9 |
| SafeScopes | 68232 | 14374 | 0 | 11 |
| SafeReadRetry | 3809 | 1132 | 0 | 10 |
| SafeMixedConsumers | 10957 | 1530 | 0 | 10 |
| SafeCombined | 1311315 | 122108 | 0 | 13 |
| SafeAllMasksScopes | 4545912 | 672509 | 0 | 11 |
| SafeReconcileBatch | 42 | 31 | 0 | 10 |
| SafeReconcileSingleton | 42 | 28 | 0 | 10 |

Total distinct states across the eight independent safety runs: **816416** (not unique across configurations). No temporal properties were checked.

Cache invariants: `TypeOK`, `SameResult`, `CursorContract`, `ScopeBound`,
`FullLeaf`, `Authorized`. Reconciliation invariants: `Prefix`, `Bounded`,
`NoAuthority`, `Finished`. Safety success requires TLC exit 0, no errors,
and an empty queue; deadlock checking is disabled for intentional terminal
states. No state constraints or simulation runs are used.

## Fault and witness evidence

Expected counterexamples require exit 12, exactly the named violated
invariant, and a multi-state execution trace. A parser error, timeout, wrong
invariant, or unexpected return code fails the gate. Witness counterexamples
are positive coverage, not bugs in the safe configuration.

| Case | Expected violation | Trace transitions |
|---|---|---:|
| FaultRoot | ScopeBound | 2 |
| FaultStore | ScopeBound | 2 |
| FaultManifest | ScopeBound | 2 |
| FaultFlush | ScopeBound | 2 |
| FaultDirty | ScopeBound | 2 |
| FaultSlice | ScopeBound | 2 |
| FaultErrorAdvance | CursorContract | 1 |
| FaultWrap | CursorContract | 2 |
| FaultConsumedMask | SameResult | 2 |
| FaultLaterLeaf | SameResult | 2 |
| FaultGuard | Authorized | 2 |
| FaultRootResult | SameResult | 3 |
| FaultStoreResult | SameResult | 3 |
| FaultFlushResult | SameResult | 3 |
| FaultReconcileSkip | Prefix | 1 |
| FaultReconcileAuthority | NoAuthority | 1 |
| WitnessHit | NoHitWitness | 2 |
| WitnessMixed | NoMixedWitness | 2 |
| WitnessMax | NoMaxWitness | 2 |
| WitnessSparse | NoSparseWitness | 1 |
| WitnessEmpty | NoEmptyWitness | 1 |
| WitnessRetry | NoRetryWitness | 2 |
| WitnessSwap | NoSwapWitness | 2 |
| WitnessFlush | NoFlushWitness | 2 |
| WitnessReject | NoRejectWitness | 2 |
| WitnessExhausted | NoExhaustedWitness | 2 |
| WitnessReconcileBatch | NoBatchWitness | 2 |
| WitnessReconcileLarge | NoLargeWitness | 5 |
| WitnessReconcileRecovery | NoRecoveryWitness | 8 |

`FaultLaterLeaf` demonstrates skipped earlier marks after a membership query
loads a later leaf. `FaultConsumedMask` demonstrates that an enumeration cache
must preserve previously returned bits for membership. `FaultWrap` and
`FaultErrorAdvance` check end arithmetic and transactional cursor updates.
Scope faults preserve an old session across a root/store/manifest/flush/
dirty/slice boundary. The root/store/flush result variants additionally check
wrong externally observed results. Manifest-only, dirty and slice boundaries
preserve committed membership and are contract-invalidation checks.
`FaultGuard` bypasses completed/unpoisoned authority checks.
Reconciliation faults skip a failed ID or grant F authority on failure.

## Reproduction and frozen provenance

Run from the worktree root into a new directory within this folder:

```sh
python3 experiments/transaction-components/concurrent-gc/optimization-model/check.py \
  --output-dir experiments/transaction-components/concurrent-gc/optimization-model/recheck \
  --jar /home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar
python3 experiments/transaction-components/concurrent-gc/optimization-model/archive.py \
  experiments/transaction-components/concurrent-gc/optimization-model/recheck
```

The runner freezes model/config/runner/manifest inputs read-only, uses up to
four independent JVMs, and verifies frozen inputs and jar hashes after all
checks. Timeout is 120 seconds per JVM. Each uses `-Xmx512m`, ParallelGC,
TLC `-workers 2 -seed 1 -fp 0`; Java temporary directories are within its
case folder. The jar is already installed; nothing is downloaded.

TLC 2.19, 08 August 2024, revision 5a47802. Java version:

```text
openjdk version "25.0.5.0.3" 2026-10-24
OpenJDK Runtime Environment (build 25.0.5.0.3+1-1-26.04.1-Ubuntu)
OpenJDK 64-Bit Server VM (build 25.0.5.0.3+1-1-26.04.1-Ubuntu, mixed mode, sharing)
```

Jar SHA-256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

Model SHA-256:

- `CompletedMarkReads.tla`: `24e0b5c6bbfa79c4fb3f94bfbeb86600af00247956ee334add9248058f3a6b91`
- `ReconcileBatch.tla`: `9d7d99850d939198bb7123a2a1ac9000a51ce7e10263e19d0f0e3fffdcc36b0a`

[report.json](evidence-reviewed/report.json) records original commands, return
codes, durations, state counts and exact trace action sequences.
[freeze.json](evidence-reviewed/freeze.json) records frozen-input/tool hashes.
[archive.json](evidence-reviewed/archive.json) hashes all archived inputs,
reports and compressed logs; its original-log hashes also match the report.
Each `CASE/tlc.log.gz` decompresses to the exact original TLC output. Scratch
state stores and temporary extraction directories were removed after verifying
and compressing the logs. `archive.py` can be rerun to verify the archive.
[source-baseline.json](source-baseline.json) records inspected runtime source
hashes at the requested commit independently of the parent's later changes.

See [README.md](README.md#evidence-and-proof-limits) for exact bounds,
assumptions, native acceptance obligations, and unproved larger capabilities.
There is no machine-checked refinement to Rust or extension of the parent
E/F reachability/recovery proof. A finite pass does not establish arbitrary
heap sizes, 64-bit arithmetic, persistence, progress, or speedup.
