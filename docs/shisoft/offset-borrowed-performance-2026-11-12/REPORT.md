# Table and offset transaction comparison

Measured whole-runtime profiles using the same native harness, guest program and correctness protocol. This report compares the baseline offset runtime, optimized offsets, and object-table addressing. Timing ratios describe these complete runtime profiles; profiling is needed to apportion their costs.

Campaign scope label: `borrowed-offset-local-nvme`. Host: `Linux-7.0.0-30-generic-x86_64-with-glibc2.43`. File-backed storage results do not establish Optane/PMEM behavior or physical device traffic.

| Variant | Runtime source | Addressing |
|---|---|---|
| Baseline offset | `f9eb82b768d4b36d18ffcb7e01e884abe8a94c2a` | PersistentOffset |
| Optimized offset | `837ac02d80de4ff1e7fb5c65b161cb8d9cc10c7e` | PersistentOffset |
| Object table | `837ac02d80de4ff1e7fb5c65b161cb8d9cc10c7e` | ObjectTable |

Verified 324 native processes, with 6 matched repetitions per visibility/workload and all three variants. Initial log capacity is 512 blocks of 512 KiB (256 MiB) for every variant. Automatic GC is disabled on every Store. Full graph validation, host-alias checks, repeated-read checksums and completed-GC checks must pass before inclusion.

The tables retain across-trial min/max spreads. These are observed ranges, not confidence intervals or latency-tail estimates. All pairwise comparisons, including baseline/table, are available in the machine-readable summaries.

## Zero-history current-version direct reads

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 1.479 [1.455, 1.501] | 1.021 [0.998, 1.032] | 0.361 [0.353, 0.419] | 0.687 [0.683, 0.693] | 2.814 [2.445, 2.897] |
| MVCC | 128 | 0 | 1.511 [1.495, 1.658] | 1.041 [1.022, 1.105] | 0.385 [0.368, 0.456] | 0.685 [0.667, 0.702] | 2.737 [2.242, 2.864] |
| MVCC | 1024 | 0 | 1.516 [1.498, 1.656] | 1.050 [1.036, 1.074] | 0.391 [0.385, 0.404] | 0.689 [0.639, 0.717] | 2.664 [2.616, 2.788] |
| Single version | 1 | 0 | 1.023 [0.996, 1.049] | 0.612 [0.598, 0.625] | 0.420 [0.412, 0.441] | 0.596 [0.588, 0.611] | 1.462 [1.358, 1.482] |
| Single version | 128 | 0 | 1.024 [1.012, 1.035] | 0.631 [0.604, 0.646] | 0.440 [0.424, 0.443] | 0.615 [0.596, 0.639] | 1.435 [1.423, 1.462] |
| Single version | 1024 | 0 | 1.035 [1.027, 1.261] | 0.630 [0.611, 0.640] | 0.456 [0.453, 0.471] | 0.602 [0.507, 0.613] | 1.355 [1.342, 1.404] |

These cases seed the same graph at value 7 and perform zero update calls. The child has one published version; the metric reuses the existing timed direct-child repeat call, without extracting or forcing a latest physical pointer. It includes pglobal access, casts, a fixed field read, loop/checksum work and one transaction boundary. Warmup and the initial oracle have already touched the graph. This is a warm seeded-version control, not a cold read or an assertion that post-update roots contain the newest physical offset.

## Scalar repeats after one capability cast

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 0.437 [0.427, 0.465] | 0.089 [0.085, 0.092] | 0.134 [0.130, 0.172] | 0.204 [0.191, 0.209] | 0.664 [0.515, 0.697] |
| MVCC | 1 | 1 | 0.445 [0.440, 0.450] | 0.088 [0.087, 0.089] | 0.133 [0.131, 0.140] | 0.198 [0.195, 0.202] | 0.656 [0.635, 0.671] |
| MVCC | 1 | 64 | 0.448 [0.438, 0.461] | 0.090 [0.086, 0.111] | 0.132 [0.130, 0.148] | 0.201 [0.194, 0.249] | 0.671 [0.644, 0.830] |
| MVCC | 128 | 0 | 0.459 [0.448, 0.464] | 0.088 [0.085, 0.091] | 0.138 [0.137, 0.142] | 0.193 [0.188, 0.200] | 0.641 [0.615, 0.654] |
| MVCC | 128 | 1 | 0.453 [0.446, 0.460] | 0.091 [0.085, 0.093] | 0.139 [0.135, 0.143] | 0.200 [0.191, 0.205] | 0.646 [0.630, 0.678] |
| MVCC | 128 | 8 | 0.456 [0.443, 0.463] | 0.087 [0.085, 0.090] | 0.137 [0.136, 0.139] | 0.192 [0.184, 0.204] | 0.628 [0.622, 0.660] |
| MVCC | 128 | 64 | 0.453 [0.440, 0.471] | 0.089 [0.086, 0.092] | 0.138 [0.136, 0.139] | 0.196 [0.189, 0.209] | 0.641 [0.636, 0.675] |
| MVCC | 1024 | 0 | 0.452 [0.451, 0.464] | 0.089 [0.087, 0.092] | 0.140 [0.137, 0.149] | 0.195 [0.188, 0.204] | 0.629 [0.617, 0.653] |
| MVCC | 1024 | 8 | 0.458 [0.435, 0.467] | 0.089 [0.086, 0.091] | 0.141 [0.137, 0.144] | 0.197 [0.183, 0.205] | 0.633 [0.604, 0.654] |
| Single version | 1 | 0 | 0.489 [0.472, 0.499] | 0.091 [0.091, 0.104] | 0.212 [0.207, 0.219] | 0.191 [0.184, 0.211] | 0.429 [0.415, 0.486] |
| Single version | 1 | 1 | 0.495 [0.476, 0.515] | 0.096 [0.093, 0.100] | 0.212 [0.211, 0.220] | 0.195 [0.188, 0.202] | 0.454 [0.434, 0.462] |
| Single version | 1 | 64 | 0.488 [0.479, 0.511] | 0.097 [0.097, 0.102] | 0.214 [0.211, 0.217] | 0.201 [0.191, 0.209] | 0.458 [0.451, 0.473] |
| Single version | 128 | 0 | 0.486 [0.480, 0.494] | 0.092 [0.089, 0.095] | 0.219 [0.212, 0.223] | 0.188 [0.186, 0.196] | 0.420 [0.415, 0.431] |
| Single version | 128 | 1 | 0.491 [0.486, 0.517] | 0.097 [0.096, 0.101] | 0.218 [0.216, 0.238] | 0.199 [0.186, 0.205] | 0.448 [0.408, 0.464] |
| Single version | 128 | 8 | 0.501 [0.479, 0.522] | 0.096 [0.094, 0.099] | 0.220 [0.215, 0.222] | 0.193 [0.184, 0.206] | 0.439 [0.427, 0.448] |
| Single version | 128 | 64 | 0.501 [0.483, 0.515] | 0.098 [0.096, 0.100] | 0.221 [0.217, 0.224] | 0.197 [0.187, 0.203] | 0.441 [0.429, 0.455] |
| Single version | 1024 | 0 | 0.489 [0.481, 0.505] | 0.091 [0.089, 0.094] | 0.217 [0.216, 0.221] | 0.186 [0.182, 0.190] | 0.420 [0.411, 0.430] |
| Single version | 1024 | 8 | 0.502 [0.491, 0.522] | 0.097 [0.094, 0.102] | 0.225 [0.218, 0.234] | 0.193 [0.184, 0.208] | 0.431 [0.411, 0.443] |

The repeat_child_precast export obtains a read-capability local with one pglobal lookup and tref.cast_read before the loop. Each iteration reads the same scalar field and contributes to the checked checksum. The single cast, transaction boundary and loop arithmetic remain in the batch duration; casts and root lookup are absent from the per-iteration body. This sample runs after the original alias and child repeats, so it describes a hot scalar path. Only zero-update rows are seeded single-version controls; nonzero histories can still start from an old physical word. The existing alias metrics retain their original ordering.

