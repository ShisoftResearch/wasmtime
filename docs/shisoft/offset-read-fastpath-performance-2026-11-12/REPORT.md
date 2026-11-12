# Table and offset transaction comparison

Measured whole-runtime profiles using the same native harness, guest program and correctness protocol. This report compares the baseline offset runtime, optimized offsets, and object-table addressing. Timing ratios describe these complete runtime profiles; profiling is needed to apportion their costs.

Campaign scope label: `measured-local-nvme`. Host: `Linux-7.0.0-30-generic-x86_64-with-glibc2.43`. File-backed storage results do not establish Optane/PMEM behavior or physical device traffic.

| Variant | Runtime source | Addressing |
|---|---|---|
| Baseline offset | `025987b94eb02aeccfe15a88aff9ccd4fc9756cc` | PersistentOffset |
| Optimized offset | `cda1f346c368e7737be2b3fe2d5324cf800f0232` | PersistentOffset |
| Object table | `cda1f346c368e7737be2b3fe2d5324cf800f0232` | ObjectTable |

Verified 324 native processes, with 6 matched repetitions per visibility/workload and all three variants. Initial log capacity is 512 blocks of 512 KiB (256 MiB) for every variant. Automatic GC is disabled on every Store. Full graph validation, host-alias checks, repeated-read checksums and completed-GC checks must pass before inclusion.

The tables retain across-trial min/max spreads. These are observed ranges, not confidence intervals or latency-tail estimates. All pairwise comparisons, including baseline/table, are available in the machine-readable summaries.

## Zero-history current-version direct reads

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 9.804 [9.701, 12.319] | 2.511 [2.450, 2.669] | 0.376 [0.368, 0.422] | 0.254 [0.217, 0.259] | 6.687 [5.989, 7.029] |
| MVCC | 128 | 0 | 9.769 [9.679, 10.046] | 2.532 [2.439, 2.620] | 0.391 [0.387, 0.394] | 0.259 [0.248, 0.265] | 6.466 [6.184, 6.679] |
| MVCC | 1024 | 0 | 9.850 [9.613, 11.938] | 2.530 [2.485, 2.574] | 0.403 [0.395, 0.494] | 0.255 [0.214, 0.264] | 6.202 [5.209, 6.455] |
| Single version | 1 | 0 | 8.323 [8.188, 8.505] | 2.018 [2.006, 2.040] | 0.438 [0.432, 0.447] | 0.244 [0.239, 0.245] | 4.591 [4.542, 4.671] |
| Single version | 128 | 0 | 8.312 [8.289, 8.444] | 2.001 [1.987, 2.009] | 0.451 [0.446, 0.455] | 0.240 [0.238, 0.242] | 4.412 [4.394, 4.504] |
| Single version | 1024 | 0 | 8.511 [8.421, 8.768] | 2.028 [1.979, 2.057] | 0.488 [0.476, 0.493] | 0.240 [0.229, 0.242] | 4.145 [4.095, 4.225] |

These cases seed the same graph at value 7 and perform zero update calls. The child has one published version; the metric reuses the existing timed direct-child repeat call, without extracting or forcing a latest physical pointer. It includes pglobal access, casts, a fixed field read, loop/checksum work and one transaction boundary. Warmup and the initial oracle have already touched the graph. This is a warm seeded-version control, not a cold read or an assertion that post-update roots contain the newest physical offset.

## Committed updates

Values are medians [minimum, maximum] across 6 matched trials, in ms per committed update. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1 | 1 | 20.758 [12.700, 29.210] | 20.630 [12.812, 38.126] | 18.040 [10.924, 24.346] | 1.007 [0.958, 1.316] | 1.189 [1.000, 1.570] |
| MVCC | 1 | 64 | 21.089 [12.948, 28.754] | 20.208 [12.970, 28.761] | 17.275 [11.310, 23.729] | 0.976 [0.882, 1.032] | 1.169 [1.123, 1.212] |
| MVCC | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 128 | 1 | 19.645 [12.735, 26.457] | 19.512 [12.884, 33.862] | 18.729 [11.012, 22.985] | 1.007 [0.978, 1.291] | 1.201 [0.815, 1.473] |
| MVCC | 128 | 8 | 19.405 [13.022, 27.613] | 20.309 [12.861, 28.461] | 16.409 [11.072, 23.964] | 0.987 [0.984, 1.227] | 1.224 [1.025, 1.450] |
| MVCC | 128 | 64 | 19.774 [13.164, 28.086] | 19.977 [13.069, 27.001] | 23.068 [11.238, 26.108] | 1.019 [0.935, 1.040] | 1.140 [0.524, 1.210] |
| MVCC | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 27.145 [12.953, 29.245] | 20.936 [12.920, 32.218] | 17.184 [11.291, 23.958] | 1.022 [0.451, 1.184] | 1.214 [1.087, 1.454] |
| Single version | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1 | 1 | 19.707 [12.858, 28.017] | 19.737 [12.684, 46.325] | 17.261 [10.904, 25.433] | 0.997 [0.958, 1.778] | 1.157 [1.089, 2.037] |
| Single version | 1 | 64 | 23.217 [13.927, 31.807] | 21.425 [13.813, 30.831] | 18.488 [11.212, 24.827] | 0.979 [0.882, 1.001] | 1.241 [1.082, 1.266] |
| Single version | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 128 | 1 | 19.635 [12.631, 38.965] | 19.567 [12.817, 26.516] | 18.219 [11.506, 35.262] | 0.991 [0.679, 1.026] | 1.074 [0.750, 1.114] |
| Single version | 128 | 8 | 20.768 [13.494, 27.764] | 20.528 [13.144, 30.687] | 16.852 [11.121, 23.860] | 1.014 [0.956, 1.105] | 1.241 [1.172, 1.286] |
| Single version | 128 | 64 | 22.715 [14.005, 32.661] | 23.658 [13.919, 32.482] | 17.289 [11.121, 25.450] | 1.020 [0.980, 1.094] | 1.299 [1.175, 1.408] |
| Single version | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1024 | 8 | 21.418 [14.112, 31.251] | 20.694 [13.461, 30.779] | 18.721 [11.501, 31.923] | 0.980 [0.885, 1.027] | 1.138 [0.964, 1.260] |

Each update is one native guest transaction through commit/return. The displayed value divides summed native-call time by the exact commit count; sample recording and checksum guards are outside those call clocks. Zero-update rows have no timed commits: per-update durations/accounting and their ratios are N/A. Creation and the seed transaction still perform setup writes outside this window.

