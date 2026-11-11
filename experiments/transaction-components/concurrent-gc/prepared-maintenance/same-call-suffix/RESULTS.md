# Checked outcomes

Current completed runs: 67/67 expected outcomes matched. These are bounded model checks, not native tests or performance measurements.

## SameCallSuffix

{'safe': 13, 'fault': 30, 'witness': 17}

| Case | Kind | Distinct states | Expected violation |
| --- | --- | ---: | --- |
| SafeSelected | safe | 65 | None; exhausted |
| SafeGenesis | safe | 65 | None; exhausted |
| SafeEmptyRegion | safe | 50 | None; exhausted |
| SafeBadSuffix | safe | 14 | None; exhausted |
| SafeBadHead | safe | 14 | None; exhausted |
| SafeJoinError | safe | 14 | None; exhausted |
| SafeBadPhysical | safe | 29 | None; exhausted |
| SafeSynthetic | safe | 65 | None; exhausted |
| SafeMissingObservation | safe | 65 | None; exhausted |
| SafeGeneric | safe | 65 | None; exhausted |
| SafeValidateAbsent | safe | 65 | None; exhausted |
| FaultFinalEntry | fault | 60 | ExactEndpoints |
| FaultWrongGeneration | fault | 60 | ExactEndpoints |
| FaultCountAsPosition | fault | 60 | ExactEndpoints |
| FaultAppendTail | fault | 60 | ExactEndpoints |
| FaultCountFiltered | fault | 60 | ExactEndpoints |
| FaultSeedBaseline | fault | 60 | ExactEndpoints |
| FaultCollapseRegion | fault | 60 | ExactEndpoints |
| FaultRebaseBlock | fault | 60 | ExactEndpoints |
| FaultOmitEmptyNames | fault | 60 | ExactNames |
| FaultOmitDischarged | fault | 60 | ExactNames |
| FaultInventAnonymous | fault | 60 | ExactNames |
| FaultDropEmptyRegion | fault | 45 | ExactCohort |
| FaultForgetAnonymous | fault | 60 | FrontierPreserved |
| FaultMissingIsNone | fault | 60 | ExactEndpoints |
| FaultCrossCall | fault | 32 | FreshOnly |
| FaultIgnoreFrontier | fault | 31 | FreshOnly |
| FaultIgnoreAuthority | fault | 33 | FreshOnly |
| FaultIgnoreBacking | fault | 33 | FreshOnly |
| FaultIgnoreCohort | fault | 31 | FreshOnly |
| FaultIgnorePermit | fault | 34 | FreshOnly |
| FaultTrustCallback | fault | 35 | FreshOnly |
| FaultAfterCheck | fault | 41 | FreshOnly |
| FaultPartialRecovery | fault | 37 | SuccessfulRecoveryOnly |
| FaultIgnoreRecoveryError | fault | 30 | SuccessfulRecoveryOnly |
| FaultSyntheticReuse | fault | 30 | AuthenticOnly |
| FaultGenericReuse | fault | 30 | ScopedOnly |
| FaultSkipPhysical | fault | 60 | PreflightPreserved |
| FaultValidateReuse | fault | 60 | SavedBoundaryChecked |
| WitnessReuse | witness | 60 | NotWitness |
| WitnessGenesisDataOnly | witness | 60 | NotWitness |
| WitnessProvisionalTail | witness | 60 | NotWitness |
| WitnessDischarged | witness | 60 | NotWitness |
| WitnessRegionalIdentity | witness | 60 | NotWitness |
| WitnessEmptyRegion | witness | 45 | NotWitness |
| WitnessStaleFallback | witness | 61 | NotWitness |
| WitnessMissingFallback | witness | 60 | NotWitness |
| WitnessSyntheticFallback | witness | 60 | NotWitness |
| WitnessGenericFallback | witness | 60 | NotWitness |
| WitnessValidateReplay | witness | 60 | NotWitness |
| WitnessBadSuffix | witness | 14 | NotWitness |
| WitnessBadPhysical | witness | 22 | NotWitness |
| WitnessNonobjectFreeCommit | witness | 60 | NotWitness |
| SafeConflictingObservation | safe | 65 | None; exhausted |
| SafePartialRescan | safe | 65 | None; exhausted |
| FaultFirstCommitOnly | fault | 60 | ExactEndpoints |
| FaultKeepConflictingObservation | fault | 60 | ExactEndpoints |
| WitnessLastCommit | witness | 60 | NotWitness |
| WitnessConflictFallback | witness | 60 | NotWitness |
| WitnessPartialRescanFallback | witness | 60 | NotWitness |

Observed HEAD: 4d561fab4188ac5440123abf4bf229e643534e42
Jar SHA256: 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88

## regional-merge

{'safe': 1, 'fault': 3, 'witness': 3}

| Case | Kind | Distinct states | Expected violation |
| --- | --- | ---: | --- |
| SafeMerge | safe | 1093 | None; exhausted |
| FaultResurrect | fault | 16 | DisabledAbsorbing |
| FaultLastWins | fault | 16 | DisabledAbsorbing |
| FaultSkipEmptyGroups | fault | 8 | ExactMerge |
| WitnessConflictThenRepeat | witness | 193 | NotWitness |
| WitnessNoneThenValid | witness | 16 | NotWitness |
| WitnessEqualEmptyGroups | witness | 42 | NotWitness |

Observed HEAD: 4d561fab4188ac5440123abf4bf229e643534e42
Jar SHA256: 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
