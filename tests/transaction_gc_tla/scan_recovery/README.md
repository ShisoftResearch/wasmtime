# Scan-copy certificate increment

The existing `CopyCertificate.tla` and `CopySafe.cfg` are unchanged. This
increment adds a standalone snapshot runner, expected-outcome manifest and
named configurations. It contains no graph, mixed-record or receipt-rollover
protocol expansion and does not authorize a publisher/recovery/retirement
switch. Historical cache/directory models are not its implementation gate.

## Checked scope

One object has committed logical version 2 and a canonical ordinary origin.
Two successive GC copies preserve that origin and logical identity while
changing physical source. Original LP, predecessor proof and old data can retire
under abstract receipt permissions, then their slots advance generation and
are reused. Recovery can accept the surviving self-contained certificate
without dereferencing those retired predecessors. A complete uncommitted copy
is not eligible. An input flag representing conflicting ordinary origins must
produce an error, not admission. One publication may be rejected and one crash
may occur, including either unresolved acknowledgement outcome.

This is a fixed two-copy trajectory: four data slots, two copy-progress values
0..2, two certificate identities, generations 1/2, and one live identity. The
conflicting-history flag abstracts already-verified distinct ordinary origins;
it is not a transaction parser. Certificate fields are static semantic values
with named fault substitutions. Proof-set publication is an **atomic GC-LP
abstraction**. Progress counters represent durable bytes. The model does not
validate the proposed 264-byte codec, CRC implementation, actual flush/fence
instructions, provenance plumbing, graph tracing, mixed root/layout/undo
retention, physical prefix construction or receipt/progress rollover. Abstract
receipt flags are assumptions, not proofs of those remaining protocols.

## Results

Local frozen execution matched **18/18: 3 positive checks, 12 fault controls,
3 reachability witnesses**. Each positive check explored 2,015 distinct states
(2,654 generated), depth 25, with an empty queue. Local total was 10.368 seconds.
Parent independently matched 18/18 at
`~/.cache/wasmtime-gc-tlc/scan-copy-parent-18/report.json`.

Source hashes:

* Model: `70276c36182453394c8e12a4048753eb8494e02bfd41105f68e41ce657a118f4`
* CopySafe config: `986a39aa6b23ce822224adb6cd304dfe2060228fa57f08ff52a2b3bb560581c1`

Local evidence:
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-copy-increment-snapshot-final/`.
The report SHA-256 is
`2502d4154879e9788a10a8dcdbd717bfcb37ed6c09da46a6aee48501c67b56a7`;
the freeze SHA-256 is
`1dfd2a54e0a1a2ae3527aeec89f3efef0baf909739a4b9ed64f65efb5aa1d888`.

## Reproduce

From the persistent-gc worktree, choose a **new** output directory:

```sh
python3 tests/transaction_gc_tla/scan_recovery/check.py \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-copy-reproduce
```

The bootstrap captures every live model/configuration byte once, together with
the manifest, runner and jar. It hashes those bytes, writes an immutable
`inputs/` and `tools/` snapshot, and executes the captured runner. Every TLC
command uses that frozen model/config/jar, not a live repository path. Outputs
are outside git. `freeze.json` records the source and child command;
`report.json` records exact commands, Java/Python versions, hashes, logs, counts,
exit codes and elapsed time. A final check verifies snapshot contents unchanged.
Reused nonempty output is rejected; this was tested with exit 2 and unchanged
prior evidence. Only an exact named invariant violation with TLC exit 12 matches
a fault/witness. Parser errors, unrelated failures and timeouts cannot pass.
Use repeated `--check NAME` to select cases. A JVM heap setting is a tool-run
setting, not a proposed product working-buffer cap. TLC exhaustive search uses
fingerprints and is not a collision-free mathematical proof.

## Expected outcomes

### Positive checks

| Configuration | Expected outcome |
| --- | --- |
| CopySafe | Complete successfully |
| CopyLiveness | Complete successfully |
| ConflictingOrdinarySafe | Complete successfully |

### Fault controls

| Configuration | Expected outcome |
| --- | --- |
| EarlyPublish | PublishedCopyComplete |
| LostCanonicalOrigin | CanonicalOriginalStable |
| WrongPrevious | PreviousSourceExact |
| ChangedContent | LogicalContentStable |
| ChangedLayout | LogicalLayoutStable |
| ReadRetiredOrigin | RecoveryReadSafe |
| RequireOldProof | CleanRecoverySucceeds |
| AcceptUncommittedCopy | OnlyCommittedAdmission |
| IgnoreOrdinaryConflict | OrdinaryConflictRejected |
| ReuseLiveSource | CurrentSourceReadable |
| RetireWithoutReceipt | RetirementHasReceipt |
| LostAckAssumeAbsent | CurrentProofKept |

### Reachability witnesses

| Configuration | Expected outcome |
| --- | --- |
| WitnessIndependentRecovery | NoIndependentRecoveryWitness |
| WitnessLostAckCommit | NoLostAckCommitWitness |
| WitnessLostAckAbsent | NoLostAckAbsentWitness |

Witnesses deliberately negate desired reachable states and are not unsafe
controls. The independent-recovery witness requires removal and generation reuse
of both the original LP/source and predecessor proof/source. Lost-ack witnesses
cover committed and absent attempted publications. No runtime, Cargo, staging,
commit or root-runner edits accompany this increment.
