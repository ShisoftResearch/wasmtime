# Final TLC results

All 56 expectations matched: seven safe cases, 32 fault counterexamples, 17 reachability witnesses. Safe cases explored 37,516 distinct states in total.

| Case | Expected | Distinct states | Depth |
| --- | --- | ---: | ---: |
| SafeFull | Safe (exit 0, empty queue) | 3988 | 29 |
| SafeHead | Safe (exit 0, empty queue) | 3668 | 29 |
| SafeCached | Safe (exit 0, empty queue) | 3668 | 29 |
| SafeCached3 | Safe (exit 0, empty queue) | 13868 | 42 |
| SafeLegacyCleanPrimary | Safe (exit 0, empty queue) | 4468 | 29 |
| FaultHeadCarrier | Safety violated (exit 12) | 12 | 3 |
| FaultHeadNewHead | Safety violated (exit 12) | 12 | 3 |
| FaultCachedCarrier | Safety violated (exit 12) | 12 | 3 |
| FaultCachedNewHead | Safety violated (exit 12) | 12 | 3 |
| FaultCachedSeal | Safety violated (exit 12) | 12 | 3 |
| FaultCachedEnvelope | Safety violated (exit 12) | 12 | 3 |
| FaultHeadInventory | SemanticAgreement violated (exit 12) | 12 | 3 |
| FaultCachedInventory | SemanticAgreement violated (exit 12) | 12 | 3 |
| FaultLegacyPendingPrimary | Safety violated (exit 12) | 109 | 8 |
| FaultCarrierLog | Safety violated (exit 12) | 13 | 4 |
| FaultCarrierBody | Safety violated (exit 12) | 13 | 4 |
| FaultSealLog | Safety violated (exit 12) | 13 | 4 |
| FaultSealBody | Safety violated (exit 12) | 13 | 4 |
| FaultCopy | Safety violated (exit 12) | 13 | 4 |
| FaultResident | Safety violated (exit 12) | 13 | 4 |
| FaultUncovered | Safety violated (exit 12) | 13 | 4 |
| FaultBodyFirst | Safety violated (exit 12) | 13 | 4 |
| FaultSwapToken | Safety violated (exit 12) | 110 | 9 |
| FaultAdvanceOnError | Safety violated (exit 12) | 26 | 6 |
| FaultTornInventory | Safety violated (exit 12) | 287 | 14 |
| FaultSkipFence | Safety violated (exit 12) | 49 | 7 |
| FaultGap | Safety violated (exit 12) | 43 | 5 |
| FaultCrashReuse | Safety violated (exit 12) | 13 | 3 |
| FaultBacking | Safety violated (exit 12) | 40 | 5 |
| FaultPermit | Safety violated (exit 12) | 40 | 5 |
| FaultSession | Safety violated (exit 12) | 40 | 5 |
| FaultOwner | Safety violated (exit 12) | 40 | 5 |
| FaultGeneration | Safety violated (exit 12) | 40 | 5 |
| FaultLease | Safety violated (exit 12) | 19 | 4 |
| WitnessComplete | NoCompletion violated (exit 12) | 256 | 14 |
| WitnessRetry | NoRetry violated (exit 12) | 36 | 7 |
| WitnessTornRetry | NoTornRetry violated (exit 12) | 221 | 13 |
| WitnessUniformRetry | NoUniformRetry violated (exit 12) | 36 | 7 |
| WitnessPendingRefusal | NoPendingRefusal violated (exit 12) | 93 | 8 |
| WitnessLostAckRetry | NoLostAckRetry violated (exit 12) | 55 | 8 |
| WitnessLeaseProgress | NoLeaseProgress violated (exit 12) | 909 | 18 |
| WitnessTailProgress | NoTailProgress violated (exit 12) | 983 | 19 |
| WitnessTornReject | NoTornReject violated (exit 12) | 232 | 13 |
| WitnessFreshRecovery | NoFreshRecovery violated (exit 12) | 12 | 3 |
| WitnessQuarantine | NoQuarantine violated (exit 12) | 33 | 7 |
| WitnessRegistryFailure | NoRegistryFailure violated (exit 12) | 33 | 7 |
| WitnessZeroBudget | NoZeroPoll violated (exit 12) | 3 | 2 |
| WitnessHarmlessProgress | NoHarmlessProgress violated (exit 12) | 386 | 15 |
| WitnessTwoErrors | NoTwoErrors violated (exit 12) | 183 | 11 |
| SafePreparation2 | Safe (exit 0, empty queue) | 784 | 5 |
| SafePreparation3 | Safe (exit 0, empty queue) | 7072 | 5 |
| FaultPreparationWriteBetween | Equivalent violated (exit 12) | 1041 | 6 |
| FaultPreparationWrongScope | Equivalent violated (exit 12) | 1041 | 6 |
| FaultPreparationLogOnly | Equivalent violated (exit 12) | 681 | 5 |
| WitnessPreparationReuse | NoUsefulReuse violated (exit 12) | 745 | 5 |
| WitnessPreparationReject | NoInitialReject violated (exit 12) | 233 | 2 |

Fault cases deliberately weaken assumptions/checks. Witness cases negate reachability targets; their violations establish reachability, not liveness.

The first 49 cases concern retirement authority; the final seven concern same-call preparation inventory reuse. Full compressed logs, exact commands, model inputs, runtime snapshots and hashes are in `evidence-final/`.