## Committed updates

Values are medians [minimum, maximum] across 6 matched trials, in ms per committed update. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1 | 1 | 12.592 [12.515, 12.976] | 12.918 [12.651, 14.383] | 11.027 [10.940, 14.725] | 1.011 [1.005, 1.124] | 1.150 [0.921, 1.305] |
| MVCC | 1 | 64 | 12.965 [12.781, 13.710] | 13.086 [12.872, 13.550] | 11.460 [11.037, 14.564] | 1.004 [0.988, 1.019] | 1.144 [0.884, 1.191] |
| MVCC | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 128 | 1 | 12.919 [12.579, 13.560] | 12.803 [12.587, 13.563] | 11.026 [10.926, 13.716] | 0.986 [0.966, 1.053] | 1.150 [0.955, 1.234] |
| MVCC | 128 | 8 | 12.856 [12.634, 13.351] | 13.024 [12.664, 13.609] | 11.075 [10.868, 11.360] | 1.009 [0.962, 1.059] | 1.185 [1.147, 1.202] |
| MVCC | 128 | 64 | 13.073 [12.760, 13.867] | 13.385 [12.945, 13.733] | 11.345 [11.068, 11.529] | 1.014 [0.968, 1.076] | 1.170 [1.152, 1.236] |
| MVCC | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 12.788 [12.642, 13.578] | 12.878 [12.652, 13.133] | 11.119 [10.969, 11.657] | 0.998 [0.945, 1.026] | 1.156 [1.111, 1.171] |
| Single version | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1 | 1 | 12.840 [12.617, 17.595] | 12.874 [12.517, 14.428] | 11.061 [10.902, 11.131] | 0.998 [0.820, 1.011] | 1.168 [1.146, 1.300] |
| Single version | 1 | 64 | 13.604 [13.281, 14.364] | 13.529 [13.403, 14.386] | 11.149 [10.891, 11.880] | 1.001 [0.939, 1.016] | 1.214 [1.195, 1.239] |
| Single version | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 128 | 1 | 12.837 [12.381, 13.198] | 12.930 [12.688, 16.500] | 11.181 [10.914, 11.428] | 1.022 [0.985, 1.296] | 1.154 [1.138, 1.492] |
| Single version | 128 | 8 | 13.168 [12.945, 13.594] | 13.401 [13.018, 14.277] | 11.038 [10.910, 12.837] | 1.015 [1.000, 1.063] | 1.199 [1.091, 1.232] |
| Single version | 128 | 64 | 13.644 [13.466, 13.902] | 13.574 [13.410, 14.478] | 11.350 [11.102, 11.723] | 0.989 [0.972, 1.066] | 1.211 [1.148, 1.268] |
| Single version | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1024 | 8 | 13.482 [13.361, 19.654] | 13.572 [13.213, 14.483] | 11.554 [11.148, 11.957] | 1.005 [0.672, 1.070] | 1.199 [1.105, 1.245] |

Each update is one native guest transaction through commit/return. The displayed value divides summed native-call time by the exact commit count; sample recording and checksum guards are outside those call clocks. Zero-update rows have no timed commits: per-update durations/accounting and their ratios are N/A. Creation and the seed transaction still perform setup writes outside this window.

## Repeated alias reads after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 4.564 [4.435, 4.669] | 2.419 [2.372, 2.441] | 1.328 [1.310, 1.381] | 0.531 [0.518, 0.537] | 1.812 [1.752, 1.838] |
| MVCC | 1 | 1 | 4.547 [4.464, 4.619] | 2.391 [2.364, 2.476] | 1.325 [1.314, 1.350] | 0.526 [0.515, 0.555] | 1.807 [1.751, 1.862] |
| MVCC | 1 | 64 | 4.560 [4.438, 4.637] | 2.449 [2.377, 2.709] | 1.347 [1.296, 1.362] | 0.537 [0.527, 0.584] | 1.831 [1.777, 2.009] |
| MVCC | 128 | 0 | 5.085 [5.058, 5.233] | 4.005 [3.854, 4.294] | 1.560 [1.528, 1.593] | 0.787 [0.761, 0.820] | 2.590 [2.491, 2.695] |
| MVCC | 128 | 1 | 5.157 [4.980, 5.383] | 4.085 [3.965, 4.321] | 1.551 [1.514, 1.601] | 0.793 [0.785, 0.803] | 2.642 [2.592, 2.700] |
| MVCC | 128 | 8 | 5.170 [5.096, 5.247] | 3.992 [3.953, 4.194] | 1.541 [1.507, 1.571] | 0.781 [0.756, 0.816] | 2.603 [2.580, 2.693] |
| MVCC | 128 | 64 | 5.288 [5.047, 5.411] | 4.067 [3.988, 4.158] | 1.604 [1.542, 2.133] | 0.781 [0.737, 0.803] | 2.566 [1.870, 2.641] |
| MVCC | 1024 | 0 | 5.410 [5.300, 5.608] | 4.211 [4.194, 4.349] | 1.882 [1.854, 1.919] | 0.779 [0.774, 0.810] | 2.248 [2.202, 2.332] |
| MVCC | 1024 | 8 | 5.503 [5.376, 5.711] | 4.295 [4.199, 4.420] | 1.926 [1.855, 1.985] | 0.779 [0.769, 0.800] | 2.236 [2.172, 2.298] |
| Single version | 1 | 0 | 3.749 [3.650, 3.802] | 1.784 [1.763, 1.802] | 1.669 [1.623, 1.711] | 0.476 [0.470, 0.485] | 1.073 [1.053, 1.086] |
| Single version | 1 | 1 | 3.774 [3.660, 3.839] | 1.788 [1.758, 1.872] | 1.678 [1.647, 1.698] | 0.476 [0.467, 0.493] | 1.068 [1.053, 1.102] |
| Single version | 1 | 64 | 3.758 [3.654, 3.812] | 1.813 [1.768, 1.857] | 1.692 [1.637, 1.916] | 0.485 [0.473, 0.492] | 1.072 [0.963, 1.114] |
| Single version | 128 | 0 | 4.389 [4.342, 4.487] | 3.664 [3.626, 3.758] | 2.009 [1.937, 2.021] | 0.839 [0.828, 0.842] | 1.843 [1.809, 1.886] |
| Single version | 128 | 1 | 4.498 [4.407, 4.662] | 3.731 [3.670, 3.861] | 2.016 [2.001, 2.052] | 0.821 [0.811, 0.858] | 1.850 [1.815, 1.912] |
| Single version | 128 | 8 | 4.484 [4.319, 4.534] | 3.746 [3.622, 3.854] | 2.047 [1.962, 2.142] | 0.838 [0.821, 0.862] | 1.845 [1.737, 1.850] |
| Single version | 128 | 64 | 4.530 [4.438, 4.609] | 3.759 [3.694, 3.795] | 2.093 [2.019, 2.156] | 0.824 [0.808, 0.850] | 1.808 [1.713, 1.844] |
| Single version | 1024 | 0 | 4.640 [4.596, 4.891] | 3.892 [3.807, 3.989] | 2.342 [2.313, 2.371] | 0.831 [0.816, 0.866] | 1.675 [1.613, 1.692] |
| Single version | 1024 | 8 | 4.737 [4.678, 4.897] | 3.978 [3.908, 4.062] | 2.403 [2.329, 2.429] | 0.835 [0.811, 0.868] | 1.661 [1.631, 1.684] |

Each batch has 5000 iterations in one current-snapshot transaction. This amortizes host entry/commit overhead, while retaining the guest loop, indexing, casts, resolution and checksum work. It is not isolated scalar-load latency. Read-triggered forwarding-cache work remains inside native call timing. Committed-update count is not measured physical chain length.

