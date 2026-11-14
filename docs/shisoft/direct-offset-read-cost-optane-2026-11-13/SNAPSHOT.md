# Registered snapshot physical helper measurements

Five repetitions for bare timing cohorts. Median [min, max], ns/operation. Placement is recorded per receipt.
Batch scope excludes admission/scope setup and project preselection. Outer totals retain that work.
Counts timings are diagnostic. These are separate helpers, not additive costs or complete Wasm permission/CC reads.

| Operation | History | Selection | Batch ns/op | Outer ns/op |
| --- | ---: | --- | ---: | ---: |
| resolve | 8 | current | 1373.99 [1358.56, 1380.33] | 1374.25 [1358.82, 1380.59] |
| resolve | 8 | old | 1383.46 [1374.41, 1387.19] | 1383.73 [1374.67, 1387.44] |
| project | 8 | current | 219.17 [216.62, 223.43] | 219.38 [216.74, 223.55] |
| project | 8 | old | 220.35 [219.29, 221.24] | 220.61 [219.56, 221.50] |
| admission | 8 | current | 4.67 [4.62, 4.68] | 4.67 [4.62, 4.68] |
| admission | 8 | old | 4.65 [4.63, 4.66] | 4.65 [4.64, 4.66] |
| select | 0 | current | 2629.33 [2617.20, 2678.64] | 2631.06 [2618.76, 2680.36] |
| select | 0 | old | 2628.66 [2627.06, 2642.03] | 2630.24 [2628.72, 2643.64] |
| select | 1 | current | 4755.22 [4733.71, 4766.03] | 4756.93 [4735.36, 4767.76] |
| select | 1 | old | 6729.74 [6664.67, 6795.96] | 6731.46 [6666.32, 6797.67] |
| select | 64 | current | 2253.21 [2187.45, 2395.34] | 2254.61 [2188.53, 2396.38] |
| select | 64 | old | 63603.18 [63487.42, 64951.92] | 63604.50 [63488.77, 64952.98] |
| select | 8 | current | 4719.60 [4669.09, 4796.41] | 4721.31 [4670.78, 4798.09] |
| select | 8 | old | 14505.95 [14172.33, 14618.90] | 14507.38 [14173.80, 14620.42] |

Validated observations: 182. See summary.json and observations.csv for all cohorts and counters.
