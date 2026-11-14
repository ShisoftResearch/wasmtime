# Registered snapshot physical helper measurements

CPU 14; five repetitions for bare timing cohorts. Median [min, max], ns/operation.
Batch scope excludes admission/scope setup and project preselection. Outer totals retain that work.
Counts timings are diagnostic. These are separate helpers, not additive costs or complete Wasm permission/CC reads.

| Operation | History | Selection | Batch ns/op | Outer ns/op |
| --- | ---: | --- | ---: | ---: |
| resolve | 8 | current | 246.81 [228.95, 260.21] | 246.87 [228.99, 260.28] |
| resolve | 8 | old | 245.18 [225.40, 268.39] | 245.23 [225.46, 268.45] |
| project | 8 | current | 44.64 [42.66, 48.85] | 44.66 [42.67, 48.87] |
| project | 8 | old | 45.65 [42.65, 47.77] | 45.71 [42.69, 47.81] |
| admission | 8 | current | 1.07 [1.06, 1.16] | 1.07 [1.06, 1.16] |
| admission | 8 | old | 1.06 [1.04, 1.15] | 1.06 [1.04, 1.15] |
| select | 0 | current | 509.77 [406.26, 542.97] | 510.14 [406.47, 543.49] |
| select | 0 | old | 405.97 [394.00, 519.71] | 406.22 [394.28, 520.05] |
| select | 1 | current | 722.71 [713.35, 810.90] | 722.97 [713.59, 811.22] |
| select | 1 | old | 1049.62 [1022.02, 1205.30] | 1050.02 [1022.32, 1205.60] |
| select | 64 | current | 862.79 [730.09, 893.09] | 863.23 [730.37, 893.41] |
| select | 64 | old | 21446.77 [21244.68, 21666.91] | 21447.25 [21245.10, 21667.48] |
| select | 8 | current | 839.62 [801.55, 852.67] | 839.89 [801.84, 852.97] |
| select | 8 | old | 3348.70 [3271.67, 3547.19] | 3349.03 [3272.02, 3547.47] |

Validated observations: 182. See summary.json and observations.csv for all cohorts and counters.

## Probe validation and interpretation

80 smoke cases, 320 corrupted-result rejections, 70 bare timing runs, 32 counts cohorts and a two-ACK NUL-padding check passed. Every native child was pinned to CPU 14 and verified at its ready gate; the orchestrator ran on CPU 2. No builds overlapped timings.

For selector counts below, each cohort contains 20 operations. Values are exact diagnostic counts, not time attribution.

| History | Cut | Forward hops | Predecessor hops | Outcome checks | Frame resolves | Certificate lookups |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 0 | old | 0 | 0 | 20 | 20 | 20 |
| 0 | current | 0 | 0 | 20 | 20 | 20 |
| 1 | old | 20 | 20 | 40 | 60 | 60 |
| 1 | current | 20 | 0 | 20 | 40 | 40 |
| 8 | old | 20 | 160 | 180 | 200 | 200 |
| 8 | current | 20 | 0 | 20 | 40 | 40 |
| 64 | old | 20 | 1280 | 1300 | 1320 | 1320 |
| 64 | current | 20 | 0 | 20 | 40 | 40 |

All admission loops had exactly N LiveAdmissionCheck events; all resolve loops had exactly N FrameResolve events; all project loops had exactly N DirectDecode events. Admission/resolve/project batch counts had zero forward/predecessor hops, outcome checks and certificate lookups. Project preselection uses the real registered cut before its batch timer/count interval.

Old selection retains value 7. Current selection returns 7+history. The observed predecessor count is exactly history per old selection and zero per current selection. At history=0 the cuts are identical; their timing dispersion does not establish a semantic difference.

Helpers remain subject to normal optimization and use warm sources with retained real protection. These are descriptive five-repeat medians/ranges, not confidence intervals or additive pieces of the Wasm endpoint.

## Provenance

Source commit: `69536461fd362ea8424bbf4fa213ad33927c1051`. Parser revision: `048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c`.
Bare SHA-256: `e6379a2faa052b2e0819c545ef65396d4ff2c4085557fbdbba16240bf389cbe6`.
Observe SHA-256: `d8c0fab62ac21a4255535442f3c1784e04533660ba9896d4f5289bd4cd43ecdb`.

The compiler version, source tree digests, source-file digests, parser diff digest, hardware topology and copied binary digests are recorded in freeze.json. Build-v1 preserves the failed missing-lifetime-bounds attempt; build-v2 contains both successful build commands/logs. Each case receipt retains the complete native command, inputs, hashes, exact affinity and validated normalized data.
