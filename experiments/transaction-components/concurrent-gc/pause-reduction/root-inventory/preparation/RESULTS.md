# Outcomes

12/12 expected outcomes matched: four safe, four expected faults, four reachability witnesses. No runtime tests were run by this lane.

| Case | Kind | Distinct states | Expected violation |
| --- | --- | ---: | --- |
| SafeOne | safe | 50 | None; exhausted |
| SafeMany | safe | 25 | None; exhausted |
| SafeUnbounded | safe | 16 | None; exhausted |
| SafeClosedFallback | safe | 4 | None; exhausted |
| FaultFallthrough | fault | 7 | HandoffFresh |
| FaultMissingHandoff | fault | 22 | HandoffFresh |
| FaultSkipLarge | fault | 9 | HandoffFresh |
| FaultSkipCapture | fault | 5 | CaptureFresh |
| WitnessOmittedPrep | witness | 45 | NotWitness |
| WitnessRootChange | witness | 47 | NotWitness |
| WitnessLargeFresh | witness | 15 | NotWitness |
| WitnessClosedReuse | witness | 3 | NotWitness |

Astra independently reviewed the model, native phase boundary and frozen input equality; no concrete mismatch found. The closed-fallback case assumes a correctly established frozen root inventory; errors/retries and native enumeration completeness are imported obligations.
