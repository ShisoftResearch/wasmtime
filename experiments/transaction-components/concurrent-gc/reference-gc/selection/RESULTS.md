# TLC outcomes

17/17 matched:4 safe,7 faults,6 witnesses.

| Case | Outcome | Distinct states |
|---|---|---|
| SafeThreeKinds | pass | 864 |
| SafeComplete | pass | 288 |
| SafeIncomplete | pass | 576 |
| SafeUnknownByte | pass | 864 |
| FaultBoolCollapse | ExactOrigin | 364 |
| FaultIgnoreMarker | ExactOrigin | 362 |
| FaultLegacyReference0 | ExactOrigin | 364 |
| FaultReferenceShape | ImportedShape | 108 |
| FaultCompleteReferenceInterleave | ReferenceExclusive | 120 |
| FaultOldBooleanCeiling | AcceptValid | 84 |
| FaultClosingDropsKind | RewritePreservesKind | 79 |
| WitnessReferenceComplete | NotWitness | 84 |
| WitnessReferencePartial | NotWitness | 96 |
| WitnessParallelPartial | NotWitness | 92 |
| WitnessRetainedCursor | NotWitness | 316 |
| WitnessTamperRejected | NotWitness | 362 |
| WitnessRewriteReference | NotWitness | 375 |
