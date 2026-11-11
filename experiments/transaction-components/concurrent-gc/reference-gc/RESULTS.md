# TLC outcomes

22/22 matched: 8 safe, 8 expected faults, 6 witnesses.

| Case | Outcome | Distinct states |
|---|---|---|
| SafeTableCycle | pass | 153 |
| SafeOffsetCycle | pass | 153 |
| SafeNullOnly | pass | 85 |
| SafeDanglingEdge | pass | 28 |
| SafeDanglingRoot | pass | 6 |
| SafeSourceErrors | pass | 193 |
| SafeRejectBounded | pass | 2 |
| SafeRejectInterleave | pass | 2 |
| FaultEarlyTrace | CompletedClosure | 18 |
| FaultFinishPartial | CompletedClosure | 46 |
| FaultReusePartial | CompletedClosure | 76 |
| FaultAdmitApplication | LiveSafe | 127 |
| FaultFreeBeforeComplete | ReclaimAuthority | 39 |
| FaultSkipDangling | CompletedClosure | 50 |
| FaultArtificialHold | NoArtificialHold | 91 |
| FaultAcceptBounded | RejectUnsupported | 2 |
| WitnessCycleDone | NotWitness | 91 |
| WitnessPartialRetrace | NotWitness | 153 |
| WitnessSourceAbort | NotWitness | 3 |
| WitnessDeadFreed | NotWitness | 91 |
| WitnessRelease | NotWitness | 91 |
| WitnessNullOnly | NotWitness | 72 |
