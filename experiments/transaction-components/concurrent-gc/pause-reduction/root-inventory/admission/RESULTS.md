# TLC outcomes

14/14 matched: 3 safe, 5 faults, 6 witnesses.

| Case | Outcome | Distinct states |
|---|---|---|
| SafeOffsetClosed | pass | 6335 |
| SafeOffsetOpen | pass | 6335 |
| SafeTable | pass | 8963 |
| FaultSwallow | FailClosed | 2048 |
| FaultBeforePermit | PermitReads | 1760 |
| FaultUserPermitClosed | NoSpuriousUserFailure | 1172 |
| FaultForeignInventory | TypedInventory | 1654 |
| FaultCacheBeforeCanonical | SuccessCache | 2048 |
| WitnessClosedSuccess | NotWitness | 3177 |
| WitnessAbortPersistent | NotWitness | 1172 |
| WitnessDedup | NotWitness | 4262 |
| WitnessOmitNonobjects | NotWitness | 2054 |
| WitnessDistinct | NotWitness | 6312 |
| WitnessNormalizeAbort | NotWitness | 2048 |