## Repeated alias reads after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 38.084 [37.598, 45.256] | 8.591 [8.403, 9.559] | 1.382 [1.366, 1.422] | 0.225 [0.211, 0.234] | 6.257 [6.084, 6.894] |
| MVCC | 1 | 1 | 40.572 [39.818, 41.157] | 9.032 [8.955, 9.102] | 1.400 [1.383, 1.441] | 0.224 [0.218, 0.226] | 6.457 [6.265, 6.538] |
| MVCC | 1 | 64 | 40.396 [40.267, 41.918] | 9.033 [8.936, 10.264] | 1.383 [1.364, 1.640] | 0.222 [0.215, 0.255] | 6.541 [5.741, 7.303] |
| MVCC | 128 | 0 | 38.401 [38.131, 39.493] | 8.797 [8.625, 8.825] | 1.589 [1.554, 1.812] | 0.228 [0.223, 0.230] | 5.520 [4.859, 5.678] |
| MVCC | 128 | 1 | 40.620 [40.218, 40.706] | 9.234 [9.125, 11.253] | 1.612 [1.561, 1.774] | 0.228 [0.225, 0.276] | 5.795 [5.621, 6.344] |
| MVCC | 128 | 8 | 40.883 [40.624, 41.408] | 9.296 [9.119, 9.593] | 1.569 [1.541, 1.623] | 0.227 [0.223, 0.234] | 5.853 [5.777, 6.184] |
| MVCC | 128 | 64 | 41.086 [40.393, 41.998] | 9.280 [9.115, 10.409] | 1.580 [1.559, 1.609] | 0.226 [0.219, 0.255] | 5.831 [5.778, 6.678] |
| MVCC | 1024 | 0 | 38.735 [37.713, 40.934] | 8.990 [8.872, 9.315] | 1.926 [1.883, 2.006] | 0.230 [0.219, 0.243] | 4.666 [4.602, 4.776] |
| MVCC | 1024 | 8 | 41.206 [40.768, 41.735] | 9.576 [9.335, 9.956] | 1.941 [1.902, 2.721] | 0.234 [0.224, 0.244] | 4.920 [3.431, 5.234] |
| Single version | 1 | 0 | 34.718 [34.442, 35.821] | 7.728 [7.670, 7.800] | 1.746 [1.738, 1.759] | 0.223 [0.214, 0.226] | 4.425 [4.412, 4.444] |
| Single version | 1 | 1 | 37.429 [36.897, 39.482] | 8.214 [8.110, 8.521] | 1.772 [1.746, 1.856] | 0.221 [0.208, 0.227] | 4.635 [4.592, 4.692] |
| Single version | 1 | 64 | 37.060 [36.747, 37.674] | 8.202 [8.101, 8.737] | 1.768 [1.744, 2.466] | 0.221 [0.218, 0.238] | 4.644 [3.285, 4.948] |
| Single version | 128 | 0 | 35.347 [34.802, 36.074] | 7.992 [7.874, 8.048] | 2.026 [2.010, 2.075] | 0.225 [0.223, 0.229] | 3.936 [3.844, 3.996] |
| Single version | 128 | 1 | 37.838 [37.409, 41.864] | 8.478 [8.374, 8.537] | 2.056 [2.039, 2.121] | 0.225 [0.200, 0.227] | 4.112 [4.000, 4.151] |
| Single version | 128 | 8 | 37.738 [37.151, 42.714] | 8.423 [8.249, 8.590] | 2.064 [2.044, 2.105] | 0.224 [0.196, 0.229] | 4.099 [3.919, 4.157] |
| Single version | 128 | 64 | 37.743 [37.347, 38.162] | 8.542 [8.394, 10.477] | 2.059 [2.041, 2.075] | 0.227 [0.221, 0.277] | 4.159 [4.088, 5.077] |
| Single version | 1024 | 0 | 35.430 [35.144, 35.890] | 8.240 [8.178, 8.929] | 2.394 [2.361, 2.465] | 0.234 [0.228, 0.249] | 3.456 [3.431, 3.622] |
| Single version | 1024 | 8 | 37.898 [37.581, 38.268] | 8.799 [8.594, 9.079] | 2.442 [2.392, 3.548] | 0.233 [0.225, 0.239] | 3.596 [2.559, 3.663] |

Each batch has 5000 iterations in one current-snapshot transaction. This amortizes host entry/commit overhead, while retaining the guest loop, indexing, casts, resolution and checksum work. It is not isolated scalar-load latency. Read-triggered forwarding-cache work remains inside native call timing. Committed-update count is not measured physical chain length.

## First persistent alias read after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per native transaction. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 37.780 [35.700, 48.710] | 13.520 [11.880, 36.880] | 4.875 [3.770, 6.720] | 0.367 [0.244, 0.982] | 3.148 [2.029, 5.767] |
| MVCC | 1 | 1 | 79.325 [66.480, 105.900] | 61.655 [42.810, 67.570] | 35.910 [22.560, 39.230] | 0.686 [0.600, 0.869] | 1.753 [1.195, 2.560] |
| MVCC | 1 | 64 | 275.630 [234.780, 296.920] | 127.575 [100.690, 147.860] | 29.650 [22.000, 49.970] | 0.462 [0.429, 0.499] | 4.123 [2.606, 4.888] |
| MVCC | 128 | 0 | 38.265 [36.880, 38.970] | 15.260 [13.100, 17.030] | 6.110 [4.610, 9.090] | 0.402 [0.336, 0.444] | 2.369 [1.441, 3.557] |
| MVCC | 128 | 1 | 92.005 [62.240, 131.901] | 57.715 [43.330, 76.100] | 39.790 [33.080, 49.620] | 0.640 [0.577, 0.741] | 1.452 [1.198, 1.693] |
| MVCC | 128 | 8 | 126.355 [102.770, 187.750] | 72.470 [53.890, 107.670] | 34.570 [16.260, 42.990] | 0.574 [0.379, 0.923] | 2.584 [1.682, 3.314] |
| MVCC | 128 | 64 | 268.225 [237.251, 285.890] | 128.045 [84.380, 138.330] | 40.455 [14.130, 50.040] | 0.472 [0.345, 0.537] | 3.046 [2.627, 5.972] |
| MVCC | 1024 | 0 | 40.430 [37.090, 43.280] | 13.980 [12.510, 16.270] | 6.120 [5.680, 7.870] | 0.348 [0.312, 0.434] | 2.332 [1.780, 2.830] |
| MVCC | 1024 | 8 | 120.045 [99.571, 186.560] | 63.380 [53.280, 89.870] | 44.880 [28.310, 76.300] | 0.534 [0.445, 0.747] | 1.640 [0.797, 2.128] |
| Single version | 1 | 0 | 36.985 [35.540, 41.540] | 13.805 [12.960, 26.640] | 4.125 [3.800, 6.290] | 0.367 [0.348, 0.726] | 3.369 [2.512, 6.343] |
| Single version | 1 | 1 | 84.210 [60.990, 94.561] | 57.276 [46.480, 84.630] | 34.735 [27.490, 46.840] | 0.844 [0.492, 0.921] | 1.667 [1.374, 2.395] |
| Single version | 1 | 64 | 95.800 [58.240, 152.020] | 67.210 [55.190, 109.150] | 34.815 [21.400, 46.290] | 0.731 [0.423, 1.204] | 2.274 [1.369, 2.738] |
| Single version | 128 | 0 | 37.445 [36.160, 49.640] | 15.145 [13.270, 15.940] | 6.315 [4.930, 11.780] | 0.387 [0.302, 0.429] | 2.413 [1.300, 3.146] |
| Single version | 128 | 1 | 70.965 [67.870, 133.910] | 49.475 [42.080, 66.250] | 42.990 [38.110, 47.190] | 0.655 [0.368, 0.736] | 1.164 [0.897, 1.538] |
| Single version | 128 | 8 | 83.075 [72.890, 123.100] | 57.180 [37.360, 79.550] | 37.320 [23.500, 39.860] | 0.572 [0.439, 1.091] | 1.681 [1.238, 2.081] |
| Single version | 128 | 64 | 97.025 [81.120, 140.340] | 72.860 [48.040, 89.330] | 34.005 [21.560, 45.400] | 0.613 [0.521, 0.910] | 2.228 [1.526, 2.847] |
| Single version | 1024 | 0 | 45.265 [40.750, 53.610] | 16.980 [14.680, 45.070] | 6.195 [5.800, 7.120] | 0.379 [0.318, 0.970] | 2.847 [2.062, 6.599] |
| Single version | 1024 | 8 | 98.330 [65.250, 106.510] | 58.225 [48.020, 127.450] | 38.210 [17.530, 51.620] | 0.672 [0.501, 1.197] | 1.937 [1.013, 2.739] |

