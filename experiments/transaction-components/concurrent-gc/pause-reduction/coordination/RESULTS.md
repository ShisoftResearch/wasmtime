# Checked outcomes

All 38 expected outcomes matched. Frozen inputs and full-log hashes were reverified. No Cargo/native tests were run by this lane.

Counts: {'safe': 9, 'fault': 17, 'witness': 12}

| Case | Class | Distinct states | Expected violation |
| --- | --- | ---: | --- |
| SafeClosing | safe | 2709 | None; exhausted |
| FaultIgnoreCommit | fault | 116 | FreshApplication |
| FaultIgnoreAuthority | fault | 157 | FreshApplication |
| FaultIgnoreBacking | fault | 159 | FreshApplication |
| FaultEarlyInstall | fault | 16 | CurrentPreserved |
| FaultInstallStale | fault | 116 | CurrentPreserved |
| FaultGap | fault | 655 | FinalExact |
| FaultOpenPostmark | fault | 342 | RetirementFenced |
| FaultIgnoreRoots | fault | 547 | RootCoverage |
| FaultEarlyRetire | fault | 10 | NoEarlyRetire |
| WitnessOverlap | witness | 1838 | NotWitness |
| WitnessRetry | witness | 1838 | NotWitness |
| WitnessFallback | witness | 2568 | NotWitness |
| WitnessHostReject | witness | 160 | NotWitness |
| WitnessNewAllocation | witness | 1998 | NotWitness |
| WitnessTwoExtraChanges | witness | 2162 | NotWitness |
| SafeTraceOwned | safe | 9 | None; exhausted |
| SafeTraceRecovery | safe | 3 | None; exhausted |
| SafeTraceSnapshot | safe | 10 | None; exhausted |
| SafeTracePending | safe | 10 | None; exhausted |
| FaultRecoverySkip | fault | 2 | OwnedRoute |
| FaultDropBarrier | fault | 2 | NoActiveAdmission |
| FaultClearDuringTrace | fault | 4 | HistoryPreserved |
| FaultCrossBoundary | fault | 8 | DestructiveRebased |
| WitnessSkipThenFull | witness | 9 | NotWitness |
| WitnessWaitSnapshot | witness | 6 | NotWitness |
| WitnessRecoveryFull | witness | 3 | NotWitness |
| SafeInventoryGenesisFresh | safe | 2 | None; exhausted |
| SafeInventoryGenesisSaved | safe | 2 | None; exhausted |
| SafeInventorySelectedFresh | safe | 2 | None; exhausted |
| SafeInventorySelectedSaved | safe | 2 | None; exhausted |
| FaultInventoryCurrentForSaved | fault | 2 | SavedBoundaryRespected |
| FaultInventoryFirstCommit | fault | 2 | FactoryEquivalent |
| FaultInventoryAdmitPending | fault | 2 | FactoryEquivalent |
| FaultInventoryCollapseRegion | fault | 2 | FactoryEquivalent |
| WitnessInventoryCarried | witness | 2 | NotWitness |
| WitnessInventoryLatestAndBorn | witness | 2 | NotWitness |
| WitnessInventorySavedDiffers | witness | 2 | NotWitness |

SafeClosing: 2709 distinct states. TraceAdmission is a deliberately small phase/capability model; FreshInventory is a bounded selection lemma, not a native parser.

Captured run HEAD: c8f69772c10b3ac07a12722aa4f80586653b1689
TLC JAR SHA256: 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
