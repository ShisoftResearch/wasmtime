# Final results: GO

Final run: 2026-11-10. All 28 cases matched their specified outcome.

Inspected repository HEAD: `2ed0c13d2a52998f804a88dac6fe9d530154308b`. Source snapshots and hashes are in `evidence-final`; the GO applies to those source bytes.

| Case | Expected result | Generated / distinct states | Outcome |
| --- | --- | --- | --- |
| SafeInventory2 | Exhaustive, no violation | 1175 / 979 | matched |
| SafeInventory3 | Exhaustive, no violation | 21938 / 19194 | matched |
| SafeInventory4 | Exhaustive, no violation | 383964 / 345548 | matched |
| FaultInventorySubstitution | ProjectionSound (expected counterexample) | 791 / 791 | matched |
| WitnessDataRejected | WitnessDataRejected (expected counterexample) | 796 / 796 | matched |
| WitnessSpan | WitnessSpan (expected counterexample) | 769 / 769 | matched |
| SafeProtocol | Exhaustive, no violation | 53545 / 41913 | matched |
| FaultPosition | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultLP | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultEnvelope | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultReceiptCurrent | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultReceiptMatch | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultMissingReceipt | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultLostAck | Equivalence (expected counterexample) | 17 / 17 | matched |
| FaultFullInventory | Equivalence (expected counterexample) | 10 / 10 | matched |
| FaultFallback | Equivalence (expected counterexample) | 12 / 12 | matched |
| FaultBarrier | Equivalence (expected counterexample) | 9 / 9 | matched |
| FaultErrorSlot | Retention (expected counterexample) | 9 / 9 | matched |
| FaultRetirement | RetirementOrder (expected counterexample) | 16 / 16 | matched |
| FaultPending | PendingOrder (expected counterexample) | 16 / 16 | matched |
| WitnessAck | WitnessAck (expected counterexample) | 14 / 14 | matched |
| WitnessLost | WitnessLost (expected counterexample) | 21 / 19 | matched |
| WitnessUnstable | WitnessUnstable (expected counterexample) | 7 / 7 | matched |
| WitnessCorruptHead | WitnessCorruptHead (expected counterexample) | 9 / 9 | matched |
| WitnessProvisional | WitnessProvisional (expected counterexample) | 21 / 19 | matched |
| WitnessInventoryReject | WitnessInventoryReject (expected counterexample) | 8 / 8 | matched |
| WitnessRetire | WitnessRetire (expected counterexample) | 18 / 17 | matched |
| WitnessCrash | WitnessCrash (expected counterexample) | 16 / 16 | matched |

Witness invariants are negated reachability predicates: their deliberate violation proves the named behavior is reachable. Fault violations demonstrate the checks are consequential; they are not failures of the safe candidate.

The runtime correspondence is:

| Frozen source | Relevant location | Model obligation |
| --- | --- | --- |
| `block_region/control_reservation.rs` | `verify_finish`, lines 1117–1233 | Gates, reserved LP, full envelope, acknowledged receipt, take-on-success |
| `block_region/control_reservation.rs` | `stabilize_final_seal`, line 1263 onward | Exact lost-ack stabilization before durable acceptance |
| `block_region/append_receipt.rs` | `validate_current`, lines 89–158 | Actual mapping, terminal linkage/count, identity, current preimage |
| `recovery/control/attempts.rs` | cursor lines 179–359; bootstrap line 365 onward | Same maintenance log projection, attempt validation, no data bootstrap |
| `recovery/control/inventory.rs` | `scan`, lines 127–263 | Extent traversal and full physical inventory |
| `recovery/control.rs` | `read_envelope`; seal cursor | Latest committed serial, poisoned scans, no body fallback |
| `recovery/control/semantic.rs` | retained seal line 234; `read_selected` line 261 onward | One unchanged semantic proof retains the selected seal |
| `block_region/append_policy/capture/installation.rs` | `commit_with_runtime`, line 122 onward | All-participant installation before releasing pending exclusion |

The source-level argument and exact proposed adapter are in [README.md](README.md). No native implementation is part of this archive.

TLC: 2.19, 08 August 2024, revision 5a47802.

TLC jar SHA-256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

Java:

```text
openjdk version "25.0.5.0.3" 2026-10-24
OpenJDK Runtime Environment (build 25.0.5.0.3+1-1-26.04.1-Ubuntu)
OpenJDK 64-Bit Server VM (build 25.0.5.0.3+1-1-26.04.1-Ubuntu, mixed mode, sharing)
```

Verification before packaging: every evidence SHA-256, every decompressed TLC-log SHA-256, all frozen inputs, exact named counterexamples, and the final archive contents were checked.
