# Canonical TLC results

All 32 outcomes matched: 5 exhaustive bounded safety runs, 13 negative mutants, and 14 reachability witnesses. The safe runs exit 0 with empty queues. Every mutant/witness exits 12 with the named invariant violation. These are finite-state checks, not native runtime or hardware qualification.

Frozen receipt SHA-256: `687b47477062a33a00743a7fff51b30d312f050a9b6551be0e72da0ed059badb`.

Exact commands, Java/jar details, source/config hashes and log hashes: [receipt.json](evidence/final/receipt.json). Final runtime-source baseline: `19e61eb2c9e9755090fd7dffa9d116f437dd069f`.

| Case | Kind | Exit | Generated | Distinct | Queue | Violated invariant |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| [core-small](evidence/final/core-small.log) | safe | 0 | 16,422 | 4,829 | 0 | none |
| [core-table](evidence/final/core-table.log) | safe | 0 | 2 | 1 | 0 | none |
| [core-three](evidence/final/core-three.log) | safe | 0 | 59,664 | 19,699 | 0 | none |
| [core-two-crashes](evidence/final/core-two-crashes.log) | safe | 0 | 3,764 | 1,393 | 0 | none |
| [gc-mutant-active-hop](evidence/final/gc-mutant-active-hop.log) | negative | 12 | 467 | 193 | 64 | PinnedAlive |
| [gc-mutant-alias](evidence/final/gc-mutant-alias.log) | negative | 12 | 92 | 47 | 25 | AliasAlive |
| [gc-mutant-e-live](evidence/final/gc-mutant-e-live.log) | negative | 12 | 2 | 2 | 0 | EView |
| [gc-mutant-e-retire](evidence/final/gc-mutant-e-retire.log) | negative | 12 | 98 | 50 | 26 | EView |
| [gc-mutant-generation](evidence/final/gc-mutant-generation.log) | negative | 12 | 323 | 132 | 53 | RejectStale |
| [gc-mutant-no-checkpoint](evidence/final/gc-mutant-no-checkpoint.log) | negative | 12 | 311 | 143 | 59 | PathAlive |
| [gc-safe](evidence/final/gc-safe.log) | safe | 0 | 1,134 | 388 | 0 | none |
| [mutant-early-abort](evidence/final/mutant-early-abort.log) | negative | 12 | 428 | 218 | 103 | NoFork |
| [mutant-early-seal](evidence/final/mutant-early-seal.log) | negative | 12 | 91 | 51 | 23 | DurableClosure |
| [mutant-fork](evidence/final/mutant-fork.log) | negative | 12 | 1,198 | 532 | 177 | NoFork |
| [mutant-mixed-pair](evidence/final/mutant-mixed-pair.log) | negative | 12 | 177 | 95 | 43 | AtomicPair |
| [mutant-no-backward](evidence/final/mutant-no-backward.log) | negative | 12 | 42 | 27 | 14 | ReadAgreement |
| [mutant-stop-aborted](evidence/final/mutant-stop-aborted.log) | negative | 12 | 4,284 | 1,662 | 406 | ReadAgreement |
| [mutant-trust-cells](evidence/final/mutant-trust-cells.log) | negative | 12 | 775 | 369 | 131 | ReadAgreement |
| [witness-abort-middle](evidence/final/witness-abort-middle.log) | witness | 12 | 5,680 | 2,110 | 460 | WitnessAbsent |
| [witness-conflict](evidence/final/witness-conflict.log) | witness | 12 | 1,183 | 524 | 173 | WitnessAbsent |
| [witness-gc-e-frozen](evidence/final/witness-gc-e-frozen.log) | witness | 12 | 2 | 2 | 0 | WitnessAbsent |
| [witness-gc-hop-append](evidence/final/witness-gc-hop-append.log) | witness | 12 | 258 | 119 | 49 | WitnessAbsent |
| [witness-gc-old-alias](evidence/final/witness-gc-old-alias.log) | witness | 12 | 163 | 78 | 36 | WitnessAbsent |
| [witness-gc-reuse-recover](evidence/final/witness-gc-reuse-recover.log) | witness | 12 | 658 | 256 | 59 | WitnessAbsent |
| [witness-read-new](evidence/final/witness-read-new.log) | witness | 12 | 509 | 245 | 89 | WitnessAbsent |
| [witness-read-old](evidence/final/witness-read-old.log) | witness | 12 | 509 | 245 | 89 | WitnessAbsent |
| [witness-recovery-alias](evidence/final/witness-recovery-alias.log) | witness | 12 | 835 | 383 | 133 | WitnessAbsent |
| [witness-recovery-no-flush](evidence/final/witness-recovery-no-flush.log) | witness | 12 | 835 | 383 | 133 | WitnessAbsent |
| [witness-table-empty](evidence/final/witness-table-empty.log) | witness | 12 | not reported | not reported | not reported | WitnessAbsent |
| [witness-three-versions](evidence/final/witness-three-versions.log) | witness | 12 | 27,728 | 10,863 | 2,175 | WitnessAbsent |
| [witness-two-commits](evidence/final/witness-two-commits.log) | witness | 12 | 8,811 | 3,020 | 517 | WitnessAbsent |
| [witness-two-recoveries](evidence/final/witness-two-recoveries.log) | witness | 12 | 2,704 | 1,102 | 142 | WitnessAbsent |

