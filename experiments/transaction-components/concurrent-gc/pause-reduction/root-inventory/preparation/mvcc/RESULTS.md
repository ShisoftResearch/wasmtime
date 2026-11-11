# TLC results

All 19 outcomes matched; frozen inputs and decompressed log hashes verified.

| Case | Kind | Outcome | Distinct states |
|---|---|---|---|
| SafeGather | safe | pass | 56 |
| SafePrepare | safe | pass | 42 |
| SafeHandoff | safe | pass | 28 |
| SafeMany | safe | pass | 24 |
| SafeUnbounded | safe | pass | 24 |
| SafeFallback | safe | pass | 10 |
| SafeSnapshot | safe | pass | 46 |
| SafePending | safe | pass | 46 |
| SafeRecovery | safe | pass | 48 |
| FaultFallthrough | fault | MutableFull | 12 |
| FaultBarrier | fault | Fenced | 5 |
| FaultHandoffSkip | fault | MutableFull | 8 |
| FaultFallbackSkip | fault | PrivateScoped | 2 |
| FaultRecoverySkip | fault | PrivateScoped | 4 |
| FaultConflateTrace | fault | PreparationNotTrace | 4 |
| WitnessSkipThenFull | witness | NotWitness | 36 |
| WitnessLateVersion | witness | NotWitness | 38 |
| WitnessReadOnlyProgress | witness | NotWitness | 39 |
| WitnessFallbackFull | witness | NotWitness | 6 |