This persistent array → parent → child read precedes the old host-alias read, separate-transaction loops, repeat batches and the post-update full oracle. The later host-alias observation is ordered after it and is not independently cold.

![Absolute update and repeated-alias costs by variant](comparison.png)

Bars show trial medians; error bars show across-trial min/max. Update panels start at zero; read panels use a logarithmic scale.

## Warm OS cache Store reopening before GC

Values are medians [minimum, maximum] across 6 matched trials, in ms per reopen. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 6.169 [1.971, 13.909] | 1.662 [1.445, 3.679] | 1.491 [0.985, 3.460] | 0.544 [0.134, 0.834] | 1.297 [0.486, 1.891] |
| MVCC | 1 | 1 | 6.823 [1.611, 15.868] | 1.853 [1.640, 2.057] | 1.219 [0.971, 1.491] | 0.387 [0.130, 1.101] | 1.484 [1.190, 1.989] |
| MVCC | 1 | 64 | 5.950 [3.497, 12.101] | 3.902 [3.082, 5.104] | 1.754 [1.515, 2.154] | 0.763 [0.301, 0.937] | 2.251 [1.886, 2.543] |
| MVCC | 128 | 0 | 2.781 [2.204, 11.489] | 2.354 [2.128, 2.563] | 1.621 [1.420, 2.254] | 0.848 [0.223, 1.000] | 1.451 [1.122, 1.688] |
| MVCC | 128 | 1 | 2.372 [2.095, 11.876] | 2.393 [2.109, 2.504] | 1.692 [1.585, 1.932] | 1.002 [0.210, 1.120] | 1.375 [1.181, 1.480] |
| MVCC | 128 | 8 | 8.654 [4.673, 12.247] | 3.700 [3.176, 4.347] | 1.749 [1.612, 2.323] | 0.487 [0.264, 0.897] | 2.118 [1.367, 2.429] |
| MVCC | 128 | 64 | 4.212 [3.676, 6.109] | 4.689 [3.826, 5.523] | 2.191 [1.948, 2.962] | 1.028 [0.757, 1.331] | 2.056 [1.761, 2.427] |
| MVCC | 1024 | 0 | 6.948 [5.650, 14.937] | 6.011 [5.713, 8.421] | 3.671 [3.584, 3.773] | 0.846 [0.412, 1.383] | 1.660 [1.551, 2.232] |
| MVCC | 1024 | 8 | 9.633 [8.738, 15.721] | 7.456 [5.987, 9.245] | 3.771 [3.530, 4.499] | 0.830 [0.381, 1.025] | 2.011 [1.552, 2.589] |
| Single version | 1 | 0 | 1.834 [1.496, 11.351] | 1.694 [1.553, 6.046] | 1.383 [1.246, 1.487] | 0.898 [0.533, 1.071] | 1.271 [1.077, 4.411] |
| Single version | 1 | 1 | 3.048 [1.264, 10.264] | 1.718 [1.620, 7.444] | 1.369 [1.228, 3.759] | 0.763 [0.275, 1.339] | 1.332 [0.431, 5.792] |
| Single version | 1 | 64 | 6.527 [3.596, 12.088] | 4.597 [3.596, 6.401] | 1.897 [1.618, 8.173] | 0.782 [0.329, 1.038] | 2.236 [0.783, 2.680] |
| Single version | 128 | 0 | 5.402 [1.890, 11.080] | 2.577 [2.175, 2.798] | 1.883 [1.785, 2.050] | 0.606 [0.235, 1.151] | 1.374 [1.209, 1.453] |
| Single version | 128 | 1 | 2.801 [2.250, 10.972] | 2.243 [1.766, 2.568] | 1.894 [1.608, 2.067] | 0.745 [0.212, 1.034] | 1.214 [0.950, 1.337] |
| Single version | 128 | 8 | 5.083 [2.519, 14.612] | 3.880 [3.121, 5.484] | 2.620 [1.763, 8.357] | 0.965 [0.216, 1.580] | 1.294 [0.569, 2.985] |
| Single version | 128 | 64 | 6.536 [5.042, 12.609] | 4.889 [3.903, 6.297] | 2.260 [1.861, 4.504] | 0.732 [0.318, 0.915] | 2.209 [0.901, 3.158] |
| Single version | 1024 | 0 | 6.811 [6.149, 15.076] | 6.108 [6.036, 9.271] | 4.283 [3.497, 7.683] | 0.927 [0.407, 1.488] | 1.497 [0.799, 2.651] |
| Single version | 1024 | 8 | 8.723 [7.102, 10.572] | 8.456 [7.114, 10.848] | 3.968 [3.875, 7.158] | 0.990 [0.781, 1.301] | 1.916 [1.003, 2.800] |