`witness-table-empty` violates `WitnessAbsent` in the initial state; TLC prints that state but no generated/distinct/queue summary. Its count fields are deliberately null in the receipt. The separate safe table run exhausts exactly one distinct state.

## What each negative mutant rejects

| Mutant | Rejected behavior |
| --- | --- |
| `mutant-fork` | Use a predecessor captured before the gate; an abort leaves a durable successor that a second writer forks. |
| `mutant-early-abort` | Release the gate with durable but uninstalled bodies; later predecessor reuse forks recovery authority. |
| `mutant-stop-aborted` | Stop walking at an aborted body and miss a later committed successor. |
| `mutant-no-backward` | Omit predecessor traversal; an old snapshot cannot read from a newer alias. |
| `mutant-trust-cells` | Recover from independently persisted/stale cells instead of immutable predecessor authority. |
| `mutant-early-seal` | Commit a multiobject transaction before all member bodies are durable. |
| `mutant-mixed-pair` | The same early seal makes a two-object read return mixed outcomes. |
| `gc-mutant-e-live` | Frozen E walks the live successor set after append. |
| `gc-mutant-active-hop` | Reclaim an intermediate while a stepwise reader holds it. |
| `gc-mutant-alias` | Reclaim a version still named by an admitted alias. |
| `gc-mutant-e-retire` | Reclaim a physical version still held by E. |
| `gc-mutant-generation` | Admit an old physical word after its location is reused at a new generation. |
| `gc-mutant-no-checkpoint` | Shorten and retire ancestry without replacement recovery authority; crash repair resurrects a dangling path. |

Witness traces cover new reads through old aliases, old reads through new aliases, aborted-middle/later-commit traversal, three prepared versions with committed/aborted/committed outcomes, conflict rejection, two commits, restart alias reads without cell flushing, recoveries at both timestamps 1 and 2, frozen E after append, a read overlapping append, GC preserving an old alias, and reuse plus recovery. The GC alias witness checks the surviving path after shortening; it is not a proof of complete alias discovery.

## Development history

- The first SANY invocation exited 150 due to an incorrectly scoped nested quantifier (`Unknown operator: o`, original line 131). The raw log was overwritten by the first retry before the runner existed; the captured diagnostic is preserved in [dev-sany-error.captured.log](evidence/dev-sany-error.captured.log). This is recorded as a development failure, never a passing check.
- [dev-small.log](evidence/dev-small.log) and `dev-mutant-*.log` retain the first successful two-object run and five initial counterexamples.
- [core-iteration/receipt.json](evidence/core-iteration/receipt.json) records 4,421 / 16,861 distinct-state safety runs, all seven core mutants and the first selected witnesses.
- [retention-iteration/receipt.json](evidence/retention-iteration/receipt.json) adds recovery-history tracking: 4,829 / 19,699 / 1,393 core states, the two-recovery witness, and the initial 307-state retention model with six negative mutants.
- The canonical retention model records whether append occurred during the active read, strengthening the interleaving witness; its safe count is 388. Earlier 307-state results are historical, not the final count.
- Historical receipts hash their then-current inputs, but historical source snapshots were not archived. Use the final receipt/top-level sources for exact reproduction. All extant iteration logs remain. Generated state databases/trace source were removed; log counterexample traces are retained.

No runtime edits or acceptance claim follow from any of these results. Human source review and subsequent native implementation/qualification are separate work.
