# Control preparation batch: final TLC evidence

**40/40 matched**: 19 exhaustive safety configurations, 10 intentional faults,
and 11 positive witnesses. The 19 safety runs explored **1,227 distinct states
in aggregate** (not unique across configurations), all with empty queues.
These small spaces reflect fixed representative transition tapes, not an
arbitrary-size state-machine proof. [Design and exact proof limits](README.md)

The first checked 19-case result was sent before expanding counters, raw-error
and partial-install coverage, the budget matrix, and the in-place fixture.
Only this final frozen run remains; intermediate generated runs were removed.

The parent reports that the runtime trial passed focused native tests but did
not consistently reduce final pause, and was reverted. The two scoped caches
remain kept. Those native measurements were not reproduced by this model task.
No further model expansion is planned.

## Safety configurations

| Case | Generated | Distinct | Queue | Depth |
|---|---:|---:|---:|---:|
| SafeCopy | 97 | 65 | 0 | 41 |
| SafeReuse | 42 | 26 | 0 | 18 |
| SafeMinimum | 152 | 75 | 0 | 51 |
| SafeB2T1 | 152 | 75 | 0 | 51 |
| SafeB2T2 | 117 | 69 | 0 | 45 |
| SafeB2T4 | 108 | 67 | 0 | 43 |
| SafeB3T1 | 150 | 75 | 0 | 51 |
| SafeB3T2 | 115 | 69 | 0 | 45 |
| SafeB3T4 | 106 | 67 | 0 | 43 |
| SafeB4T1 | 146 | 75 | 0 | 51 |
| SafeB4T2 | 106 | 67 | 0 | 43 |
| SafeB4T4 | 90 | 63 | 0 | 39 |
| SafeB5T1 | 146 | 75 | 0 | 51 |
| SafeB5T2 | 105 | 67 | 0 | 43 |
| SafeB5T4 | 89 | 63 | 0 | 39 |
| SafeB6T1 | 146 | 75 | 0 | 51 |
| SafeB6T2 | 105 | 67 | 0 | 43 |
| SafeB6T4 | 88 | 63 | 0 | 39 |
| SafeInPlace | 39 | 24 | 0 | 17 |

Checked invariants: `TypeOK`, `Prefix`, `Accounting`, `Bounds`, `SamePhase`,
`Boundaries`, `NoCrossPhase`, `Admission`, `DurablePrefix`, `FailureStops`,
`ReadyExact`, `Slices`, `Attempts`, and `RawPrefix`.

## Intentional faults and witnesses

| Case | Required violated invariant | Trace transitions |
|---|---|---:|
| FaultCounter | Accounting | 1 |
| FaultRollbackCounters | Accounting | 4 |
| FaultAdmission | Admission | 1 |
| FaultPhase | NoCrossPhase | 2 |
| FaultCopiedOnly | Boundaries | 13 |
| FaultCount | Bounds | 5 |
| FaultBytes | Bounds | 6 |
| FaultRetry | FailureStops | 5 |
| FaultAckCounters | Accounting | 31 |
| FaultSlices | Slices | 1 |
| WitnessBatch | NoBatchWitness | 5 |
| WitnessByte | NoByteWitness | 6 |
| WitnessCount | NoCountWitness | 6 |
| WitnessPhase | NoPhaseWitness | 1 |
| WitnessPublication | NoPublicationWitness | 31 |
| WitnessHidden | NoHiddenWitness | 9 |
| WitnessErrorPrefix | NoErrorPrefixWitness | 5 |
| WitnessAckLoss | NoAckLossWitness | 31 |
| WitnessReady | NoReadyWitness | 40 |
| WitnessPartialInstall | NoPartialInstallWitness | 31 |
| WitnessRawError | NoRawErrorWitness | 9 |

Witness counterexamples negate a target property to demonstrate reachability;
they are not safety failures. `FaultCopiedOnly` reaches a same-phase Copy
continuation after an unreported fence. `FaultAckCounters` specifically permits
only committed publication outcomes and catches falsely reporting that failed
step as acknowledged. `WitnessPartialInstall` reaches one resident installation
out of a durably committed group of two. Errors and ack loss preserve prior
acknowledged counters and retain exclusion, while leaving uncertain effects
for the unchanged maintenance-replay protocol.

## Reproduce

From the worktree root, use a new output directory:

```sh
python3 experiments/transaction-components/concurrent-gc/optimization-model/control-batch/check.py \
  --output-dir experiments/transaction-components/concurrent-gc/optimization-model/control-batch/recheck
python3 experiments/transaction-components/concurrent-gc/optimization-model/control-batch/archive.py \
  experiments/transaction-components/concurrent-gc/optimization-model/control-batch/recheck
```

The default jar is the already installed
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-capture-supersession-parent-final/tools/tla2tools.jar`;
use `--jar` to override. No download occurs. Up to four JVMs run independently,
each `-Xmx512m -XX:+UseParallelGC`, TLC `-workers 2 -seed 1 -fp 0`, with a
120-second timeout and temporary files inside its evidence folder.

The runner freezes inputs before launch and verifies them and the jar after
checking. A safety pass requires exit 0 and an empty queue. Expected faults
and witnesses require exit 12, exactly the named invariant, and a multi-state
trace. Parse errors, timeout, wrong violations, or other exits fail the gate.
No simulation, state constraints, or temporal properties are used; deadlock
checking is disabled for the intentional terminal Ready/Failed states.

TLC 2.19 (08 August 2024, revision 5a47802). Java:

```text
openjdk version "25.0.5.0.3" 2026-10-24
OpenJDK Runtime Environment (build 25.0.5.0.3+1-1-26.04.1-Ubuntu)
OpenJDK 64-Bit Server VM (build 25.0.5.0.3+1-1-26.04.1-Ubuntu, mixed mode, sharing)
```

Model SHA-256: `0bb4d24b453f1f5f5a9fd0d6481a749f8fb2ebaea4a249b93919a93dde7d67bf`.

Jar SHA-256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

[report.json](evidence-final/report.json) contains exact commands, timings,
state counts, return codes, invariant names, and trace action sequences.
[freeze.json](evidence-final/freeze.json) hashes model/config/runner inputs
and records the Java/jar identity.
[archive.json](evidence-final/archive.json) hashes frozen inputs, reports,
and the gzip logs. The `log_sha256` fields hash original decompressed output.
All 40 logs were verified before compression; TLC scratch directories and
intermediate runs were removed. [source-snapshot.json](source-snapshot.json)
records inspected worktree source identity separately from the model inputs.

No runtime implementation, native testing, commits, or external publication
was performed. All new files are under `optimization-model/control-batch/`.