## Repeated alias reads after reopening

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 34.638 [34.168, 42.871] | 7.407 [7.219, 7.557] | 1.557 [1.550, 1.727] | 0.213 [0.176, 0.218] | 4.757 [4.291, 4.852] |
| MVCC | 1 | 1 | 37.273 [36.965, 38.525] | 7.872 [7.757, 8.005] | 1.575 [1.559, 1.633] | 0.210 [0.207, 0.214] | 4.972 [4.822, 5.107] |
| MVCC | 1 | 64 | 38.110 [36.963, 39.147] | 7.913 [7.823, 8.855] | 1.563 [1.549, 1.612] | 0.212 [0.200, 0.226] | 5.055 [4.941, 5.675] |
| MVCC | 128 | 0 | 35.928 [34.441, 37.116] | 7.605 [7.404, 7.786] | 1.769 [1.734, 1.795] | 0.214 [0.208, 0.215] | 4.375 [4.191, 4.395] |
| MVCC | 128 | 1 | 37.520 [37.215, 39.137] | 8.076 [7.928, 9.849] | 1.780 [1.756, 1.872] | 0.215 [0.203, 0.263] | 4.513 [4.235, 5.592] |
| MVCC | 128 | 8 | 37.490 [37.150, 37.754] | 8.073 [7.916, 8.438] | 1.760 [1.725, 1.825] | 0.215 [0.213, 0.226] | 4.591 [4.401, 4.622] |
| MVCC | 128 | 64 | 37.455 [36.924, 38.793] | 8.034 [7.941, 8.170] | 1.775 [1.754, 2.008] | 0.215 [0.205, 0.219] | 4.503 [4.015, 4.576] |
| MVCC | 1024 | 0 | 35.136 [34.852, 47.135] | 7.829 [7.770, 9.962] | 2.129 [2.105, 2.157] | 0.223 [0.166, 0.284] | 3.692 [3.622, 4.728] |
| MVCC | 1024 | 8 | 38.082 [37.498, 38.506] | 8.234 [8.195, 8.341] | 2.133 [2.089, 2.908] | 0.217 [0.214, 0.221] | 3.877 [2.833, 3.939] |
| Single version | 1 | 0 | 34.795 [33.993, 35.517] | 7.720 [7.669, 8.924] | 1.752 [1.733, 1.780] | 0.224 [0.219, 0.251] | 4.410 [4.399, 5.081] |
| Single version | 1 | 1 | 38.102 [37.494, 38.817] | 8.278 [8.160, 10.099] | 1.754 [1.747, 2.167] | 0.217 [0.214, 0.269] | 4.691 [3.791, 5.779] |
| Single version | 1 | 64 | 37.189 [36.795, 42.283] | 8.261 [8.167, 8.595] | 1.757 [1.720, 1.932] | 0.221 [0.203, 0.225] | 4.712 [4.227, 4.883] |
| Single version | 128 | 0 | 35.293 [34.338, 36.552] | 8.131 [8.020, 8.288] | 2.167 [2.128, 2.523] | 0.231 [0.220, 0.238] | 3.750 [3.234, 3.851] |
| Single version | 128 | 1 | 37.769 [37.575, 38.504] | 8.601 [8.495, 8.905] | 2.146 [2.125, 2.207] | 0.228 [0.225, 0.231] | 4.020 [3.924, 4.088] |
| Single version | 128 | 8 | 37.450 [37.194, 37.836] | 8.584 [8.403, 8.659] | 2.154 [2.118, 2.195] | 0.228 [0.226, 0.232] | 3.965 [3.894, 4.051] |
| Single version | 128 | 64 | 38.586 [37.724, 46.678] | 8.635 [8.386, 8.857] | 2.141 [2.126, 2.156] | 0.223 [0.181, 0.230] | 4.007 [3.920, 4.165] |
| Single version | 1024 | 0 | 36.003 [35.423, 39.799] | 8.537 [8.399, 8.614] | 2.705 [2.643, 4.043] | 0.237 [0.214, 0.240] | 3.142 [2.077, 3.254] |
| Single version | 1024 | 8 | 38.536 [37.929, 39.026] | 8.885 [8.778, 9.055] | 2.663 [2.643, 3.876] | 0.232 [0.226, 0.235] | 3.326 [2.316, 3.426] |

## Quiescent RetainedGraph collection to completion

Values are medians [minimum, maximum] across 6 matched trials, in ms per completed collection. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 77.954 [50.967, 103.061] | 72.962 [48.252, 104.693] | 110.767 [76.264, 166.341] | 0.944 [0.872, 1.016] | 0.637 [0.629, 0.670] |
| MVCC | 1 | 1 | 81.512 [49.908, 149.911] | 80.732 [48.737, 112.980] | 120.523 [75.471, 183.242] | 0.966 [0.718, 1.063] | 0.651 [0.588, 0.697] |
| MVCC | 1 | 64 | 176.963 [117.443, 280.220] | 173.550 [106.087, 256.102] | 297.798 [187.094, 440.402] | 0.925 [0.835, 1.035] | 0.576 [0.548, 0.584] |
| MVCC | 128 | 0 | 234.197 [169.559, 294.560] | 224.749 [164.254, 292.799] | 295.038 [201.632, 394.054] | 0.977 [0.928, 0.998] | 0.763 [0.685, 0.865] |
| MVCC | 128 | 1 | 243.952 [174.581, 315.787] | 237.690 [168.158, 305.564] | 288.095 [204.002, 414.805] | 0.961 [0.930, 1.001] | 0.813 [0.700, 0.892] |
| MVCC | 128 | 8 | 243.512 [180.944, 367.911] | 238.625 [174.087, 327.761] | 305.018 [215.061, 404.289] | 0.966 [0.787, 1.120] | 0.830 [0.716, 0.872] |
| MVCC | 128 | 64 | 318.794 [232.541, 433.197] | 338.349 [235.054, 458.906] | 626.267 [313.556, 726.952] | 1.049 [0.964, 1.099] | 0.717 [0.347, 0.750] |
| MVCC | 1024 | 0 | 1372.573 [1006.877, 1754.772] | 1316.232 [1014.443, 1865.344] | 1539.869 [1114.317, 2061.098] | 0.994 [0.942, 1.063] | 0.885 [0.782, 0.967] |
| MVCC | 1024 | 8 | 1386.321 [1034.452, 1815.284] | 1391.017 [1016.109, 1882.082] | 1495.907 [1130.212, 1983.579] | 0.979 [0.911, 1.142] | 0.922 [0.889, 1.003] |
| Single version | 1 | 0 | 78.144 [47.990, 141.302] | 74.194 [49.147, 106.056] | 111.280 [71.923, 164.659] | 0.954 [0.699, 1.108] | 0.682 [0.600, 0.710] |
| Single version | 1 | 1 | 77.975 [49.549, 140.164] | 76.595 [48.838, 103.484] | 117.600 [73.938, 173.916] | 0.971 [0.738, 1.037] | 0.651 [0.595, 0.675] |
| Single version | 1 | 64 | 179.141 [107.613, 266.789] | 183.843 [106.525, 248.250] | 310.031 [186.341, 449.358] | 0.997 [0.931, 1.038] | 0.562 [0.518, 0.647] |
| Single version | 128 | 0 | 241.164 [164.735, 290.497] | 227.735 [163.903, 311.927] | 279.168 [204.839, 364.505] | 0.985 [0.908, 1.077] | 0.822 [0.793, 0.859] |
| Single version | 128 | 1 | 241.212 [178.491, 330.887] | 234.671 [168.462, 307.097] | 292.500 [205.244, 379.640] | 0.959 [0.903, 1.008] | 0.819 [0.771, 0.860] |
| Single version | 128 | 8 | 242.440 [176.222, 318.788] | 238.867 [175.889, 314.827] | 307.229 [218.214, 408.351] | 1.008 [0.921, 1.029] | 0.787 [0.747, 0.844] |
| Single version | 128 | 64 | 357.815 [239.360, 530.959] | 350.706 [225.213, 468.204] | 505.873 [320.942, 696.351] | 0.944 [0.871, 1.014] | 0.686 [0.641, 0.741] |
| Single version | 1024 | 0 | 1320.670 [1001.902, 1712.556] | 1302.066 [1000.831, 1670.966] | 1485.268 [1129.728, 1930.835] | 0.981 [0.976, 1.012] | 0.884 [0.823, 0.913] |
| Single version | 1024 | 8 | 1356.268 [1010.224, 1746.027] | 1354.886 [1019.651, 1829.122] | 1522.741 [1113.293, 2031.893] | 1.007 [0.936, 1.089] | 0.909 [0.840, 0.963] |

Reopening reuses the compiled Engine/Module and creates a fresh Store, reapplies configuration and instantiates the same module. It is not process startup or an OS/device-cache eviction. GC follows reopening, reads and validation, with host aliases released. Its wall loop includes API calls and driver counter recording; neither GC nor reopening contributes to write/read call clocks.

## Linux write accounting during updates