## First persistent alias read after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per native transaction. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 11.650 [10.690, 31.260] | 11.700 [10.370, 21.290] | 3.270 [3.040, 4.950] | 0.917 [0.387, 1.846] | 3.443 [2.444, 6.737] |
| MVCC | 1 | 1 | 40.145 [32.970, 65.600] | 44.435 [34.990, 65.191] | 27.345 [18.540, 30.650] | 1.067 [0.651, 1.525] | 1.650 [1.392, 2.491] |
| MVCC | 1 | 64 | 93.505 [85.060, 153.480] | 94.290 [85.670, 141.930] | 15.010 [13.520, 62.500] | 0.965 [0.836, 1.508] | 5.835 [2.271, 7.128] |
| MVCC | 128 | 0 | 12.550 [10.770, 15.930] | 12.120 [11.090, 29.470] | 5.145 [4.220, 5.360] | 1.025 [0.862, 2.111] | 2.578 [2.139, 5.529] |
| MVCC | 128 | 1 | 41.215 [28.760, 72.690] | 46.725 [29.800, 57.600] | 27.475 [19.170, 38.700] | 0.984 [0.678, 1.646] | 1.682 [1.187, 2.676] |
| MVCC | 128 | 8 | 41.985 [33.290, 72.730] | 37.710 [34.810, 109.380] | 16.175 [14.160, 34.620] | 1.024 [0.711, 1.906] | 2.357 [2.170, 3.803] |
| MVCC | 128 | 64 | 105.135 [86.360, 138.370] | 95.885 [83.030, 124.811] | 16.490 [15.760, 19.430] | 0.898 [0.721, 1.223] | 5.813 [5.173, 7.032] |
| MVCC | 1024 | 0 | 12.855 [10.820, 18.290] | 13.125 [11.180, 14.870] | 4.995 [4.590, 6.580] | 0.988 [0.721, 1.185] | 2.635 [1.699, 3.091] |
| MVCC | 1024 | 8 | 40.405 [37.090, 94.530] | 37.655 [33.920, 71.270] | 17.960 [14.580, 53.060] | 0.916 [0.414, 1.655] | 2.160 [0.877, 3.834] |
| Single version | 1 | 0 | 11.365 [10.150, 12.090] | 11.555 [10.750, 13.190] | 4.290 [3.850, 4.970] | 1.034 [0.955, 1.153] | 2.723 [2.598, 2.864] |
| Single version | 1 | 1 | 48.110 [27.200, 78.940] | 58.526 [41.430, 85.570] | 29.890 [16.320, 36.210] | 1.096 [0.829, 2.060] | 2.074 [1.330, 5.243] |
| Single version | 1 | 64 | 35.330 [27.720, 80.520] | 57.385 [30.690, 83.060] | 16.670 [13.060, 34.730] | 1.343 [1.031, 2.267] | 2.841 [1.743, 4.822] |
| Single version | 128 | 0 | 12.015 [11.120, 15.970] | 12.685 [11.660, 16.300] | 5.530 [4.910, 12.560] | 1.015 [0.904, 1.426] | 2.294 [1.298, 2.682] |
| Single version | 128 | 1 | 41.540 [27.360, 60.340] | 46.405 [31.260, 74.140] | 25.355 [15.120, 39.800] | 1.179 [1.050, 1.493] | 1.975 [1.563, 2.305] |
| Single version | 128 | 8 | 32.710 [27.840, 47.690] | 45.825 [31.460, 60.820] | 17.085 [11.460, 28.860] | 1.305 [1.055, 1.880] | 2.420 [2.107, 3.508] |
| Single version | 128 | 64 | 44.970 [28.850, 75.730] | 35.560 [33.960, 79.710] | 18.940 [15.360, 28.340] | 1.004 [0.503, 1.276] | 2.122 [1.345, 3.645] |
| Single version | 1024 | 0 | 14.670 [12.400, 18.340] | 12.940 [12.790, 19.270] | 5.675 [5.380, 6.670] | 0.953 [0.869, 1.051] | 2.336 [1.919, 3.582] |
| Single version | 1024 | 8 | 33.685 [31.960, 89.530] | 45.700 [32.840, 73.510] | 18.135 [12.160, 31.780] | 1.200 [0.821, 2.012] | 2.586 [2.001, 3.386] |

This persistent array → parent → child read precedes the old host-alias read, separate-transaction loops, repeat batches and the post-update full oracle. The later host-alias observation is ordered after it and is not independently cold.

![Absolute update and repeated-alias costs by variant](comparison.png)

Bars show trial medians; error bars show across-trial min/max. Update panels start at zero; read panels use a logarithmic scale.

## Warm OS cache Store reopening before GC

Values are medians [minimum, maximum] across 6 matched trials, in ms per reopen. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 1.755 [1.288, 1.858] | 1.647 [1.290, 4.327] | 1.471 [0.863, 6.058] | 0.989 [0.878, 2.577] | 1.094 [0.272, 2.945] |
| MVCC | 1 | 1 | 1.628 [1.374, 1.972] | 1.566 [1.118, 1.723] | 1.507 [0.857, 11.441] | 0.972 [0.633, 1.065] | 1.009 [0.133, 1.876] |
| MVCC | 1 | 64 | 3.154 [2.888, 3.310] | 3.191 [2.849, 4.296] | 2.307 [1.301, 5.905] | 1.044 [0.912, 1.298] | 1.423 [0.512, 2.930] |
| MVCC | 128 | 0 | 2.124 [1.958, 2.240] | 2.132 [1.804, 4.132] | 1.537 [1.431, 1.633] | 0.993 [0.921, 1.937] | 1.410 [1.260, 2.530] |
| MVCC | 128 | 1 | 2.177 [1.734, 7.619] | 2.125 [1.750, 2.758] | 1.524 [1.480, 1.916] | 1.007 [0.362, 1.113] | 1.395 [1.063, 1.559] |
| MVCC | 128 | 8 | 3.513 [2.708, 6.314] | 2.900 [2.397, 3.003] | 1.622 [1.517, 1.699] | 0.832 [0.466, 1.034] | 1.766 [1.546, 1.938] |
| MVCC | 128 | 64 | 3.781 [3.417, 4.673] | 3.516 [3.270, 4.060] | 2.047 [1.866, 2.410] | 0.925 [0.799, 1.153] | 1.743 [1.396, 1.922] |
| MVCC | 1024 | 0 | 5.951 [5.585, 6.219] | 6.047 [5.657, 6.365] | 3.514 [3.356, 3.670] | 1.001 [0.974, 1.070] | 1.728 [1.604, 1.792] |
| MVCC | 1024 | 8 | 6.865 [6.621, 7.689] | 6.580 [6.527, 7.687] | 3.525 [3.294, 4.011] | 0.985 [0.950, 1.032] | 1.858 [1.719, 2.334] |
| Single version | 1 | 0 | 1.597 [1.398, 1.781] | 1.617 [1.292, 1.751] | 1.149 [0.899, 1.715] | 0.970 [0.924, 1.080] | 1.375 [0.939, 1.543] |
| Single version | 1 | 1 | 1.602 [1.463, 4.766] | 1.726 [1.255, 1.971] | 1.205 [1.091, 1.434] | 0.975 [0.414, 1.246] | 1.388 [1.146, 1.787] |
| Single version | 1 | 64 | 3.237 [2.928, 5.708] | 3.511 [3.226, 4.093] | 1.798 [1.554, 3.728] | 1.070 [0.712, 1.131] | 1.998 [0.927, 2.291] |
| Single version | 128 | 0 | 2.147 [2.065, 2.595] | 2.465 [2.377, 2.951] | 1.886 [1.429, 2.035] | 1.170 [0.942, 1.371] | 1.445 [1.225, 1.698] |
| Single version | 128 | 1 | 2.648 [1.998, 5.822] | 2.129 [1.839, 2.409] | 1.802 [1.461, 1.961] | 0.867 [0.360, 1.041] | 1.240 [1.070, 1.258] |
| Single version | 128 | 8 | 2.903 [2.620, 4.298] | 2.859 [2.545, 4.666] | 1.778 [1.584, 1.858] | 1.029 [0.888, 1.111] | 1.580 [1.524, 2.945] |
| Single version | 128 | 64 | 3.780 [3.296, 4.189] | 3.565 [3.376, 4.030] | 2.408 [2.086, 2.606] | 0.965 [0.806, 1.151] | 1.501 [1.383, 1.693] |
| Single version | 1024 | 0 | 6.165 [5.807, 6.840] | 5.965 [5.709, 6.215] | 3.695 [3.602, 3.938] | 0.945 [0.886, 1.050] | 1.595 [1.549, 1.687] |
| Single version | 1024 | 8 | 7.118 [6.398, 9.852] | 6.727 [6.444, 10.016] | 3.783 [3.513, 4.077] | 0.946 [0.682, 1.565] | 1.798 [1.712, 2.457] |

