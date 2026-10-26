# Persistent GC protocol checks

The revised [GC design](../../docs/shisoft/2026-10-21-transactional-gc-meeting-design.md)
was checked with TLC before starting its runtime implementation on 2026-10-23.
These models check core protocols independently. They are not a refinement proof
of the Rust implementation, a proof of the protocols' composition, or evidence
of terabyte-scale performance.

## Reproduce

Install Java and the TLA+ `tla2tools.jar`, then run from the worktree:

```sh
python3 tests/transaction_gc_tla/check.py --jar /path/to/tla2tools.jar
```

The runner also accepts `TLA2TOOLS` or defaults to
`~/.local/lib/tla2tools.jar`. Each process has a 1 GiB Java heap and two TLC
workers by default. Use `--suite progress`, `--suite checkpoint`,
`--suite relocation`, or `--suite directory_checkpoint` for a subset.
`--timeout` limits each configuration;
timeouts are failures, not successful checks. Logs, counterexamples, commands,
source hashes, state counts, and `report.json` go to a temporary directory or
the supplied `--output-dir`. No simulator, depth cutoff, or symmetry reduction
is used. Positive configurations exhaust their reachable finite state spaces;
negative configurations stop at an expected counterexample.

`checks.json` in each suite specifies the expected result. An unsafe variant
passes the runner only if TLC reports its named invariant violation, or its
expected temporal-property violation. Parse errors, evaluation errors, and
unrelated crashes are not accepted as negative-control successes.

## Gate results

The October 23 gate matched all **31 configuration expectations**: **10 positive exhaustive checks**
and **21 intentional negative controls**. The runs used TLC 2.19 (2024-08-08,
revision `5a47802`) and OpenJDK 25.0.4.1. The jar SHA-256 was
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

| Positive check | Distinct reachable states |
| --- | ---: |
| Progress safety | 33,672 |
| Progress liveness, including unreachable objects | 51,008 |
| Checkpoint safety | 853 |
| Checkpoint liveness | 411 |
| Committed replay-cut safety | 7,472 |
| Committed replay-cut liveness | 194 |
| Relocation safety with an interfering update | 672 |
| Quiescent relocation | 244 |
| Relocation progress | 65 |
| Generation-safe address reuse | 45 |

The coordinator's initial report is
`/tmp/transaction-gc-tlc-gate/report.json`. The final progress suite supersedes
its progress entries in `/tmp/transaction-gc-tlc-progress-final/report.json`.
Model/config hashes were checked against these reports before runtime edits
were authorized. Per-suite READMEs also record independent runs. Unsafe-trace
prefix counts can differ with worker scheduling; their expected violations
must agree.

The October 24 directory-checkpoint gate adds **16 matched expectations**:
two positive exhaustive checks (safety and fair finite-crash liveness, each
394,110 distinct states) and fourteen named negative controls. The coordinator
independently ran these before authorizing that increment's runtime edits;
its report is `/tmp/transaction-gc-directory-tlc-gate/report.json`. The combined
suite at that point had **47 expectations: twelve positive and thirty-five negative**.
See [the new model's bounds and assumptions](directory_checkpoint/README.md).

Review then exposed a replacement-checkpoint obligation: completed marking does
not authorize freeing an object source still named by the previous checkpoint.
A separate two-generation model added four matched checks before the changed
runtime phase order was authorized. Safety and finite-crash liveness each
exhausted 62 distinct states; both negative controls produced the required
`CrashBaseReadable` violation. Independent coordinator evidence is in
`/tmp/transaction-gc-replacement-parent/report.json`. The combined suite has
**51 expectations: fourteen positive and thirty-seven negative**.

## Protocol obligations carried into implementation

| Model | Required runtime behavior |
| --- | --- |
| [Progress](progress/README.md) | Commit child discoveries with the scan cursor/completion that depends on them; reconstruct pending work; resolve uncertain commits before advancing; replay duplicates idempotently. |
| [Checkpoints](checkpoint/README.md) | Persist immutable page/index dependencies before manifest publication; retain shared unchanged pages and log-derived sources until a published replacement covers them; never treat a missing page as empty. |
| [Committed cuts](checkpoint/README.md) | Advance recovery positions only across resolved committed boundaries; publish derived information with its covered frontier before deleting source logs/images/layouts. |
| [Relocation](relocation/README.md) | Persist the complete copy, conditionally publish against the expected source, preserve logical identity/version/time, wait for all pins, and durably advance generations before reuse. |
| [Directory checkpoint](directory_checkpoint/README.md) | Publish a complete object base with exact closed transaction cuts; replay newer application and relocation tails; skip covered object payloads before reading reclaimed storage; retain nonobject history, boundary blocks, and allocation high-water state. |

The insufficient-budget control demonstrates that fair scheduling alone does
not guarantee progress when one operation cannot fit. Runtime validation or
reservation must ensure enough room for a source, newly discovered target, and
the affected index paths. The unfair-relocation control similarly makes the
maintenance scheduling assumption explicit. These are deliberately unsafe
variants, not claims of observed failures in the safe Rust path.

## Limits of the check

The progress model covers all 256 fixed-root graphs allowed by its three-node,
four-edge-slot shape. It abstracts persistent pages into atomic progress state
and bounds dirty touches/deltas, not all runtime allocations. Checkpoints model
three generations of a small shared dependency graph. Replay cuts model two
streams with finite transaction slots; they do not prove a general cross-stream
snapshot algorithm. Relocation models one object, two versions, partial copies,
fixed initial pins, and at most two crashes. Some safety models allow arbitrarily
repeated crashes without growing the state space.

Liveness assumes the fairness and failure conditions in each configuration;
it does not promise reclamation while a reader pins storage forever, storage
never commits, or crashes repeatedly prevent progress. Atomic durable publication
and correct persistence primitives are interface assumptions. Real CRC handling,
serialization, resource exhaustion, page-cache implementation, dynamic pin
admission, and file/device behavior require Rust tests and fault injection.

Keep these models as regression specifications. If an implementation changes a
publication boundary or dependency rule, update the relevant model and repeat
its positive and negative checks before relying on the new behavior.