Values are medians [minimum, maximum] across 6 matched trials, in KiB per committed update. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A |
| MVCC | 1 | 1 | 164.000 [40.000, 164.000] | 164.000 [40.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 1 | 64 | 41.938 [41.938, 41.938] | 41.938 [40.000, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 0 | N/A | N/A | N/A |
| MVCC | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 8 | 55.500 [40.000, 55.500] | 55.500 [40.000, 55.500] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 64 | 41.938 [40.000, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 1024 | 0 | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 55.500 [55.500, 55.500] | 55.500 [40.000, 55.500] | 32.000 [32.000, 32.000] |
| Single version | 1 | 0 | N/A | N/A | N/A |
| Single version | 1 | 1 | 164.000 [164.000, 164.000] | 164.000 [40.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 1 | 64 | 165.938 [43.875, 165.938] | 165.938 [43.875, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 128 | 0 | N/A | N/A | N/A |
| Single version | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [40.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 128 | 8 | 151.500 [43.000, 151.500] | 151.500 [151.500, 151.500] | 32.000 [32.000, 32.000] |
| Single version | 128 | 64 | 165.938 [165.938, 165.938] | 165.938 [43.875, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 1024 | 0 | N/A | N/A | N/A |
| Single version | 1024 | 8 | 151.500 [43.000, 151.500] | 151.500 [43.000, 151.500] | 32.000 [32.000, 32.000] |

## Linux write accounting during post-update reads

Values are medians [minimum, maximum] across 6 matched trials, in KiB per complete read phase. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 64 | 128.000 [128.000, 128.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 8 | 128.000 [4.000, 128.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 64 | 128.000 [4.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 8 | 128.000 [128.000, 128.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 64 | 128.000 [4.000, 128.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 8 | 128.000 [4.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 64 | 128.000 [128.000, 128.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 8 | 128.000 [4.000, 128.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |

## Linux write accounting during reopened reads

Values are medians [minimum, maximum] across 6 matched trials, in KiB per complete reopened read phase. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 8 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 8 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 8 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 8 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |

These are optional `/proc/self/io` process counters sampled outside call clocks. Read phases include first/host-alias checks, separate transactions, repeat batches, rooting conversions and checksum guards. Unflushed mapped cache stores can produce zero deltas. Zero accounting does not mean no cache writes or no PMEM traffic. Delayed writeback and process attribution prevent interpreting these values as physical traffic, flush counts or object-record bytes. `wchar`, `syscw` and cancelled-write deltas are also retained in the CSVs. Logical file length includes capacity and is reported separately from accounting.

## Resident memory before updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 23.604 [23.496, 23.664] | 23.443 [23.086, 23.566] | 22.977 [22.867, 23.055] |
| MVCC | 1 | 1 | 23.600 [23.441, 23.668] | 23.332 [23.301, 23.441] | 23.010 [22.961, 23.109] |
| MVCC | 1 | 64 | 23.650 [23.570, 23.680] | 23.393 [23.238, 23.508] | 23.043 [22.930, 23.070] |
| MVCC | 128 | 0 | 23.734 [23.660, 23.773] | 23.482 [23.297, 23.594] | 23.266 [23.203, 23.289] |
| MVCC | 128 | 1 | 23.680 [23.559, 23.750] | 23.494 [23.391, 23.598] | 23.195 [23.105, 23.570] |
| MVCC | 128 | 8 | 23.715 [23.625, 23.746] | 23.477 [23.316, 23.613] | 23.201 [23.180, 23.281] |
| MVCC | 128 | 64 | 23.674 [23.594, 23.734] | 23.518 [23.395, 23.695] | 23.256 [23.184, 23.336] |
| MVCC | 1024 | 0 | 25.543 [25.379, 25.613] | 25.326 [25.180, 25.441] | 25.398 [25.320, 25.480] |
| MVCC | 1024 | 8 | 25.510 [25.477, 25.523] | 25.326 [25.254, 25.406] | 25.328 [25.223, 25.434] |
| Single version | 1 | 0 | 23.156 [23.047, 23.246] | 23.207 [23.152, 23.309] | 22.352 [22.199, 22.445] |
| Single version | 1 | 1 | 23.297 [23.238, 23.375] | 23.188 [22.969, 23.363] | 22.125 [22.008, 22.324] |
| Single version | 1 | 64 | 23.186 [23.176, 23.297] | 23.311 [22.867, 23.359] | 22.270 [22.195, 22.578] |
| Single version | 128 | 0 | 23.361 [23.270, 23.477] | 23.352 [23.270, 23.441] | 22.350 [22.168, 22.602] |
| Single version | 128 | 1 | 23.434 [23.395, 23.477] | 23.430 [23.344, 23.555] | 22.338 [22.121, 22.613] |
| Single version | 128 | 8 | 23.377 [23.082, 23.477] | 23.354 [23.211, 23.473] | 22.385 [22.105, 22.410] |
| Single version | 128 | 64 | 23.332 [23.266, 23.422] | 23.391 [23.344, 23.484] | 22.312 [22.238, 22.535] |
| Single version | 1024 | 0 | 25.273 [25.211, 25.426] | 25.361 [25.246, 25.371] | 22.994 [22.871, 23.133] |
| Single version | 1024 | 8 | 25.219 [25.031, 25.348] | 25.236 [25.125, 25.305] | 23.004 [22.742, 23.078] |

## Resident memory before updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 4.857 [4.855, 4.875] | 4.855 [4.852, 4.867] | 4.834 [4.832, 4.836] |
| MVCC | 1 | 1 | 4.855 [4.855, 4.871] | 4.855 [4.852, 4.871] | 4.836 [4.832, 4.898] |
| MVCC | 1 | 64 | 4.855 [4.855, 4.859] | 4.855 [4.852, 4.871] | 4.836 [4.832, 4.836] |
| MVCC | 128 | 0 | 4.949 [4.941, 4.953] | 4.945 [4.938, 4.949] | 5.008 [5.004, 5.008] |
| MVCC | 128 | 1 | 4.949 [4.949, 4.953] | 4.945 [4.941, 4.949] | 5.008 [5.004, 5.398] |
| MVCC | 128 | 8 | 4.949 [4.949, 4.984] | 4.949 [4.945, 4.980] | 5.004 [5.004, 5.008] |
| MVCC | 128 | 64 | 4.949 [4.949, 4.984] | 4.949 [4.945, 4.949] | 5.008 [5.004, 5.012] |
| MVCC | 1024 | 0 | 6.648 [6.645, 6.652] | 6.648 [6.641, 6.648] | 7.129 [7.125, 7.133] |
| MVCC | 1024 | 8 | 6.648 [6.648, 6.652] | 6.645 [6.645, 6.648] | 7.129 [7.129, 7.133] |
| Single version | 1 | 0 | 4.855 [4.852, 4.871] | 4.859 [4.855, 4.871] | 4.836 [4.836, 4.840] |
| Single version | 1 | 1 | 4.852 [4.852, 4.855] | 4.859 [4.855, 4.875] | 4.836 [4.832, 4.840] |
| Single version | 1 | 64 | 4.855 [4.852, 4.871] | 4.859 [4.855, 4.871] | 4.836 [4.836, 4.840] |
| Single version | 128 | 0 | 4.949 [4.945, 4.949] | 4.949 [4.945, 4.961] | 4.914 [4.906, 4.926] |
| Single version | 128 | 1 | 4.949 [4.945, 4.949] | 4.953 [4.949, 4.961] | 4.906 [4.902, 4.922] |
| Single version | 128 | 8 | 4.949 [4.945, 4.961] | 4.953 [4.941, 4.953] | 4.922 [4.906, 4.926] |
| Single version | 128 | 64 | 4.947 [4.941, 4.949] | 4.953 [4.949, 4.965] | 4.916 [4.906, 4.922] |
| Single version | 1024 | 0 | 6.742 [6.738, 6.746] | 6.742 [6.742, 6.746] | 5.500 [5.496, 5.504] |
| Single version | 1024 | 8 | 6.742 [6.738, 6.746] | 6.746 [6.742, 6.746] | 5.498 [5.496, 5.500] |

## Resident memory before updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.748 [18.621, 18.809] | 18.590 [18.219, 18.711] | 18.143 [18.035, 18.219] |
| MVCC | 1 | 1 | 18.736 [18.586, 18.812] | 18.469 [18.445, 18.586] | 18.152 [18.129, 18.273] |
| MVCC | 1 | 64 | 18.795 [18.715, 18.820] | 18.541 [18.367, 18.652] | 18.207 [18.094, 18.234] |
| MVCC | 128 | 0 | 18.791 [18.711, 18.824] | 18.537 [18.348, 18.656] | 18.258 [18.195, 18.285] |
| MVCC | 128 | 1 | 18.730 [18.605, 18.801] | 18.547 [18.445, 18.648] | 18.180 [18.102, 18.266] |
| MVCC | 128 | 8 | 18.766 [18.648, 18.793] | 18.527 [18.336, 18.664] | 18.197 [18.172, 18.277] |
| MVCC | 128 | 64 | 18.725 [18.609, 18.785] | 18.570 [18.445, 18.746] | 18.248 [18.172, 18.332] |
| MVCC | 1024 | 0 | 18.893 [18.730, 18.969] | 18.680 [18.539, 18.793] | 18.270 [18.188, 18.355] |
| MVCC | 1024 | 8 | 18.859 [18.824, 18.875] | 18.682 [18.609, 18.762] | 18.199 [18.090, 18.305] |
| Single version | 1 | 0 | 18.295 [18.176, 18.391] | 18.348 [18.281, 18.449] | 17.516 [17.363, 17.609] |
| Single version | 1 | 1 | 18.441 [18.387, 18.523] | 18.330 [18.094, 18.504] | 17.289 [17.168, 17.488] |
| Single version | 1 | 64 | 18.328 [18.309, 18.441] | 18.451 [17.996, 18.500] | 17.434 [17.359, 17.738] |
| Single version | 128 | 0 | 18.412 [18.320, 18.527] | 18.395 [18.320, 18.492] | 17.426 [17.242, 17.695] |
| Single version | 128 | 1 | 18.486 [18.445, 18.527] | 18.477 [18.395, 18.605] | 17.424 [17.215, 17.711] |
| Single version | 128 | 8 | 18.430 [18.125, 18.527] | 18.400 [18.270, 18.520] | 17.469 [17.180, 17.488] |
| Single version | 128 | 64 | 18.385 [18.324, 18.473] | 18.432 [18.391, 18.531] | 17.404 [17.328, 17.613] |
| Single version | 1024 | 0 | 18.533 [18.469, 18.680] | 18.617 [18.504, 18.625] | 17.492 [17.371, 17.633] |
| Single version | 1024 | 8 | 18.479 [18.285, 18.605] | 18.490 [18.383, 18.559] | 17.506 [17.242, 17.582] |

## Resident memory after updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 23.605 [23.496, 23.664] | 23.443 [23.086, 23.566] | 22.977 [22.867, 23.055] |
| MVCC | 1 | 1 | 23.797 [23.637, 23.863] | 23.529 [23.496, 23.637] | 23.018 [22.969, 23.117] |
| MVCC | 1 | 64 | 24.357 [24.277, 24.387] | 24.100 [23.949, 24.215] | 23.562 [23.430, 23.590] |
| MVCC | 128 | 0 | 23.734 [23.660, 23.773] | 23.482 [23.297, 23.594] | 23.266 [23.203, 23.289] |
| MVCC | 128 | 1 | 23.957 [23.836, 24.027] | 23.771 [23.668, 23.875] | 23.281 [23.191, 23.578] |
| MVCC | 128 | 8 | 24.047 [23.957, 24.078] | 23.809 [23.645, 23.945] | 23.342 [23.320, 23.422] |
| MVCC | 128 | 64 | 24.443 [24.359, 24.504] | 24.301 [24.164, 24.465] | 23.834 [23.762, 23.914] |
| MVCC | 1024 | 0 | 25.543 [25.379, 25.613] | 25.326 [25.180, 25.441] | 25.398 [25.320, 25.480] |
| MVCC | 1024 | 8 | 25.791 [25.758, 25.805] | 25.607 [25.535, 25.688] | 25.391 [25.324, 25.496] |
| Single version | 1 | 0 | 23.156 [23.047, 23.246] | 23.207 [23.152, 23.309] | 22.352 [22.199, 22.445] |
| Single version | 1 | 1 | 23.492 [23.434, 23.570] | 23.383 [23.168, 23.559] | 22.135 [22.016, 22.332] |
| Single version | 1 | 64 | 23.895 [23.887, 24.004] | 24.018 [23.578, 24.066] | 22.820 [22.742, 23.098] |
| Single version | 128 | 0 | 23.361 [23.270, 23.477] | 23.352 [23.270, 23.441] | 22.350 [22.168, 22.602] |
| Single version | 128 | 1 | 23.746 [23.668, 23.766] | 23.746 [23.633, 23.871] | 22.477 [22.246, 22.738] |
| Single version | 128 | 8 | 23.727 [23.410, 23.848] | 23.703 [23.578, 23.844] | 22.537 [22.246, 22.574] |
| Single version | 128 | 64 | 24.141 [24.070, 24.230] | 24.189 [24.148, 24.293] | 22.928 [22.828, 23.047] |
| Single version | 1024 | 0 | 25.273 [25.211, 25.426] | 25.361 [25.246, 25.371] | 22.994 [22.871, 23.133] |
| Single version | 1024 | 8 | 25.309 [25.172, 25.602] | 25.299 [25.188, 25.555] | 23.523 [23.262, 23.594] |

## Resident memory after updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 4.857 [4.855, 4.875] | 4.855 [4.852, 4.867] | 4.834 [4.832, 4.836] |
| MVCC | 1 | 1 | 5.043 [5.043, 5.062] | 5.043 [5.039, 5.062] | 4.836 [4.832, 4.898] |
| MVCC | 1 | 64 | 5.062 [5.062, 5.066] | 5.062 [5.059, 5.082] | 4.855 [4.836, 4.855] |
| MVCC | 128 | 0 | 4.949 [4.941, 4.953] | 4.945 [4.938, 4.949] | 5.008 [5.004, 5.008] |
| MVCC | 128 | 1 | 5.219 [5.219, 5.223] | 5.217 [5.215, 5.219] | 5.086 [5.082, 5.398] |
| MVCC | 128 | 8 | 5.219 [5.219, 5.250] | 5.219 [5.215, 5.246] | 5.082 [5.082, 5.086] |
| MVCC | 128 | 64 | 5.219 [5.219, 5.250] | 5.219 [5.215, 5.219] | 5.086 [5.082, 5.090] |
| MVCC | 1024 | 0 | 6.648 [6.645, 6.652] | 6.648 [6.641, 6.648] | 7.129 [7.125, 7.133] |
| MVCC | 1024 | 8 | 6.867 [6.867, 6.871] | 6.863 [6.863, 6.867] | 7.129 [7.129, 7.133] |
| Single version | 1 | 0 | 4.855 [4.852, 4.871] | 4.859 [4.855, 4.871] | 4.836 [4.836, 4.840] |
| Single version | 1 | 1 | 5.039 [5.039, 5.043] | 5.047 [5.043, 5.066] | 4.836 [4.832, 4.840] |
| Single version | 1 | 64 | 5.062 [5.059, 5.082] | 5.066 [5.062, 5.082] | 4.855 [4.836, 4.859] |
| Single version | 128 | 0 | 4.949 [4.945, 4.949] | 4.949 [4.945, 4.961] | 4.914 [4.906, 4.926] |
| Single version | 128 | 1 | 5.236 [5.211, 5.258] | 5.260 [5.227, 5.262] | 5.021 [5.000, 5.023] |
| Single version | 128 | 8 | 5.225 [5.211, 5.258] | 5.256 [5.219, 5.262] | 5.004 [5.000, 5.027] |
| Single version | 128 | 64 | 5.256 [5.246, 5.258] | 5.262 [5.230, 5.262] | 5.012 [5.000, 5.027] |
| Single version | 1024 | 0 | 6.742 [6.738, 6.746] | 6.742 [6.742, 6.746] | 5.500 [5.496, 5.504] |
| Single version | 1024 | 8 | 6.838 [6.738, 6.941] | 6.746 [6.742, 6.934] | 5.953 [5.949, 5.957] |

## Resident memory after updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.750 [18.621, 18.809] | 18.590 [18.219, 18.711] | 18.143 [18.035, 18.219] |
| MVCC | 1 | 1 | 18.744 [18.594, 18.820] | 18.477 [18.453, 18.594] | 18.160 [18.137, 18.281] |
| MVCC | 1 | 64 | 19.295 [19.215, 19.320] | 19.041 [18.867, 19.152] | 18.707 [18.594, 18.734] |
| MVCC | 128 | 0 | 18.791 [18.711, 18.824] | 18.537 [18.348, 18.656] | 18.258 [18.195, 18.285] |
| MVCC | 128 | 1 | 18.738 [18.613, 18.809] | 18.555 [18.453, 18.656] | 18.188 [18.109, 18.273] |
| MVCC | 128 | 8 | 18.828 [18.711, 18.855] | 18.590 [18.398, 18.727] | 18.260 [18.234, 18.340] |
| MVCC | 128 | 64 | 19.225 [19.109, 19.285] | 19.086 [18.945, 19.246] | 18.748 [18.672, 18.832] |
| MVCC | 1024 | 0 | 18.893 [18.730, 18.969] | 18.680 [18.539, 18.793] | 18.270 [18.188, 18.355] |
| MVCC | 1024 | 8 | 18.922 [18.887, 18.938] | 18.744 [18.672, 18.824] | 18.262 [18.191, 18.367] |
| Single version | 1 | 0 | 18.295 [18.176, 18.391] | 18.348 [18.281, 18.449] | 17.516 [17.363, 17.609] |
| Single version | 1 | 1 | 18.449 [18.395, 18.531] | 18.338 [18.102, 18.512] | 17.299 [17.176, 17.496] |
| Single version | 1 | 64 | 18.828 [18.809, 18.941] | 18.951 [18.496, 19.000] | 17.963 [17.898, 18.238] |
| Single version | 128 | 0 | 18.412 [18.320, 18.527] | 18.395 [18.320, 18.492] | 17.426 [17.242, 17.695] |
| Single version | 128 | 1 | 18.494 [18.453, 18.535] | 18.484 [18.402, 18.613] | 17.465 [17.223, 17.719] |
| Single version | 128 | 8 | 18.492 [18.188, 18.590] | 18.463 [18.332, 18.582] | 17.531 [17.242, 17.551] |
| Single version | 128 | 64 | 18.885 [18.824, 18.973] | 18.932 [18.891, 19.031] | 17.904 [17.828, 18.047] |
| Single version | 1024 | 0 | 18.533 [18.469, 18.680] | 18.617 [18.504, 18.625] | 17.492 [17.371, 17.633] |
| Single version | 1024 | 8 | 18.541 [18.348, 18.668] | 18.553 [18.445, 18.621] | 17.568 [17.305, 17.645] |

## Resident memory immediately after reopening: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 21.023 [20.965, 21.082] | 20.861 [20.555, 21.035] | 20.586 [20.465, 20.652] |
| MVCC | 1 | 1 | 21.174 [20.977, 21.203] | 20.896 [20.844, 20.977] | 20.686 [20.637, 20.770] |
| MVCC | 1 | 64 | 26.992 [26.957, 27.012] | 26.777 [26.699, 26.840] | 26.500 [26.387, 26.527] |
| MVCC | 128 | 0 | 21.594 [21.512, 21.625] | 21.352 [21.148, 21.453] | 20.980 [20.918, 21.004] |
| MVCC | 128 | 1 | 21.648 [21.539, 21.734] | 21.486 [21.414, 21.566] | 21.031 [20.984, 21.516] |
| MVCC | 128 | 8 | 22.523 [22.176, 22.562] | 22.271 [21.867, 22.402] | 21.896 [21.844, 21.934] |
| MVCC | 128 | 64 | 27.523 [27.238, 27.559] | 27.352 [27.238, 27.516] | 26.953 [26.930, 27.020] |
| MVCC | 1024 | 0 | 22.607 [22.480, 22.730] | 22.359 [22.094, 22.516] | 22.631 [22.559, 22.656] |
| MVCC | 1024 | 8 | 23.568 [23.551, 23.625] | 23.381 [23.355, 23.465] | 23.533 [23.441, 23.602] |
| Single version | 1 | 0 | 20.600 [20.531, 20.664] | 20.646 [20.570, 20.742] | 20.102 [19.867, 20.113] |
| Single version | 1 | 1 | 20.832 [20.773, 20.910] | 20.732 [20.562, 20.898] | 19.953 [19.793, 20.168] |
| Single version | 1 | 64 | 26.564 [26.516, 26.629] | 26.643 [26.320, 26.691] | 25.891 [25.699, 26.160] |
| Single version | 128 | 0 | 21.025 [20.938, 21.141] | 21.002 [20.930, 21.281] | 20.309 [20.129, 20.477] |
| Single version | 128 | 1 | 21.215 [21.176, 21.262] | 21.209 [21.109, 21.332] | 20.412 [20.219, 20.648] |
| Single version | 128 | 8 | 21.979 [21.691, 22.074] | 22.027 [21.883, 22.277] | 21.293 [21.043, 21.312] |
| Single version | 128 | 64 | 27.186 [27.129, 27.262] | 27.223 [27.008, 27.324] | 26.275 [26.180, 26.324] |
| Single version | 1024 | 0 | 22.396 [22.340, 22.555] | 22.418 [22.363, 22.492] | 21.418 [21.215, 21.426] |
| Single version | 1024 | 8 | 23.262 [23.168, 23.422] | 23.303 [23.230, 23.375] | 22.270 [22.086, 22.363] |

## Resident memory immediately after reopening: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 2.600 [2.598, 2.617] | 2.598 [2.594, 2.609] | 2.576 [2.574, 2.578] |
| MVCC | 1 | 1 | 2.598 [2.598, 2.613] | 2.598 [2.594, 2.613] | 2.578 [2.574, 2.641] |
| MVCC | 1 | 64 | 2.598 [2.598, 2.602] | 2.598 [2.594, 2.613] | 2.578 [2.574, 2.578] |
| MVCC | 128 | 0 | 3.129 [3.129, 3.133] | 3.125 [3.125, 3.129] | 2.926 [2.922, 2.926] |
| MVCC | 128 | 1 | 3.129 [3.129, 3.133] | 3.127 [3.125, 3.129] | 2.926 [2.922, 3.391] |
| MVCC | 128 | 8 | 3.129 [2.887, 3.133] | 3.129 [2.887, 3.129] | 2.922 [2.922, 2.926] |
| MVCC | 128 | 64 | 3.129 [2.895, 3.133] | 3.129 [3.125, 3.129] | 2.926 [2.922, 2.930] |
| MVCC | 1024 | 0 | 4.107 [3.953, 4.113] | 3.953 [3.887, 4.113] | 4.586 [4.551, 4.598] |
| MVCC | 1024 | 8 | 4.117 [4.109, 4.141] | 4.115 [4.113, 4.137] | 4.598 [4.555, 4.602] |
| Single version | 1 | 0 | 2.598 [2.594, 2.613] | 2.602 [2.598, 2.613] | 2.578 [2.578, 2.582] |
| Single version | 1 | 1 | 2.594 [2.594, 2.598] | 2.602 [2.598, 2.617] | 2.578 [2.574, 2.582] |
| Single version | 1 | 64 | 2.598 [2.594, 2.613] | 2.602 [2.598, 2.613] | 2.578 [2.578, 2.582] |
| Single version | 128 | 0 | 2.941 [2.938, 2.941] | 2.941 [2.887, 3.148] | 2.840 [2.836, 2.844] |
| Single version | 128 | 1 | 2.941 [2.938, 2.945] | 2.941 [2.891, 2.945] | 2.838 [2.836, 2.898] |
| Single version | 128 | 8 | 2.938 [2.887, 2.941] | 2.945 [2.945, 3.148] | 2.836 [2.832, 2.844] |
| Single version | 128 | 64 | 3.148 [3.145, 3.160] | 3.152 [2.918, 3.156] | 2.844 [2.840, 2.910] |
| Single version | 1024 | 0 | 4.219 [4.184, 4.227] | 4.203 [4.109, 4.227] | 3.883 [3.883, 3.887] |
| Single version | 1024 | 8 | 4.229 [4.113, 4.234] | 4.229 [4.117, 4.230] | 3.883 [3.879, 3.887] |

## Resident memory immediately after reopening: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.426 [18.348, 18.484] | 18.266 [17.945, 18.438] | 18.010 [17.891, 18.074] |
| MVCC | 1 | 1 | 18.568 [18.379, 18.605] | 18.293 [18.250, 18.379] | 18.098 [18.062, 18.191] |
| MVCC | 1 | 64 | 24.395 [24.359, 24.414] | 24.182 [24.090, 24.242] | 23.922 [23.809, 23.949] |
| MVCC | 128 | 0 | 18.463 [18.383, 18.496] | 18.227 [18.020, 18.328] | 18.055 [17.992, 18.082] |
| MVCC | 128 | 1 | 18.520 [18.406, 18.605] | 18.359 [18.289, 18.438] | 18.107 [18.059, 18.180] |
| MVCC | 128 | 8 | 19.395 [19.289, 19.434] | 19.143 [18.980, 19.273] | 18.973 [18.918, 19.012] |
| MVCC | 128 | 64 | 24.395 [24.344, 24.426] | 24.227 [24.109, 24.387] | 24.027 [24.000, 24.098] |
| MVCC | 1024 | 0 | 18.541 [18.379, 18.617] | 18.328 [18.207, 18.477] | 18.051 [17.961, 18.082] |
| MVCC | 1024 | 8 | 19.457 [19.410, 19.508] | 19.268 [19.219, 19.348] | 18.953 [18.840, 19.016] |
| Single version | 1 | 0 | 17.996 [17.918, 18.066] | 18.039 [17.969, 18.141] | 17.523 [17.289, 17.535] |
| Single version | 1 | 1 | 18.234 [18.180, 18.316] | 18.131 [17.945, 18.297] | 17.373 [17.211, 17.594] |
| Single version | 1 | 64 | 23.953 [23.918, 24.031] | 24.041 [23.707, 24.090] | 23.312 [23.121, 23.578] |
| Single version | 128 | 0 | 18.084 [17.996, 18.199] | 18.088 [17.992, 18.164] | 17.467 [17.289, 17.637] |
| Single version | 128 | 1 | 18.275 [18.234, 18.316] | 18.266 [18.184, 18.395] | 17.576 [17.379, 17.750] |
| Single version | 128 | 8 | 19.039 [18.805, 19.137] | 19.012 [18.887, 19.141] | 18.455 [18.203, 18.477] |
| Single version | 128 | 64 | 24.037 [23.969, 24.113] | 24.088 [24.031, 24.172] | 23.400 [23.336, 23.477] |
| Single version | 1024 | 0 | 18.182 [18.117, 18.328] | 18.266 [18.152, 18.273] | 17.533 [17.332, 17.543] |
| Single version | 1024 | 8 | 19.070 [18.934, 19.191] | 19.096 [19.020, 19.145] | 18.387 [18.203, 18.477] |

RSS snapshots are optional, approximate `/proc/self/status` accounting converted to bytes, outside timed windows and before reopened guest reads/oracles. They include engine/code, mappings, allocator state and harness allocations; they do not isolate object payload RAM or exact heap size.

## Verification and scope

- Plan order: `rotating three-variant order, reversed in second three rounds`. CPU pin: 14. The controller does not reserve an exclusive core or stop unrelated jobs. Host and per-case load snapshots remain in the raw evidence; paired ranges do not remove all machine noise.
- Per read phase: 100 separate alias transactions and 100 separate direct-child transactions, plus first-alias/host checks where applicable and 5000 repeat iterations per path.
- Distinct parents share one child; padding fields per parent: 1. The child starts at 7 and ends at 7 plus the exact committed-update count, including zero. The complete graph and aliases are checked after writes, reopening, GC, and reopening GC results.
- Both visibility profiles read current committed state. There is no pinned old MVCC snapshot across updates, concurrent writer, moving-GC experiment or power-failure test.
- Compilation, instantiation, seeding, initial read warmup and full graph oracles are outside native call timing. Commit and any read-triggered maintenance within the guest/runtime call remain timed.
- Source facts or a source diagram do not by themselves apportion measured costs. No traversal counts or profile-based causal attribution are inferred from timing ratios.
- Analysis rechecks the exact campaign validator, archived runner, build manifest, binaries, plan, every stdout/stderr and validation receipt, then reruns native contracts. Missing variants, duplicate trials, altered checksums or incomplete campaigns are rejected.

## Reproduction and evidence

Campaign: `/home/shisoft/.cache/wasmtime-offset-read-fastpath-20261112/measured-v1`.

- [Variant summaries](summary.csv) and [pairwise summaries](pairwise_summary.csv).
- [Individual numeric observations](observations.csv) and [matched ratios](pairs.csv).
- [Source, binary, raw-input and analyzer bindings](inputs.json).
- `compare.py build` / `compare.py run` own source preparation and native execution; `analyze.py` owns independent revalidation and tabulation. This generator adds presentation only.