## Repeated alias reads after reopening

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 3.365 [3.292, 3.460] | 1.247 [1.221, 1.590] | 1.519 [1.493, 1.674] | 0.372 [0.365, 0.468] | 0.814 [0.755, 1.057] |
| MVCC | 1 | 1 | 3.393 [3.344, 3.587] | 1.243 [1.231, 1.669] | 1.508 [1.483, 1.525] | 0.364 [0.347, 0.495] | 0.827 [0.821, 1.095] |
| MVCC | 1 | 64 | 3.426 [3.327, 3.479] | 1.263 [1.219, 1.924] | 1.531 [1.501, 1.570] | 0.370 [0.362, 0.562] | 0.829 [0.794, 1.226] |
| MVCC | 128 | 0 | 3.904 [3.874, 4.081] | 2.750 [2.662, 3.858] | 1.737 [1.712, 1.806] | 0.700 [0.685, 0.945] | 1.581 [1.548, 2.136] |
| MVCC | 128 | 1 | 3.970 [3.853, 4.888] | 2.826 [2.748, 3.029] | 1.760 [1.696, 1.797] | 0.712 [0.620, 0.718] | 1.626 [1.589, 1.685] |
| MVCC | 128 | 8 | 3.967 [3.941, 4.892] | 2.789 [2.762, 2.920] | 1.750 [1.719, 2.355] | 0.706 [0.569, 0.739] | 1.598 [1.198, 1.669] |
| MVCC | 128 | 64 | 4.075 [3.914, 4.257] | 2.839 [2.817, 2.870] | 1.766 [1.717, 1.800] | 0.701 [0.665, 0.721] | 1.618 [1.579, 1.651] |
| MVCC | 1024 | 0 | 4.146 [4.130, 4.273] | 2.980 [2.952, 3.075] | 2.114 [2.091, 2.136] | 0.718 [0.710, 0.723] | 1.412 [1.397, 1.455] |
| MVCC | 1024 | 8 | 4.264 [4.165, 4.566] | 3.048 [2.990, 3.130] | 2.110 [2.060, 2.133] | 0.717 [0.672, 0.732] | 1.451 [1.425, 1.474] |
| Single version | 1 | 0 | 3.743 [3.681, 3.801] | 1.776 [1.732, 1.806] | 1.676 [1.634, 1.796] | 0.476 [0.463, 0.481] | 1.063 [0.985, 1.069] |
| Single version | 1 | 1 | 3.760 [3.653, 3.838] | 1.773 [1.743, 2.004] | 1.673 [1.649, 1.706] | 0.472 [0.468, 0.522] | 1.063 [1.042, 1.175] |
| Single version | 1 | 64 | 3.740 [3.661, 3.785] | 1.771 [1.731, 1.818] | 1.675 [1.634, 1.730] | 0.476 [0.460, 0.485] | 1.058 [1.039, 1.081] |
| Single version | 128 | 0 | 4.554 [4.505, 4.639] | 3.814 [3.743, 3.908] | 2.124 [2.060, 2.191] | 0.836 [0.816, 0.863] | 1.795 [1.709, 1.896] |
| Single version | 128 | 1 | 4.661 [4.563, 6.150] | 3.859 [3.809, 4.672] | 2.100 [2.079, 2.155] | 0.831 [0.760, 0.844] | 1.831 [1.821, 2.167] |
| Single version | 128 | 8 | 4.615 [4.454, 4.664] | 3.852 [3.794, 3.982] | 2.110 [2.060, 2.157] | 0.839 [0.821, 0.868] | 1.842 [1.803, 1.852] |
| Single version | 128 | 64 | 4.683 [4.578, 4.823] | 3.889 [3.799, 3.914] | 2.156 [2.098, 2.189] | 0.831 [0.788, 0.841] | 1.802 [1.774, 1.854] |
| Single version | 1024 | 0 | 4.956 [4.862, 5.084] | 4.171 [4.084, 4.241] | 2.596 [2.555, 2.628] | 0.843 [0.803, 0.861] | 1.606 [1.594, 1.627] |
| Single version | 1024 | 8 | 5.055 [4.942, 6.948] | 4.207 [4.128, 5.854] | 2.639 [2.550, 2.655] | 0.837 [0.594, 1.185] | 1.610 [1.570, 2.218] |

## Quiescent RetainedGraph collection to completion

Values are medians [minimum, maximum] across 6 matched trials, in ms per completed collection. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 49.590 [47.567, 58.605] | 48.740 [47.263, 51.517] | 73.328 [72.217, 79.528] | 0.966 [0.825, 1.077] | 0.661 [0.616, 0.713] |
| MVCC | 1 | 1 | 48.584 [48.049, 50.690] | 50.098 [48.433, 53.660] | 74.751 [73.403, 87.447] | 1.012 [0.983, 1.117] | 0.658 [0.614, 0.718] |
| MVCC | 1 | 64 | 106.721 [105.730, 118.609] | 110.203 [103.677, 134.107] | 185.044 [182.099, 189.770] | 1.003 [0.961, 1.256] | 0.591 [0.569, 0.707] |
| MVCC | 128 | 0 | 163.988 [161.730, 171.423] | 166.818 [162.053, 185.661] | 206.290 [198.188, 218.361] | 1.021 [0.959, 1.083] | 0.806 [0.766, 0.850] |
| MVCC | 128 | 1 | 169.582 [166.979, 172.048] | 173.475 [168.946, 180.844] | 204.742 [199.595, 216.943] | 1.020 [1.009, 1.051] | 0.843 [0.815, 0.861] |
| MVCC | 128 | 8 | 175.474 [170.387, 179.166] | 175.537 [171.760, 183.046] | 218.705 [214.945, 226.887] | 1.006 [0.991, 1.042] | 0.803 [0.766, 0.852] |
| MVCC | 128 | 64 | 228.375 [227.318, 234.899] | 228.682 [224.172, 232.267] | 315.036 [311.098, 325.220] | 0.997 [0.973, 1.020] | 0.719 [0.703, 0.743] |
| MVCC | 1024 | 0 | 1001.933 [992.734, 1035.773] | 1001.042 [995.598, 1027.357] | 1117.112 [1102.125, 1153.908] | 1.000 [0.961, 1.024] | 0.902 [0.871, 0.905] |
| MVCC | 1024 | 8 | 997.462 [990.253, 1005.425] | 1012.135 [989.497, 1406.315] | 1102.191 [1088.080, 1141.478] | 1.010 [0.999, 1.411] | 0.911 [0.891, 1.288] |
| Single version | 1 | 0 | 47.671 [46.896, 49.630] | 47.895 [46.772, 50.031] | 73.793 [72.231, 78.928] | 1.005 [0.997, 1.010] | 0.653 [0.604, 0.692] |
| Single version | 1 | 1 | 50.348 [48.234, 56.855] | 49.232 [47.707, 52.069] | 75.699 [74.710, 78.293] | 0.991 [0.864, 1.028] | 0.653 [0.609, 0.691] |
| Single version | 1 | 64 | 109.879 [105.477, 115.367] | 107.180 [106.064, 133.284] | 183.818 [182.056, 189.172] | 1.000 [0.929, 1.195] | 0.584 [0.567, 0.705] |
| Single version | 128 | 0 | 164.197 [161.609, 169.908] | 170.877 [162.830, 177.795] | 203.734 [198.009, 231.422] | 1.031 [1.002, 1.073] | 0.825 [0.729, 0.898] |
| Single version | 128 | 1 | 169.915 [166.963, 176.910] | 170.325 [167.102, 173.142] | 202.788 [200.784, 210.040] | 0.996 [0.979, 1.015] | 0.835 [0.824, 0.849] |
| Single version | 128 | 8 | 175.542 [168.703, 187.179] | 173.829 [170.310, 177.617] | 214.543 [209.837, 229.450] | 0.996 [0.949, 1.014] | 0.810 [0.754, 0.822] |
| Single version | 128 | 64 | 228.912 [224.821, 239.754] | 229.031 [228.192, 233.961] | 320.615 [315.275, 327.327] | 1.001 [0.971, 1.035] | 0.721 [0.697, 0.735] |
| Single version | 1024 | 0 | 1000.302 [971.147, 1062.440] | 989.775 [981.315, 996.568] | 1116.281 [1094.667, 1125.604] | 0.989 [0.938, 1.018] | 0.890 [0.878, 0.897] |
| Single version | 1024 | 8 | 995.840 [976.733, 1013.687] | 1016.625 [988.615, 1039.159] | 1106.076 [1064.848, 1133.161] | 1.016 [1.001, 1.038] | 0.918 [0.904, 0.938] |

Reopening reuses the compiled Engine/Module and creates a fresh Store, reapplies configuration and instantiates the same module. It is not process startup or an OS/device-cache eviction. GC follows reopening, reads and validation, with host aliases released. Its wall loop includes API calls and driver counter recording; neither GC nor reopening contributes to write/read call clocks.

## Linux write accounting during updates

Values are medians [minimum, maximum] across 6 matched trials, in KiB per committed update. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A |
| MVCC | 1 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 1 | 64 | 41.938 [41.938, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 0 | N/A | N/A | N/A |
| MVCC | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 8 | 55.500 [55.500, 55.500] | 55.500 [55.500, 55.500] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 64 | 41.938 [41.938, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 1024 | 0 | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 55.500 [55.500, 55.500] | 55.500 [55.500, 55.500] | 32.000 [32.000, 32.000] |
| Single version | 1 | 0 | N/A | N/A | N/A |
| Single version | 1 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 1 | 64 | 165.938 [165.938, 165.938] | 165.938 [165.938, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 128 | 0 | N/A | N/A | N/A |
| Single version | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 128 | 8 | 151.500 [151.500, 151.500] | 151.500 [151.500, 151.500] | 32.000 [32.000, 32.000] |
| Single version | 128 | 64 | 165.938 [165.938, 165.938] | 165.938 [165.938, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 1024 | 0 | N/A | N/A | N/A |
| Single version | 1024 | 8 | 151.500 [151.500, 151.500] | 151.500 [151.500, 151.500] | 32.000 [32.000, 32.000] |

## Linux write accounting during post-update reads

Values are medians [minimum, maximum] across 6 matched trials, in KiB per complete read phase. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 64 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 8 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 64 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 8 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 64 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 8 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 64 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 8 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |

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
| MVCC | 1 | 0 | 23.855 [23.676, 23.949] | 23.975 [23.879, 24.105] | 23.135 [23.004, 23.309] |
| MVCC | 1 | 1 | 23.822 [23.715, 24.062] | 24.072 [23.941, 24.117] | 23.150 [23.039, 23.297] |
| MVCC | 1 | 64 | 23.924 [23.816, 24.086] | 24.027 [23.941, 24.090] | 23.172 [23.012, 23.262] |
| MVCC | 128 | 0 | 23.822 [23.719, 23.945] | 24.068 [23.996, 24.094] | 23.342 [23.125, 23.461] |
| MVCC | 128 | 1 | 23.828 [23.738, 23.961] | 24.062 [23.922, 24.129] | 23.275 [23.191, 23.426] |
| MVCC | 128 | 8 | 23.928 [23.828, 23.996] | 24.064 [23.914, 24.105] | 23.299 [23.227, 23.430] |
| MVCC | 128 | 64 | 23.877 [23.711, 23.969] | 24.076 [23.906, 24.113] | 23.266 [23.219, 23.410] |
| MVCC | 1024 | 0 | 25.670 [25.453, 25.824] | 25.990 [25.938, 26.008] | 25.492 [25.453, 25.559] |
| MVCC | 1024 | 8 | 25.574 [25.461, 25.703] | 25.992 [25.793, 26.004] | 25.521 [25.266, 25.570] |
| Single version | 1 | 0 | 23.287 [23.098, 23.531] | 23.637 [23.297, 23.746] | 22.352 [22.176, 22.602] |
| Single version | 1 | 1 | 23.488 [23.312, 23.520] | 23.506 [23.418, 23.594] | 22.504 [22.223, 22.793] |
| Single version | 1 | 64 | 23.428 [23.398, 23.527] | 23.455 [23.367, 23.645] | 22.412 [22.254, 22.703] |
| Single version | 128 | 0 | 23.523 [23.461, 23.574] | 23.664 [23.578, 23.805] | 22.619 [22.418, 22.918] |
| Single version | 128 | 1 | 23.455 [23.301, 23.516] | 23.619 [23.461, 23.648] | 22.867 [22.480, 23.027] |
| Single version | 128 | 8 | 23.488 [23.434, 23.527] | 23.623 [23.578, 23.719] | 22.650 [22.488, 22.930] |
| Single version | 128 | 64 | 23.508 [23.301, 23.648] | 23.477 [23.367, 23.668] | 22.584 [22.375, 22.867] |
| Single version | 1024 | 0 | 25.322 [25.172, 25.387] | 25.627 [25.395, 25.777] | 24.270 [23.008, 24.422] |
| Single version | 1024 | 8 | 25.367 [25.270, 25.430] | 25.639 [25.469, 25.781] | 24.297 [24.012, 24.504] |

## Resident memory before updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 5.084 [5.078, 5.086] | 5.090 [5.082, 5.090] | 4.844 [4.844, 4.910] |
| MVCC | 1 | 1 | 5.086 [5.082, 5.086] | 5.088 [5.086, 5.090] | 4.846 [4.844, 4.848] |
| MVCC | 1 | 64 | 5.086 [5.086, 5.090] | 5.090 [5.086, 5.090] | 4.848 [4.844, 4.914] |
| MVCC | 128 | 0 | 5.086 [5.082, 5.086] | 5.090 [5.090, 5.129] | 5.012 [5.012, 5.012] |
| MVCC | 128 | 1 | 5.086 [5.086, 5.090] | 5.090 [5.086, 5.129] | 5.010 [5.008, 5.012] |
| MVCC | 128 | 8 | 5.086 [5.082, 5.125] | 5.088 [5.086, 5.094] | 5.010 [5.008, 5.012] |
| MVCC | 128 | 64 | 5.086 [5.082, 5.090] | 5.090 [5.090, 5.117] | 5.012 [5.008, 5.012] |
| MVCC | 1024 | 0 | 6.734 [6.734, 6.742] | 6.740 [6.738, 6.746] | 7.131 [7.125, 7.133] |
| MVCC | 1024 | 8 | 6.738 [6.734, 6.742] | 6.738 [6.738, 6.742] | 7.131 [7.129, 7.133] |
| Single version | 1 | 0 | 5.088 [5.086, 5.090] | 5.090 [5.086, 5.094] | 4.850 [4.848, 4.852] |
| Single version | 1 | 1 | 5.090 [5.086, 5.090] | 5.090 [5.090, 5.094] | 4.852 [4.848, 4.918] |
| Single version | 1 | 64 | 5.090 [5.086, 5.094] | 5.090 [5.090, 5.094] | 4.848 [4.848, 4.918] |
| Single version | 128 | 0 | 5.088 [5.086, 5.113] | 5.090 [5.090, 5.094] | 4.916 [4.914, 4.918] |
| Single version | 128 | 1 | 5.090 [5.086, 5.125] | 5.090 [5.090, 5.094] | 4.916 [4.914, 4.945] |
| Single version | 128 | 8 | 5.090 [5.086, 5.094] | 5.092 [5.086, 5.129] | 4.918 [4.914, 4.945] |
| Single version | 128 | 64 | 5.086 [5.086, 5.129] | 5.090 [5.090, 5.094] | 4.918 [4.914, 4.945] |
| Single version | 1024 | 0 | 6.844 [6.840, 6.844] | 6.844 [6.840, 6.848] | 6.488 [5.500, 6.492] |
| Single version | 1024 | 8 | 6.842 [6.840, 6.844] | 6.844 [6.840, 6.848] | 6.492 [6.488, 6.492] |

## Resident memory before updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.770 [18.590, 18.871] | 18.885 [18.789, 19.016] | 18.291 [18.160, 18.398] |
| MVCC | 1 | 1 | 18.738 [18.629, 18.977] | 18.984 [18.852, 19.031] | 18.305 [18.195, 18.453] |
| MVCC | 1 | 64 | 18.838 [18.730, 19.000] | 18.938 [18.855, 19.000] | 18.311 [18.168, 18.414] |
| MVCC | 128 | 0 | 18.736 [18.633, 18.863] | 18.967 [18.906, 18.992] | 18.330 [18.113, 18.449] |
| MVCC | 128 | 1 | 18.740 [18.652, 18.875] | 18.953 [18.836, 19.043] | 18.266 [18.180, 18.418] |
| MVCC | 128 | 8 | 18.842 [18.742, 18.871] | 18.977 [18.828, 19.012] | 18.289 [18.219, 18.418] |
| MVCC | 128 | 64 | 18.791 [18.629, 18.883] | 18.973 [18.816, 19.023] | 18.256 [18.207, 18.398] |
| MVCC | 1024 | 0 | 18.936 [18.719, 19.090] | 19.248 [19.199, 19.266] | 18.359 [18.320, 18.434] |
| MVCC | 1024 | 8 | 18.836 [18.723, 18.969] | 19.252 [19.051, 19.266] | 18.391 [18.133, 18.441] |
| Single version | 1 | 0 | 18.199 [18.008, 18.441] | 18.549 [18.207, 18.656] | 17.500 [17.328, 17.750] |
| Single version | 1 | 1 | 18.398 [18.223, 18.430] | 18.416 [18.328, 18.500] | 17.623 [17.375, 17.941] |
| Single version | 1 | 64 | 18.340 [18.309, 18.438] | 18.365 [18.273, 18.555] | 17.529 [17.402, 17.855] |
| Single version | 128 | 0 | 18.432 [18.371, 18.484] | 18.572 [18.488, 18.715] | 17.703 [17.500, 18.000] |
| Single version | 128 | 1 | 18.350 [18.215, 18.426] | 18.529 [18.371, 18.559] | 17.936 [17.562, 18.113] |
| Single version | 128 | 8 | 18.396 [18.344, 18.438] | 18.520 [18.488, 18.590] | 17.734 [17.570, 18.008] |
| Single version | 128 | 64 | 18.400 [18.211, 18.562] | 18.385 [18.277, 18.578] | 17.668 [17.461, 17.949] |
| Single version | 1024 | 0 | 18.480 [18.328, 18.543] | 18.781 [18.551, 18.934] | 17.781 [17.508, 17.930] |
| Single version | 1024 | 8 | 18.525 [18.430, 18.590] | 18.795 [18.625, 18.934] | 17.805 [17.523, 18.012] |

## Resident memory after updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 23.855 [23.676, 23.949] | 23.975 [23.879, 24.105] | 23.135 [23.004, 23.309] |
| MVCC | 1 | 1 | 24.018 [23.910, 24.258] | 24.268 [24.137, 24.312] | 23.158 [23.047, 23.305] |
| MVCC | 1 | 64 | 24.611 [24.504, 24.773] | 24.715 [24.629, 24.777] | 23.672 [23.512, 23.762] |
| MVCC | 128 | 0 | 23.822 [23.719, 23.945] | 24.068 [23.996, 24.094] | 23.342 [23.125, 23.461] |
| MVCC | 128 | 1 | 24.102 [24.012, 24.234] | 24.361 [24.195, 24.402] | 23.361 [23.277, 23.512] |
| MVCC | 128 | 8 | 24.264 [24.156, 24.324] | 24.393 [24.242, 24.434] | 23.439 [23.383, 23.570] |
| MVCC | 128 | 64 | 24.643 [24.477, 24.734] | 24.842 [24.672, 24.879] | 23.861 [23.797, 23.988] |
| MVCC | 1024 | 0 | 25.670 [25.453, 25.824] | 25.990 [25.938, 26.008] | 25.492 [25.453, 25.559] |
| MVCC | 1024 | 8 | 25.852 [25.738, 25.984] | 26.271 [26.074, 26.285] | 25.592 [25.328, 25.633] |
| Single version | 1 | 0 | 23.287 [23.098, 23.531] | 23.637 [23.297, 23.746] | 22.352 [22.176, 22.602] |
| Single version | 1 | 1 | 23.684 [23.508, 23.715] | 23.701 [23.613, 23.789] | 22.512 [22.230, 22.801] |
| Single version | 1 | 64 | 24.115 [24.086, 24.215] | 24.143 [24.055, 24.332] | 22.924 [22.754, 23.203] |
| Single version | 128 | 0 | 23.523 [23.461, 23.574] | 23.664 [23.578, 23.805] | 22.619 [22.418, 22.918] |
| Single version | 128 | 1 | 23.748 [23.594, 23.832] | 23.912 [23.754, 23.941] | 22.975 [22.609, 23.156] |
| Single version | 128 | 8 | 23.855 [23.781, 23.875] | 23.961 [23.926, 24.066] | 22.834 [22.672, 23.109] |
| Single version | 128 | 64 | 24.287 [24.086, 24.434] | 24.262 [24.152, 24.453] | 23.199 [22.996, 23.488] |
| Single version | 1024 | 0 | 25.322 [25.172, 25.387] | 25.627 [25.395, 25.777] | 24.270 [23.008, 24.422] |
| Single version | 1024 | 8 | 25.617 [25.340, 25.680] | 25.799 [25.668, 26.031] | 24.402 [24.117, 24.609] |

## Resident memory after updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 5.084 [5.078, 5.086] | 5.090 [5.082, 5.090] | 4.844 [4.844, 4.910] |
| MVCC | 1 | 1 | 5.273 [5.270, 5.273] | 5.275 [5.273, 5.277] | 4.846 [4.844, 4.848] |
| MVCC | 1 | 64 | 5.273 [5.273, 5.277] | 5.277 [5.273, 5.277] | 4.848 [4.844, 4.914] |
| MVCC | 128 | 0 | 5.086 [5.082, 5.086] | 5.090 [5.090, 5.129] | 5.012 [5.012, 5.012] |
| MVCC | 128 | 1 | 5.352 [5.352, 5.355] | 5.355 [5.352, 5.395] | 5.088 [5.086, 5.090] |
| MVCC | 128 | 8 | 5.352 [5.348, 5.391] | 5.354 [5.352, 5.359] | 5.088 [5.086, 5.090] |
| MVCC | 128 | 64 | 5.352 [5.348, 5.355] | 5.355 [5.355, 5.383] | 5.090 [5.086, 5.090] |
| MVCC | 1024 | 0 | 6.734 [6.734, 6.742] | 6.740 [6.738, 6.746] | 7.131 [7.125, 7.133] |
| MVCC | 1024 | 8 | 6.953 [6.953, 6.961] | 6.957 [6.953, 6.961] | 7.131 [7.129, 7.133] |
| Single version | 1 | 0 | 5.088 [5.086, 5.090] | 5.090 [5.086, 5.094] | 4.850 [4.848, 4.852] |
| Single version | 1 | 1 | 5.277 [5.273, 5.277] | 5.277 [5.277, 5.281] | 4.852 [4.848, 4.918] |
| Single version | 1 | 64 | 5.277 [5.273, 5.281] | 5.277 [5.277, 5.281] | 4.848 [4.848, 4.918] |
| Single version | 128 | 0 | 5.088 [5.086, 5.113] | 5.090 [5.090, 5.094] | 4.916 [4.914, 4.918] |
| Single version | 128 | 1 | 5.375 [5.371, 5.410] | 5.375 [5.375, 5.379] | 5.035 [5.023, 5.039] |
| Single version | 128 | 8 | 5.375 [5.371, 5.402] | 5.377 [5.352, 5.414] | 5.039 [5.023, 5.039] |
| Single version | 128 | 64 | 5.371 [5.352, 5.414] | 5.375 [5.375, 5.379] | 5.037 [5.023, 5.039] |
| Single version | 1024 | 0 | 6.844 [6.840, 6.844] | 6.844 [6.840, 6.848] | 6.488 [5.500, 6.492] |
| Single version | 1024 | 8 | 7.029 [6.844, 7.031] | 7.029 [6.840, 7.035] | 6.535 [6.531, 6.535] |

## Resident memory after updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.770 [18.590, 18.871] | 18.885 [18.789, 19.016] | 18.291 [18.160, 18.398] |
| MVCC | 1 | 1 | 18.746 [18.637, 18.984] | 18.992 [18.859, 19.039] | 18.312 [18.203, 18.461] |
| MVCC | 1 | 64 | 19.338 [19.230, 19.500] | 19.438 [19.355, 19.500] | 18.811 [18.668, 18.914] |
| MVCC | 128 | 0 | 18.736 [18.633, 18.863] | 18.967 [18.906, 18.992] | 18.330 [18.113, 18.449] |
| MVCC | 128 | 1 | 18.748 [18.660, 18.883] | 18.986 [18.844, 19.051] | 18.273 [18.188, 18.426] |
| MVCC | 128 | 8 | 18.912 [18.805, 18.934] | 19.039 [18.891, 19.074] | 18.352 [18.293, 18.480] |
| MVCC | 128 | 64 | 19.291 [19.129, 19.383] | 19.473 [19.316, 19.523] | 18.773 [18.707, 18.898] |
| MVCC | 1024 | 0 | 18.936 [18.719, 19.090] | 19.248 [19.199, 19.266] | 18.359 [18.320, 18.434] |
| MVCC | 1024 | 8 | 18.898 [18.785, 19.031] | 19.314 [19.113, 19.328] | 18.463 [18.195, 18.504] |
| Single version | 1 | 0 | 18.199 [18.008, 18.441] | 18.549 [18.207, 18.656] | 17.500 [17.328, 17.750] |
| Single version | 1 | 1 | 18.406 [18.230, 18.438] | 18.424 [18.336, 18.508] | 17.631 [17.383, 17.949] |
| Single version | 1 | 64 | 18.840 [18.809, 18.938] | 18.865 [18.773, 19.055] | 18.041 [17.902, 18.355] |
| Single version | 128 | 0 | 18.432 [18.371, 18.484] | 18.572 [18.488, 18.715] | 17.703 [17.500, 18.000] |
| Single version | 128 | 1 | 18.357 [18.223, 18.434] | 18.537 [18.379, 18.566] | 17.943 [17.570, 18.121] |
| Single version | 128 | 8 | 18.475 [18.406, 18.500] | 18.582 [18.551, 18.652] | 17.797 [17.633, 18.070] |
| Single version | 128 | 64 | 18.914 [18.711, 19.062] | 18.885 [18.777, 19.078] | 18.168 [17.961, 18.449] |
| Single version | 1024 | 0 | 18.480 [18.328, 18.543] | 18.781 [18.551, 18.934] | 17.781 [17.508, 17.930] |
| Single version | 1024 | 8 | 18.588 [18.492, 18.652] | 18.857 [18.688, 18.996] | 17.867 [17.586, 18.074] |

## Resident memory immediately after reopening: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 21.273 [21.094, 21.367] | 21.268 [21.172, 21.398] | 20.588 [20.422, 20.660] |
| MVCC | 1 | 1 | 21.357 [21.250, 21.598] | 21.508 [21.352, 21.535] | 20.727 [20.602, 20.832] |
| MVCC | 1 | 64 | 27.256 [27.148, 27.418] | 27.289 [27.203, 27.352] | 26.490 [26.344, 26.594] |
| MVCC | 128 | 0 | 21.236 [21.195, 21.359] | 21.377 [21.285, 21.430] | 20.980 [20.734, 21.051] |
| MVCC | 128 | 1 | 21.365 [21.293, 21.492] | 21.482 [21.328, 21.535] | 21.014 [20.910, 21.137] |
| MVCC | 128 | 8 | 22.287 [22.180, 22.312] | 22.291 [22.141, 22.332] | 21.852 [21.812, 21.957] |
| MVCC | 128 | 64 | 27.260 [27.094, 27.352] | 27.318 [27.164, 27.371] | 26.887 [26.789, 26.973] |
| MVCC | 1024 | 0 | 22.691 [22.414, 22.871] | 22.920 [22.875, 23.172] | 22.602 [22.566, 22.676] |
| MVCC | 1024 | 8 | 23.625 [23.457, 23.953] | 23.838 [23.625, 23.879] | 23.568 [23.297, 23.621] |
| Single version | 1 | 0 | 20.705 [20.516, 20.949] | 20.947 [20.590, 21.039] | 20.025 [19.871, 20.145] |
| Single version | 1 | 1 | 21.037 [20.848, 21.074] | 20.916 [20.828, 21.004] | 20.180 [20.008, 20.453] |
| Single version | 1 | 64 | 26.791 [26.730, 26.859] | 26.748 [26.629, 26.906] | 25.984 [25.836, 26.160] |
| Single version | 128 | 0 | 20.949 [20.906, 21.391] | 21.385 [20.973, 21.531] | 20.344 [20.180, 20.520] |
| Single version | 128 | 1 | 21.018 [20.941, 21.281] | 21.029 [20.973, 21.320] | 20.572 [20.320, 20.742] |
| Single version | 128 | 8 | 21.869 [21.785, 22.277] | 21.842 [21.805, 21.906] | 21.150 [20.914, 21.391] |
| Single version | 128 | 64 | 27.221 [26.898, 27.488] | 27.184 [27.082, 27.383] | 26.223 [25.945, 26.438] |
| Single version | 1024 | 0 | 22.373 [22.215, 22.508] | 22.494 [22.281, 22.902] | 21.400 [21.230, 21.555] |
| Single version | 1024 | 8 | 23.439 [23.352, 23.500] | 23.551 [23.336, 23.719] | 22.398 [22.117, 22.480] |

## Resident memory immediately after reopening: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 2.826 [2.820, 2.828] | 2.832 [2.824, 2.832] | 2.586 [2.586, 2.590] |
| MVCC | 1 | 1 | 2.828 [2.824, 2.828] | 2.830 [2.828, 2.832] | 2.588 [2.586, 2.590] |
| MVCC | 1 | 64 | 2.828 [2.828, 2.832] | 2.832 [2.828, 2.832] | 2.590 [2.586, 2.590] |
| MVCC | 128 | 0 | 2.828 [2.824, 2.828] | 2.832 [2.832, 2.836] | 2.930 [2.930, 2.930] |
| MVCC | 128 | 1 | 2.828 [2.828, 2.832] | 2.832 [2.828, 2.836] | 2.930 [2.926, 2.930] |
| MVCC | 128 | 8 | 2.828 [2.824, 2.828] | 2.830 [2.828, 2.836] | 2.928 [2.926, 2.930] |
| MVCC | 128 | 64 | 2.828 [2.824, 2.832] | 2.832 [2.828, 2.832] | 2.930 [2.926, 2.934] |
| MVCC | 1024 | 0 | 4.043 [3.980, 4.441] | 4.221 [4.207, 4.445] | 4.574 [4.551, 4.598] |
| MVCC | 1024 | 8 | 4.211 [4.047, 4.449] | 4.213 [3.988, 4.238] | 4.566 [4.555, 4.602] |
| Single version | 1 | 0 | 2.830 [2.828, 2.832] | 2.832 [2.828, 2.836] | 2.592 [2.590, 2.594] |
| Single version | 1 | 1 | 2.832 [2.828, 2.832] | 2.832 [2.832, 2.836] | 2.592 [2.590, 2.594] |
| Single version | 1 | 64 | 2.832 [2.828, 2.836] | 2.832 [2.832, 2.836] | 2.590 [2.590, 2.660] |
| Single version | 128 | 0 | 2.830 [2.824, 3.281] | 3.270 [2.836, 3.270] | 2.844 [2.840, 2.848] |
| Single version | 128 | 1 | 2.832 [2.828, 3.277] | 2.832 [2.832, 3.285] | 2.840 [2.656, 2.844] |
| Single version | 128 | 8 | 2.832 [2.828, 3.281] | 2.832 [2.828, 2.836] | 2.635 [2.609, 2.844] |
| Single version | 128 | 64 | 3.285 [2.828, 3.289] | 3.289 [3.281, 3.293] | 2.848 [2.656, 2.848] |
| Single version | 1024 | 0 | 4.250 [4.203, 4.324] | 4.270 [4.254, 4.523] | 3.885 [3.883, 3.898] |
| Single version | 1024 | 8 | 4.328 [4.324, 4.332] | 4.330 [4.328, 4.527] | 3.885 [3.883, 3.887] |

## Resident memory immediately after reopening: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.445 [18.266, 18.547] | 18.436 [18.340, 18.566] | 18.002 [17.836, 18.074] |
| MVCC | 1 | 1 | 18.531 [18.422, 18.770] | 18.678 [18.520, 18.707] | 18.137 [18.016, 18.246] |
| MVCC | 1 | 64 | 24.428 [24.320, 24.590] | 24.457 [24.375, 24.520] | 23.900 [23.758, 24.004] |
| MVCC | 128 | 0 | 18.408 [18.367, 18.535] | 18.545 [18.453, 18.598] | 18.051 [17.805, 18.121] |
| MVCC | 128 | 1 | 18.535 [18.465, 18.664] | 18.650 [18.500, 18.707] | 18.086 [17.980, 18.207] |
| MVCC | 128 | 8 | 19.459 [19.352, 19.484] | 19.461 [19.312, 19.496] | 18.924 [18.883, 19.027] |
| MVCC | 128 | 64 | 24.432 [24.270, 24.523] | 24.488 [24.332, 24.539] | 23.959 [23.859, 24.039] |
| MVCC | 1024 | 0 | 18.588 [18.430, 18.738] | 18.707 [18.645, 18.727] | 18.047 [17.969, 18.082] |
| MVCC | 1024 | 8 | 19.422 [19.359, 19.555] | 19.643 [19.434, 19.660] | 19.008 [18.738, 19.031] |
| Single version | 1 | 0 | 17.875 [17.684, 18.117] | 18.115 [17.758, 18.207] | 17.434 [17.281, 17.551] |
| Single version | 1 | 1 | 18.205 [18.016, 18.242] | 18.084 [17.996, 18.168] | 17.588 [17.418, 17.859] |
| Single version | 1 | 64 | 23.961 [23.898, 24.027] | 23.916 [23.793, 24.074] | 23.389 [23.242, 23.570] |
| Single version | 128 | 0 | 18.115 [18.074, 18.164] | 18.133 [18.098, 18.262] | 17.500 [17.332, 17.672] |
| Single version | 128 | 1 | 18.139 [18.004, 18.215] | 18.193 [18.035, 18.223] | 17.758 [17.477, 17.902] |
| Single version | 128 | 8 | 19.021 [18.953, 19.055] | 19.010 [18.973, 19.074] | 18.471 [18.305, 18.617] |
| Single version | 128 | 64 | 24.055 [23.852, 24.203] | 23.900 [23.793, 24.094] | 23.434 [23.289, 23.590] |
| Single version | 1024 | 0 | 18.129 [18.012, 18.191] | 18.227 [17.996, 18.379] | 17.518 [17.344, 17.668] |
| Single version | 1024 | 8 | 19.111 [19.020, 19.176] | 19.182 [19.008, 19.316] | 18.512 [18.234, 18.598] |

RSS snapshots are optional, approximate `/proc/self/status` accounting converted to bytes, outside timed windows and before reopened guest reads/oracles. They include engine/code, mappings, allocator state and harness allocations; they do not isolate object payload RAM or exact heap size.

## Verification and scope

- Plan order: `rotating three-variant order, reversed in second three rounds`. CPU pin: 14. The controller does not reserve an exclusive core or stop unrelated jobs. Host and per-case load snapshots remain in the raw evidence; paired ranges do not remove all machine noise.
- Per read phase: 100 separate alias transactions and 100 separate direct-child transactions, plus first-alias/host checks where applicable and 5000 repeat iterations per path.
- An additional fixed-field repeat batch casts once before its loop. Its checksum is verified in the initial Store and after reopening; the full graph oracle is unchanged.
- Distinct parents share one child; padding fields per parent: 1. The child starts at 7 and ends at 7 plus the exact committed-update count, including zero. The complete graph and aliases are checked after writes, reopening, GC, and reopening GC results.
- Both visibility profiles read current committed state. There is no pinned old MVCC snapshot across updates, concurrent writer, moving-GC experiment or power-failure test.
- Compilation, instantiation, seeding, initial read warmup and full graph oracles are outside native call timing. Commit and any read-triggered maintenance within the guest/runtime call remain timed.
- Source facts or a source diagram do not by themselves apportion measured costs. No traversal counts or profile-based causal attribution are inferred from timing ratios.
- Analysis rechecks the exact campaign validator, archived runner, build manifest, binaries, plan, every stdout/stderr and validation receipt, then reruns native contracts. Missing variants, duplicate trials, altered checksums or incomplete campaigns are rejected.

## Reproduction and evidence

Campaign: `/home/shisoft/.cache/wasmtime-offset-borrowed-reader-20261112/measured-v2`.

- [Variant summaries](summary.csv) and [pairwise summaries](pairwise_summary.csv).
- [Individual numeric observations](observations.csv) and [matched ratios](pairs.csv).
- [Source, binary, raw-input and analyzer bindings](inputs.json).
- `compare.py build` / `compare.py run` own source preparation and native execution; `analyze.py` owns independent revalidation and tabulation. This generator adds presentation only.
