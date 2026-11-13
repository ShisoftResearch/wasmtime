# Table and offset transaction comparison

Measured whole-runtime profiles using the same native harness, guest program and correctness protocol. This report compares the baseline offset runtime, optimized offsets, and object-table addressing. Timing ratios describe these complete runtime profiles; profiling is needed to apportion their costs.

Campaign scope label: `measured-local-nvme-managed-mutator`. Host: `Linux-7.0.0-30-generic-x86_64-with-glibc2.43`. File-backed storage results do not establish Optane/PMEM behavior or physical device traffic.

| Variant | Runtime source | Addressing |
|---|---|---|
| Baseline offset | `104234e8f31634fb77f21b2c3ad43b0d33e0115d` | PersistentOffset |
| Optimized offset | `b66e224ffef9c6b6fd35c1e37bd25032f345c5f7` | PersistentOffset |
| Object table | `b66e224ffef9c6b6fd35c1e37bd25032f345c5f7` | ObjectTable |

Verified 324 native processes, with 6 matched repetitions per visibility/workload and all three variants. Initial log capacity is 512 blocks of 512 KiB (256 MiB) for every variant. Automatic GC is disabled on every Store. Full graph validation, host-alias checks, repeated-read checksums and completed-GC checks must pass before inclusion.

The tables retain across-trial min/max spreads. These are observed ranges, not confidence intervals or latency-tail estimates. All pairwise comparisons, including baseline/table, are available in the machine-readable summaries.

## Zero-history current-version direct reads

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 2.539 [2.508, 2.891] | 1.598 [1.498, 1.795] | 0.377 [0.372, 0.423] | 0.606 [0.591, 0.716] | 4.087 [3.919, 4.827] |
| MVCC | 128 | 0 | 2.541 [2.519, 2.886] | 1.579 [1.537, 1.753] | 0.394 [0.385, 0.515] | 0.610 [0.568, 0.631] | 3.948 [3.405, 4.116] |
| MVCC | 1024 | 0 | 2.555 [2.496, 3.122] | 1.549 [1.527, 1.709] | 0.401 [0.396, 0.463] | 0.603 [0.547, 0.621] | 3.855 [3.690, 3.960] |
| Single version | 1 | 0 | 2.069 [2.047, 2.136] | 1.053 [1.039, 1.059] | 0.439 [0.434, 0.650] | 0.508 [0.491, 0.516] | 2.394 [1.616, 2.439] |
| Single version | 128 | 0 | 2.070 [2.006, 2.352] | 1.064 [1.046, 1.201] | 0.457 [0.455, 0.647] | 0.509 [0.503, 0.533] | 2.297 [1.857, 2.346] |
| Single version | 1024 | 0 | 2.096 [2.067, 2.686] | 1.075 [1.058, 1.105] | 0.485 [0.479, 0.504] | 0.511 [0.394, 0.534] | 2.200 [2.114, 2.302] |

These cases seed the same graph at value 7 and perform zero update calls. The child has one published version; the metric reuses the existing timed direct-child repeat call, without extracting or forcing a latest physical pointer. It includes pglobal access, casts, a fixed field read, loop/checksum work and one transaction boundary. Warmup and the initial oracle have already touched the graph. This is a warm seeded-version control, not a cold read or an assertion that post-update roots contain the newest physical offset.

## Scalar repeats after one capability cast

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 0.778 [0.770, 0.879] | 0.474 [0.443, 0.555] | 0.149 [0.146, 0.160] | 0.594 [0.569, 0.637] | 3.108 [2.981, 3.610] |
| MVCC | 1 | 1 | 0.777 [0.769, 0.786] | 0.464 [0.458, 0.524] | 0.148 [0.147, 0.185] | 0.598 [0.582, 0.673] | 3.097 [2.524, 3.542] |
| MVCC | 1 | 64 | 0.777 [0.770, 0.859] | 0.472 [0.447, 0.513] | 0.149 [0.147, 0.166] | 0.596 [0.567, 0.638] | 3.097 [2.969, 3.322] |
| MVCC | 128 | 0 | 0.802 [0.778, 0.892] | 0.472 [0.460, 0.508] | 0.154 [0.151, 0.185] | 0.585 [0.569, 0.610] | 3.050 [2.685, 3.110] |
| MVCC | 128 | 1 | 0.775 [0.768, 0.873] | 0.464 [0.451, 0.566] | 0.155 [0.154, 0.173] | 0.593 [0.587, 0.648] | 2.991 [2.934, 3.266] |
| MVCC | 128 | 8 | 0.781 [0.769, 0.851] | 0.471 [0.458, 0.538] | 0.163 [0.153, 0.184] | 0.609 [0.580, 0.699] | 3.029 [2.514, 3.513] |
| MVCC | 128 | 64 | 0.781 [0.776, 0.846] | 0.471 [0.454, 0.514] | 0.159 [0.155, 0.179] | 0.601 [0.584, 0.626] | 2.942 [2.853, 3.068] |
| MVCC | 1024 | 0 | 0.794 [0.772, 0.938] | 0.465 [0.453, 0.488] | 0.156 [0.156, 0.173] | 0.584 [0.520, 0.623] | 2.962 [2.817, 3.088] |
| MVCC | 1024 | 8 | 0.779 [0.775, 0.796] | 0.464 [0.457, 0.506] | 0.159 [0.156, 0.175] | 0.595 [0.587, 0.635] | 2.926 [2.731, 2.992] |
| Single version | 1 | 0 | 0.792 [0.781, 0.818] | 0.486 [0.484, 0.508] | 0.232 [0.228, 0.295] | 0.620 [0.593, 0.642] | 2.117 [1.645, 2.228] |
| Single version | 1 | 1 | 1.263 [1.233, 1.380] | 0.501 [0.494, 0.546] | 0.233 [0.229, 0.264] | 0.400 [0.389, 0.401] | 2.144 [2.062, 2.157] |
| Single version | 1 | 64 | 1.261 [1.243, 1.442] | 0.505 [0.501, 0.540] | 0.238 [0.233, 0.271] | 0.402 [0.348, 0.426] | 2.132 [1.853, 2.311] |
| Single version | 128 | 0 | 0.794 [0.783, 0.903] | 0.490 [0.483, 0.536] | 0.237 [0.234, 0.284] | 0.612 [0.591, 0.626] | 2.080 [1.888, 2.114] |
| Single version | 128 | 1 | 1.266 [1.253, 1.273] | 0.511 [0.499, 0.531] | 0.237 [0.235, 0.317] | 0.405 [0.397, 0.420] | 2.135 [1.635, 2.241] |
| Single version | 128 | 8 | 1.268 [1.213, 1.423] | 0.511 [0.494, 0.605] | 0.238 [0.237, 0.246] | 0.403 [0.360, 0.486] | 2.153 [2.059, 2.540] |
| Single version | 128 | 64 | 1.253 [1.243, 1.394] | 0.503 [0.495, 0.544] | 0.236 [0.236, 0.277] | 0.399 [0.391, 0.408] | 2.112 [1.964, 2.155] |
| Single version | 1024 | 0 | 0.804 [0.800, 1.013] | 0.500 [0.495, 0.556] | 0.245 [0.244, 0.252] | 0.619 [0.494, 0.694] | 2.037 [1.973, 2.281] |
| Single version | 1024 | 8 | 1.265 [1.239, 1.271] | 0.502 [0.487, 0.510] | 0.246 [0.243, 0.250] | 0.398 [0.386, 0.409] | 2.043 [1.979, 2.067] |

The repeat_child_precast export obtains a read-capability local with one pglobal lookup and tref.cast_read before the loop. Each iteration reads the same scalar field and contributes to the checked checksum. The single cast, transaction boundary and loop arithmetic remain in the batch duration; casts and root lookup are absent from the per-iteration body. This sample runs after the original alias and child repeats, so it describes a hot scalar path. Only zero-update rows are seeded single-version controls; nonzero histories can still start from an old physical word. The existing alias metrics retain their original ordering.

## Committed updates

Values are medians [minimum, maximum] across 6 matched trials, in ms per committed update. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1 | 1 | 12.877 [12.669, 15.262] | 12.752 [12.690, 14.848] | 10.993 [10.937, 15.655] | 0.990 [0.836, 1.172] | 1.159 [0.814, 1.355] |
| MVCC | 1 | 64 | 13.426 [12.955, 13.783] | 12.971 [12.854, 13.262] | 11.269 [11.157, 11.510] | 0.981 [0.938, 1.003] | 1.150 [1.138, 1.187] |
| MVCC | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 128 | 1 | 13.268 [12.745, 13.791] | 13.053 [12.759, 13.926] | 11.144 [11.003, 11.293] | 0.991 [0.931, 1.070] | 1.168 [1.145, 1.251] |
| MVCC | 128 | 8 | 13.083 [12.815, 14.138] | 13.212 [12.853, 13.613] | 11.264 [11.187, 16.045] | 1.010 [0.936, 1.028] | 1.157 [0.848, 1.185] |
| MVCC | 128 | 64 | 13.111 [12.940, 13.781] | 13.096 [12.928, 13.461] | 11.213 [11.036, 11.821] | 0.995 [0.969, 1.014] | 1.168 [1.129, 1.193] |
| MVCC | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 12.917 [12.704, 13.173] | 13.211 [12.745, 13.298] | 11.229 [11.032, 12.121] | 1.012 [0.990, 1.040] | 1.159 [1.067, 1.205] |
| Single version | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1 | 1 | 12.736 [12.649, 13.929] | 12.997 [12.729, 13.708] | 11.044 [10.942, 12.469] | 1.002 [0.977, 1.084] | 1.160 [1.092, 1.253] |
| Single version | 1 | 64 | 13.538 [13.365, 14.484] | 13.598 [13.439, 14.669] | 11.327 [11.119, 12.031] | 1.003 [0.933, 1.086] | 1.217 [1.185, 1.219] |
| Single version | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 128 | 1 | 12.889 [12.793, 13.281] | 12.741 [12.666, 12.919] | 11.110 [10.969, 11.210] | 0.989 [0.954, 1.003] | 1.150 [1.133, 1.162] |
| Single version | 128 | 8 | 13.509 [13.287, 14.182] | 13.262 [13.123, 13.299] | 11.528 [10.934, 12.860] | 0.976 [0.936, 1.001] | 1.148 [1.033, 1.211] |
| Single version | 128 | 64 | 13.900 [13.587, 14.164] | 13.699 [13.533, 13.992] | 11.317 [11.222, 12.276] | 0.994 [0.974, 1.013] | 1.203 [1.140, 1.227] |
| Single version | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1024 | 8 | 13.544 [13.356, 13.873] | 13.856 [13.259, 14.774] | 11.261 [11.219, 12.915] | 1.015 [0.990, 1.085] | 1.218 [1.127, 1.311] |

Each update is one native guest transaction through commit/return. The displayed value divides summed native-call time by the exact commit count; sample recording and checksum guards are outside those call clocks. Zero-update rows have no timed commits: per-update durations/accounting and their ratios are N/A. Creation and the seed transaction still perform setup writes outside this window.

## Repeated alias reads after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 8.733 [8.606, 9.860] | 4.892 [4.606, 5.494] | 1.395 [1.370, 1.550] | 0.536 [0.530, 0.625] | 3.357 [3.279, 3.925] |
| MVCC | 1 | 1 | 9.212 [9.058, 9.355] | 4.699 [4.614, 5.715] | 1.394 [1.391, 2.007] | 0.508 [0.500, 0.630] | 3.359 [2.344, 4.083] |
| MVCC | 1 | 64 | 9.174 [9.091, 10.406] | 4.684 [4.604, 5.315] | 1.403 [1.378, 1.666] | 0.507 [0.453, 0.524] | 3.332 [3.190, 3.380] |
| MVCC | 128 | 0 | 8.884 [8.771, 10.003] | 5.335 [5.226, 5.930] | 1.576 [1.538, 2.252] | 0.593 [0.590, 0.608] | 3.374 [2.633, 3.451] |
| MVCC | 128 | 1 | 9.326 [9.213, 10.455] | 5.288 [5.241, 6.166] | 1.592 [1.556, 1.981] | 0.568 [0.562, 0.590] | 3.309 [3.113, 3.396] |
| MVCC | 128 | 8 | 9.737 [9.323, 10.595] | 5.441 [5.244, 6.529] | 1.576 [1.546, 2.066] | 0.577 [0.524, 0.640] | 3.383 [3.022, 3.530] |
| MVCC | 128 | 64 | 9.394 [9.216, 10.281] | 5.293 [5.254, 5.961] | 1.573 [1.561, 1.879] | 0.567 [0.555, 0.580] | 3.348 [3.173, 3.407] |
| MVCC | 1024 | 0 | 9.080 [8.876, 11.136] | 5.463 [5.382, 6.019] | 1.898 [1.885, 2.295] | 0.600 [0.540, 0.613] | 2.864 [2.623, 2.898] |
| MVCC | 1024 | 8 | 9.530 [9.462, 9.679] | 5.652 [5.481, 6.156] | 1.935 [1.914, 2.367] | 0.590 [0.579, 0.638] | 2.880 [2.600, 2.980] |
| Single version | 1 | 0 | 7.765 [7.734, 7.950] | 3.816 [3.786, 3.896] | 1.745 [1.737, 2.518] | 0.491 [0.476, 0.501] | 2.187 [1.504, 2.233] |
| Single version | 1 | 1 | 8.290 [8.148, 9.070] | 3.900 [3.781, 4.318] | 1.780 [1.751, 2.277] | 0.472 [0.455, 0.476] | 2.135 [1.845, 2.239] |
| Single version | 1 | 64 | 8.342 [8.154, 9.060] | 3.906 [3.779, 4.578] | 1.823 [1.726, 2.292] | 0.473 [0.456, 0.545] | 2.108 [1.897, 2.578] |
| Single version | 128 | 0 | 8.111 [7.987, 9.173] | 4.531 [4.471, 5.126] | 2.063 [2.032, 3.092] | 0.558 [0.551, 0.565] | 2.178 [1.658, 2.236] |
| Single version | 128 | 1 | 8.591 [8.490, 8.698] | 4.641 [4.558, 4.686] | 2.096 [2.046, 3.112] | 0.542 [0.529, 0.546] | 2.200 [1.502, 2.268] |
| Single version | 128 | 8 | 8.571 [8.551, 8.780] | 4.678 [4.540, 6.056] | 2.088 [2.052, 3.196] | 0.544 [0.531, 0.690] | 2.220 [1.497, 2.917] |
| Single version | 128 | 64 | 8.672 [8.389, 11.374] | 4.614 [4.554, 5.263] | 2.111 [2.079, 2.779] | 0.539 [0.400, 0.557] | 2.174 [1.894, 2.274] |
| Single version | 1024 | 0 | 8.362 [8.309, 11.099] | 4.797 [4.774, 5.024] | 2.427 [2.413, 2.455] | 0.572 [0.430, 0.605] | 1.972 [1.948, 2.082] |
| Single version | 1024 | 8 | 8.787 [8.639, 8.911] | 4.868 [4.781, 4.934] | 2.450 [2.438, 2.480] | 0.553 [0.549, 0.562] | 1.988 [1.954, 2.012] |

Each batch has 5000 iterations in one current-snapshot transaction. This amortizes host entry/commit overhead, while retaining the guest loop, indexing, casts, resolution and checksum work. It is not isolated scalar-load latency. Read-triggered forwarding-cache work remains inside native call timing. Committed-update count is not measured physical chain length.

## First persistent alias read after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per native transaction. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 12.700 [11.710, 32.820] | 12.465 [11.570, 23.650] | 3.970 [3.220, 6.040] | 0.990 [0.375, 2.020] | 3.338 [2.040, 7.143] |
| MVCC | 1 | 1 | 53.275 [39.660, 63.870] | 51.635 [47.110, 59.100] | 30.370 [26.720, 33.280] | 1.031 [0.854, 1.262] | 1.750 [1.524, 2.042] |
| MVCC | 1 | 64 | 102.145 [93.420, 118.000] | 117.045 [107.040, 138.630] | 22.255 [13.720, 29.380] | 1.137 [1.062, 1.221] | 5.119 [4.719, 8.739] |
| MVCC | 128 | 0 | 14.275 [13.180, 31.680] | 15.125 [12.970, 21.150] | 6.070 [4.550, 8.860] | 0.969 [0.456, 1.459] | 2.426 [1.907, 3.815] |
| MVCC | 128 | 1 | 48.000 [45.560, 60.250] | 47.130 [42.320, 59.980] | 33.540 [26.800, 35.550] | 1.006 [0.702, 1.255] | 1.583 [1.260, 1.696] |
| MVCC | 128 | 8 | 68.790 [38.680, 84.890] | 63.270 [60.020, 80.460] | 27.715 [15.570, 36.390] | 1.053 [0.738, 1.552] | 2.597 [2.096, 4.023] |
| MVCC | 128 | 64 | 91.840 [78.710, 106.220] | 100.040 [94.450, 143.850] | 21.970 [15.340, 28.440] | 1.174 [0.889, 1.585] | 4.794 [3.321, 6.448] |
| MVCC | 1024 | 0 | 14.500 [12.840, 28.570] | 13.010 [12.760, 24.390] | 5.795 [5.430, 10.490] | 0.896 [0.854, 1.192] | 2.286 [2.200, 3.154] |
| MVCC | 1024 | 8 | 63.005 [42.260, 76.500] | 61.401 [49.400, 74.080] | 26.595 [16.200, 40.800] | 1.114 [0.686, 1.429] | 2.142 [1.816, 4.059] |
| Single version | 1 | 0 | 13.375 [12.290, 30.980] | 12.475 [9.870, 13.320] | 4.650 [4.250, 12.380] | 0.826 [0.418, 0.944] | 2.486 [0.797, 3.134] |
| Single version | 1 | 1 | 50.625 [44.440, 57.280] | 57.040 [48.330, 66.371] | 28.560 [24.910, 34.700] | 1.123 [0.958, 1.224] | 1.881 [1.717, 2.279] |
| Single version | 1 | 64 | 51.720 [36.640, 59.800] | 62.270 [33.940, 68.150] | 29.995 [14.700, 40.370] | 1.144 [0.796, 1.608] | 2.068 [1.329, 3.150] |
| Single version | 128 | 0 | 16.090 [13.530, 23.260] | 16.410 [12.150, 25.760] | 6.550 [5.140, 13.750] | 0.981 [0.701, 1.315] | 2.270 [1.873, 3.029] |
| Single version | 128 | 1 | 48.455 [46.560, 54.440] | 52.560 [44.840, 60.840] | 31.255 [29.160, 38.730] | 1.042 [0.928, 1.301] | 1.572 [1.459, 2.086] |
| Single version | 128 | 8 | 53.365 [37.790, 65.260] | 52.450 [35.200, 87.290] | 28.900 [17.961, 36.120] | 1.021 [0.652, 1.684] | 1.671 [1.049, 3.503] |
| Single version | 128 | 64 | 52.000 [41.130, 79.140] | 55.675 [37.040, 72.440] | 28.110 [20.770, 32.980] | 0.955 [0.854, 1.129] | 2.067 [1.783, 2.232] |
| Single version | 1024 | 0 | 15.550 [13.850, 26.830] | 13.920 [13.210, 19.420] | 7.340 [6.270, 8.290] | 0.857 [0.524, 1.402] | 1.915 [1.593, 3.097] |
| Single version | 1024 | 8 | 41.540 [36.170, 59.750] | 53.020 [37.230, 65.950] | 28.930 [20.150, 31.890] | 1.207 [0.623, 1.725] | 1.820 [1.381, 2.930] |

This persistent array → parent → child read precedes the old host-alias read, separate-transaction loops, repeat batches and the post-update full oracle. The later host-alias observation is ordered after it and is not independently cold.

![Absolute update and repeated-alias costs by variant](comparison.png)

Bars show trial medians; error bars show across-trial min/max. Update panels start at zero; read panels use a logarithmic scale.

## Warm OS cache Store reopening before GC

Values are medians [minimum, maximum] across 6 matched trials, in ms per reopen. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 1.930 [1.750, 2.730] | 1.863 [1.766, 2.356] | 1.345 [1.087, 1.613] | 0.992 [0.647, 1.121] | 1.511 [1.141, 1.787] |
| MVCC | 1 | 1 | 1.789 [1.516, 3.349] | 1.765 [1.655, 3.132] | 1.658 [1.608, 1.843] | 0.946 [0.578, 2.066] | 1.021 [0.973, 1.947] |
| MVCC | 1 | 64 | 3.310 [3.073, 4.975] | 3.270 [3.098, 3.622] | 2.042 [1.872, 2.168] | 1.016 [0.623, 1.106] | 1.652 [1.494, 1.767] |
| MVCC | 128 | 0 | 2.493 [2.305, 5.766] | 2.298 [2.244, 2.467] | 1.645 [1.491, 2.054] | 0.957 [0.389, 0.987] | 1.374 [1.201, 1.557] |
| MVCC | 128 | 1 | 2.280 [2.097, 2.593] | 2.232 [1.985, 2.591] | 1.557 [1.495, 2.138] | 0.975 [0.931, 1.000] | 1.391 [1.212, 1.484] |
| MVCC | 128 | 8 | 3.403 [2.837, 6.568] | 3.059 [2.863, 5.489] | 2.227 [1.572, 5.695] | 0.970 [0.443, 1.305] | 1.464 [0.559, 2.378] |
| MVCC | 128 | 64 | 4.438 [3.939, 7.372] | 3.908 [3.492, 7.416] | 2.076 [1.955, 2.394] | 0.985 [0.531, 1.216] | 1.957 [1.635, 3.283] |
| MVCC | 1024 | 0 | 6.038 [5.898, 7.242] | 6.197 [5.947, 6.470] | 3.669 [3.396, 4.913] | 1.006 [0.893, 1.078] | 1.681 [1.317, 1.878] |
| MVCC | 1024 | 8 | 6.723 [6.560, 11.510] | 6.997 [6.920, 9.247] | 3.703 [3.150, 4.752] | 1.054 [0.671, 1.180] | 1.925 [1.624, 2.197] |
| Single version | 1 | 0 | 1.810 [1.528, 2.105] | 1.700 [1.550, 1.791] | 1.250 [0.953, 1.622] | 0.986 [0.793, 1.015] | 1.368 [1.030, 1.627] |
| Single version | 1 | 1 | 1.742 [1.684, 2.366] | 1.741 [1.497, 1.847] | 1.512 [0.944, 1.675] | 0.936 [0.780, 1.052] | 1.123 [1.043, 1.794] |
| Single version | 1 | 64 | 3.186 [3.032, 4.907] | 3.342 [2.885, 4.482] | 2.062 [1.713, 3.107] | 1.017 [0.898, 1.162] | 1.621 [1.443, 1.702] |
| Single version | 128 | 0 | 2.347 [2.270, 2.619] | 2.414 [2.288, 3.207] | 1.956 [1.894, 2.444] | 1.020 [0.959, 1.390] | 1.207 [1.044, 1.654] |
| Single version | 128 | 1 | 2.543 [2.278, 7.248] | 2.235 [1.707, 2.930] | 1.848 [1.785, 1.925] | 0.813 [0.278, 1.183] | 1.206 [0.920, 1.591] |
| Single version | 128 | 8 | 3.689 [3.328, 4.846] | 3.272 [2.872, 4.118] | 1.896 [1.682, 1.958] | 0.920 [0.671, 1.092] | 1.703 [1.525, 2.449] |
| Single version | 128 | 64 | 3.732 [3.552, 6.584] | 3.582 [3.413, 7.340] | 2.361 [2.248, 2.853] | 0.963 [0.781, 1.913] | 1.570 [1.196, 3.157] |
| Single version | 1024 | 0 | 6.250 [6.039, 14.790] | 6.143 [5.834, 6.507] | 3.880 [3.769, 4.125] | 0.987 [0.440, 1.011] | 1.578 [1.518, 1.653] |
| Single version | 1024 | 8 | 7.152 [6.989, 8.937] | 6.848 [6.243, 9.121] | 3.867 [3.711, 3.960] | 0.963 [0.699, 1.273] | 1.744 [1.682, 2.396] |

## Repeated alias reads after reopening

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 7.565 [7.503, 8.408] | 3.672 [3.405, 4.053] | 1.647 [1.564, 2.008] | 0.469 [0.445, 0.529] | 2.143 [1.987, 2.527] |
| MVCC | 1 | 1 | 8.021 [7.904, 9.528] | 3.502 [3.467, 4.076] | 1.569 [1.560, 2.228] | 0.434 [0.428, 0.443] | 2.228 [1.578, 2.611] |
| MVCC | 1 | 64 | 7.993 [7.959, 9.088] | 3.539 [3.437, 3.925] | 1.572 [1.559, 1.867] | 0.438 [0.432, 0.467] | 2.245 [2.102, 2.300] |
| MVCC | 128 | 0 | 8.179 [7.659, 9.357] | 4.070 [3.982, 4.645] | 1.786 [1.746, 2.357] | 0.525 [0.426, 0.532] | 2.236 [1.970, 2.334] |
| MVCC | 128 | 1 | 8.165 [8.071, 9.196] | 4.053 [3.970, 4.923] | 1.844 [1.769, 2.209] | 0.498 [0.484, 0.535] | 2.228 [2.159, 2.289] |
| MVCC | 128 | 8 | 8.595 [8.038, 10.772] | 4.355 [4.051, 5.250] | 2.066 [1.755, 2.389] | 0.512 [0.381, 0.647] | 2.169 [2.045, 2.318] |
| MVCC | 128 | 64 | 8.250 [8.059, 10.521] | 4.061 [4.029, 4.457] | 1.777 [1.747, 2.137] | 0.493 [0.384, 0.502] | 2.273 [2.085, 2.356] |
| MVCC | 1024 | 0 | 7.917 [7.758, 9.127] | 4.265 [4.216, 4.677] | 2.125 [2.114, 2.532] | 0.534 [0.512, 0.555] | 1.992 [1.847, 2.053] |
| MVCC | 1024 | 8 | 8.343 [8.277, 10.235] | 4.281 [4.215, 4.699] | 2.137 [2.120, 2.605] | 0.510 [0.459, 0.521] | 1.989 [1.770, 2.039] |
| Single version | 1 | 0 | 7.845 [7.671, 8.002] | 3.838 [3.785, 4.155] | 1.744 [1.742, 2.538] | 0.490 [0.473, 0.542] | 2.202 [1.491, 2.383] |
| Single version | 1 | 1 | 8.188 [8.037, 9.602] | 3.839 [3.761, 4.224] | 1.760 [1.731, 2.106] | 0.469 [0.412, 0.476] | 2.162 [2.006, 2.229] |
| Single version | 1 | 64 | 8.257 [8.144, 9.083] | 3.870 [3.741, 4.514] | 1.797 [1.747, 2.300] | 0.470 [0.452, 0.544] | 2.126 [1.925, 2.495] |
| Single version | 128 | 0 | 8.244 [8.144, 9.665] | 4.731 [4.568, 5.412] | 2.176 [2.145, 3.367] | 0.567 [0.497, 0.586] | 2.128 [1.607, 2.212] |
| Single version | 128 | 1 | 8.693 [8.561, 9.749] | 4.732 [4.691, 4.769] | 2.186 [2.150, 3.477] | 0.543 [0.489, 0.550] | 2.162 [1.370, 2.218] |
| Single version | 128 | 8 | 8.713 [8.579, 10.878] | 4.799 [4.696, 6.378] | 2.178 [2.142, 2.192] | 0.547 [0.437, 0.743] | 2.215 [2.162, 2.931] |
| Single version | 128 | 64 | 8.752 [8.585, 9.664] | 4.733 [4.654, 5.458] | 2.204 [2.171, 2.488] | 0.549 [0.531, 0.565] | 2.160 [1.998, 2.297] |
| Single version | 1024 | 0 | 8.646 [8.519, 9.918] | 5.057 [5.011, 5.099] | 2.678 [2.653, 2.700] | 0.588 [0.507, 0.594] | 1.891 [1.861, 1.914] |
| Single version | 1024 | 8 | 8.982 [8.953, 9.115] | 5.131 [4.992, 6.865] | 2.678 [2.651, 2.746] | 0.567 [0.558, 0.764] | 1.913 [1.873, 2.536] |

## Quiescent RetainedGraph collection to completion

Values are medians [minimum, maximum] across 6 matched trials, in ms per completed collection. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 48.176 [47.883, 52.390] | 49.978 [47.810, 56.718] | 76.157 [72.679, 86.132] | 1.011 [0.972, 1.185] | 0.655 [0.633, 0.697] |
| MVCC | 1 | 1 | 48.702 [48.519, 53.591] | 49.146 [48.314, 51.213] | 74.787 [73.663, 76.461] | 1.006 [0.902, 1.032] | 0.656 [0.644, 0.684] |
| MVCC | 1 | 64 | 110.784 [106.658, 114.313] | 110.491 [106.775, 125.068] | 188.498 [182.870, 196.588] | 1.003 [0.958, 1.136] | 0.583 [0.566, 0.636] |
| MVCC | 128 | 0 | 171.063 [164.830, 179.893] | 165.673 [162.688, 182.070] | 209.754 [200.544, 230.390] | 0.998 [0.941, 1.012] | 0.800 [0.775, 0.820] |
| MVCC | 128 | 1 | 172.246 [168.117, 177.663] | 176.512 [170.008, 182.367] | 209.641 [205.639, 258.121] | 1.021 [1.002, 1.042] | 0.835 [0.707, 0.855] |
| MVCC | 128 | 8 | 180.979 [172.262, 196.308] | 178.340 [175.078, 187.259] | 220.174 [215.069, 231.585] | 0.987 [0.954, 1.050] | 0.808 [0.787, 0.836] |
| MVCC | 128 | 64 | 231.261 [227.785, 240.276] | 237.440 [228.656, 243.114] | 318.430 [314.413, 333.150] | 1.019 [0.992, 1.049] | 0.741 [0.727, 0.753] |
| MVCC | 1024 | 0 | 1014.056 [993.788, 1054.651] | 1028.417 [1007.722, 1072.427] | 1126.961 [1119.666, 1195.983] | 1.016 [1.003, 1.036] | 0.904 [0.890, 0.927] |
| MVCC | 1024 | 8 | 1011.004 [1000.014, 1024.111] | 1018.330 [1015.472, 1069.421] | 1119.188 [1102.594, 1149.407] | 1.013 [0.992, 1.050] | 0.918 [0.905, 0.930] |
| Single version | 1 | 0 | 48.549 [47.582, 52.332] | 47.976 [47.759, 53.355] | 72.811 [71.711, 78.093] | 0.999 [0.925, 1.051] | 0.659 [0.612, 0.740] |
| Single version | 1 | 1 | 49.186 [48.513, 58.107] | 49.106 [48.510, 53.868] | 76.442 [73.779, 85.905] | 0.994 [0.906, 1.101] | 0.650 [0.627, 0.666] |
| Single version | 1 | 64 | 109.636 [106.056, 113.732] | 109.878 [106.688, 258.230] | 185.638 [183.958, 203.753] | 1.015 [0.965, 2.271] | 0.582 [0.568, 1.396] |
| Single version | 128 | 0 | 167.920 [163.441, 182.579] | 167.916 [163.557, 174.781] | 209.717 [201.748, 218.065] | 0.987 [0.957, 1.033] | 0.802 [0.774, 0.838] |
| Single version | 128 | 1 | 173.136 [171.788, 179.701] | 172.218 [168.682, 177.154] | 205.602 [200.936, 208.032] | 0.992 [0.939, 1.027] | 0.838 [0.815, 0.875] |
| Single version | 128 | 8 | 177.120 [173.438, 181.251] | 177.098 [172.814, 181.213] | 216.130 [214.013, 245.510] | 0.995 [0.965, 1.039] | 0.814 [0.728, 0.833] |
| Single version | 128 | 64 | 236.177 [229.572, 247.198] | 233.715 [229.241, 251.316] | 320.988 [313.228, 331.148] | 0.981 [0.968, 1.095] | 0.741 [0.712, 0.759] |
| Single version | 1024 | 0 | 1014.519 [1000.117, 1086.862] | 1014.794 [1003.276, 1037.642] | 1120.751 [1112.404, 1135.613] | 1.002 [0.934, 1.038] | 0.907 [0.893, 0.930] |
| Single version | 1024 | 8 | 1015.280 [1004.360, 1030.096] | 1036.560 [1008.109, 1060.581] | 1096.971 [1084.774, 1099.479] | 1.014 [0.979, 1.046] | 0.949 [0.920, 0.969] |

Reopening reuses the compiled Engine/Module and creates a fresh Store, reapplies configuration and instantiates the same module. It is not process startup or an OS/device-cache eviction. GC follows reopening, reads and validation, with host aliases released. Its wall loop includes API calls and driver counter recording; neither GC nor reopening contributes to write/read call clocks.

## Linux write accounting during updates

Values are medians [minimum, maximum] across 6 matched trials, in KiB per committed update. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A |
| MVCC | 1 | 1 | 164.000 [40.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 1 | 64 | 41.938 [41.938, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 0 | N/A | N/A | N/A |
| MVCC | 128 | 1 | 164.000 [40.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 8 | 55.500 [55.500, 55.500] | 55.500 [55.500, 55.500] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 64 | 41.938 [40.000, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 1024 | 0 | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 55.500 [55.500, 55.500] | 55.500 [55.500, 55.500] | 32.000 [32.000, 32.000] |
| Single version | 1 | 0 | N/A | N/A | N/A |
| Single version | 1 | 1 | 164.000 [40.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 1 | 64 | 165.938 [43.875, 165.938] | 165.938 [165.938, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 128 | 0 | N/A | N/A | N/A |
| Single version | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 128 | 8 | 151.500 [43.000, 151.500] | 151.500 [151.500, 151.500] | 32.000 [32.000, 32.000] |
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
| MVCC | 128 | 64 | 128.000 [4.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 8 | 128.000 [128.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 64 | 128.000 [4.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 0 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 8 | 128.000 [4.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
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
| MVCC | 1 | 0 | 22.961 [22.715, 23.180] | 23.387 [23.293, 23.520] | 22.572 [22.492, 22.730] |
| MVCC | 1 | 1 | 22.945 [22.223, 23.094] | 23.461 [23.262, 23.523] | 22.648 [22.480, 22.734] |
| MVCC | 1 | 64 | 22.926 [22.855, 23.141] | 23.387 [23.320, 23.520] | 22.557 [22.500, 22.645] |
| MVCC | 128 | 0 | 23.154 [23.039, 23.328] | 23.471 [23.332, 23.508] | 22.689 [22.422, 22.789] |
| MVCC | 128 | 1 | 23.146 [23.020, 23.285] | 23.369 [23.320, 23.637] | 22.811 [22.594, 22.922] |
| MVCC | 128 | 8 | 23.070 [22.992, 23.137] | 23.463 [23.309, 23.559] | 22.793 [22.648, 22.980] |
| MVCC | 128 | 64 | 23.082 [22.359, 23.238] | 23.514 [23.383, 23.527] | 22.738 [22.633, 22.902] |
| MVCC | 1024 | 0 | 24.850 [24.719, 24.988] | 25.188 [25.121, 25.336] | 24.879 [24.535, 24.965] |
| MVCC | 1024 | 8 | 24.863 [24.812, 24.949] | 25.123 [25.016, 25.328] | 24.848 [24.754, 25.059] |
| Single version | 1 | 0 | 22.775 [22.383, 22.938] | 23.035 [22.898, 23.141] | 22.000 [21.789, 22.039] |
| Single version | 1 | 1 | 22.744 [22.398, 22.941] | 23.021 [22.574, 23.074] | 21.936 [21.758, 21.992] |
| Single version | 1 | 64 | 22.740 [22.629, 22.949] | 23.080 [22.949, 23.117] | 21.799 [21.398, 21.934] |
| Single version | 128 | 0 | 22.893 [22.680, 23.031] | 23.215 [22.766, 23.324] | 22.092 [21.746, 22.199] |
| Single version | 128 | 1 | 22.943 [22.812, 23.113] | 23.117 [22.734, 23.184] | 22.074 [21.961, 22.145] |
| Single version | 128 | 8 | 22.924 [22.766, 23.082] | 23.178 [22.797, 23.258] | 22.107 [22.020, 22.227] |
| Single version | 128 | 64 | 22.971 [22.906, 23.051] | 23.154 [23.125, 23.320] | 22.080 [21.551, 22.141] |
| Single version | 1024 | 0 | 24.738 [24.473, 24.984] | 25.004 [24.570, 25.133] | 23.072 [22.145, 23.625] |
| Single version | 1024 | 8 | 24.889 [24.793, 24.973] | 24.977 [24.555, 25.074] | 23.584 [22.516, 23.680] |

## Resident memory before updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 4.873 [4.871, 4.953] | 5.086 [5.082, 5.090] | 4.846 [4.844, 4.848] |
| MVCC | 1 | 1 | 4.875 [4.871, 4.875] | 5.084 [5.082, 5.090] | 4.844 [4.840, 4.910] |
| MVCC | 1 | 64 | 4.875 [4.871, 4.879] | 5.086 [5.082, 5.090] | 4.846 [4.840, 4.848] |
| MVCC | 128 | 0 | 4.984 [4.977, 4.988] | 5.102 [5.086, 5.117] | 5.014 [5.008, 5.016] |
| MVCC | 128 | 1 | 4.988 [4.984, 4.992] | 5.113 [5.086, 5.117] | 5.012 [5.012, 5.016] |
| MVCC | 128 | 8 | 4.988 [4.984, 4.992] | 5.113 [5.086, 5.117] | 5.012 [5.004, 5.020] |
| MVCC | 128 | 64 | 4.984 [4.980, 4.988] | 5.115 [5.090, 5.117] | 5.010 [5.004, 5.016] |
| MVCC | 1024 | 0 | 6.650 [6.648, 6.660] | 6.738 [6.734, 6.746] | 7.131 [7.129, 7.137] |
| MVCC | 1024 | 8 | 6.652 [6.645, 6.656] | 6.738 [6.734, 6.742] | 7.129 [7.125, 7.133] |
| Single version | 1 | 0 | 4.867 [4.863, 4.871] | 5.090 [5.086, 5.090] | 4.852 [4.848, 4.914] |
| Single version | 1 | 1 | 4.871 [4.867, 4.949] | 5.088 [5.082, 5.090] | 4.852 [4.848, 4.914] |
| Single version | 1 | 64 | 4.871 [4.871, 4.875] | 5.090 [5.086, 5.094] | 4.852 [4.848, 4.918] |
| Single version | 128 | 0 | 4.963 [4.949, 4.969] | 5.121 [5.094, 5.121] | 4.902 [4.887, 4.953] |
| Single version | 128 | 1 | 4.969 [4.949, 4.980] | 5.092 [5.090, 5.117] | 4.953 [4.941, 4.953] |
| Single version | 128 | 8 | 4.957 [4.949, 4.980] | 5.104 [5.090, 5.121] | 4.938 [4.891, 4.938] |
| Single version | 128 | 64 | 4.963 [4.953, 4.969] | 5.104 [5.090, 5.121] | 4.938 [4.914, 4.957] |
| Single version | 1024 | 0 | 6.750 [6.742, 6.750] | 6.840 [6.836, 6.844] | 6.000 [5.500, 6.492] |
| Single version | 1024 | 8 | 6.750 [6.746, 6.754] | 6.844 [6.840, 6.844] | 6.488 [5.500, 6.496] |

## Resident memory before updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.066 [17.844, 18.227] | 18.301 [18.207, 18.430] | 17.727 [17.645, 17.887] |
| MVCC | 1 | 1 | 18.070 [17.352, 18.219] | 18.379 [18.172, 18.441] | 17.771 [17.637, 17.887] |
| MVCC | 1 | 64 | 18.053 [17.980, 18.270] | 18.301 [18.234, 18.438] | 17.713 [17.656, 17.797] |
| MVCC | 128 | 0 | 18.170 [18.062, 18.344] | 18.379 [18.246, 18.391] | 17.674 [17.410, 17.781] |
| MVCC | 128 | 1 | 18.158 [18.031, 18.297] | 18.262 [18.227, 18.523] | 17.799 [17.578, 17.910] |
| MVCC | 128 | 8 | 18.082 [18.004, 18.145] | 18.350 [18.191, 18.445] | 17.777 [17.641, 17.973] |
| MVCC | 128 | 64 | 18.098 [17.375, 18.254] | 18.396 [18.293, 18.414] | 17.730 [17.621, 17.898] |
| MVCC | 1024 | 0 | 18.199 [18.066, 18.328] | 18.451 [18.379, 18.598] | 17.748 [17.406, 17.832] |
| MVCC | 1024 | 8 | 18.209 [18.160, 18.297] | 18.387 [18.273, 18.590] | 17.721 [17.625, 17.930] |
| Single version | 1 | 0 | 17.906 [17.520, 18.070] | 17.947 [17.809, 18.051] | 17.098 [16.941, 17.188] |
| Single version | 1 | 1 | 17.873 [17.531, 18.070] | 17.934 [17.488, 17.984] | 17.053 [16.906, 17.145] |
| Single version | 1 | 64 | 17.867 [17.758, 18.078] | 17.992 [17.859, 18.027] | 16.916 [16.547, 17.082] |
| Single version | 128 | 0 | 17.938 [17.715, 18.062] | 18.094 [17.648, 18.203] | 17.158 [16.855, 17.258] |
| Single version | 128 | 1 | 17.971 [17.863, 18.145] | 18.027 [17.645, 18.066] | 17.127 [17.020, 17.191] |
| Single version | 128 | 8 | 17.955 [17.816, 18.125] | 18.088 [17.707, 18.141] | 17.193 [17.082, 17.289] |
| Single version | 128 | 64 | 18.014 [17.941, 18.086] | 18.064 [18.004, 18.203] | 17.137 [16.613, 17.227] |
| Single version | 1024 | 0 | 17.988 [17.723, 18.234] | 18.164 [17.730, 18.297] | 17.076 [16.637, 17.133] |
| Single version | 1024 | 8 | 18.137 [18.043, 18.227] | 18.135 [17.711, 18.234] | 17.100 [16.633, 17.188] |

## Resident memory after updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 22.961 [22.715, 23.180] | 23.387 [23.293, 23.520] | 22.572 [22.492, 22.730] |
| MVCC | 1 | 1 | 23.141 [22.418, 23.289] | 23.656 [23.457, 23.719] | 22.656 [22.488, 22.742] |
| MVCC | 1 | 64 | 23.633 [23.562, 23.848] | 24.074 [24.008, 24.207] | 23.066 [23.000, 23.164] |
| MVCC | 128 | 0 | 23.154 [23.039, 23.328] | 23.471 [23.332, 23.508] | 22.689 [22.422, 22.789] |
| MVCC | 128 | 1 | 23.420 [23.293, 23.559] | 23.643 [23.594, 23.910] | 22.896 [22.680, 23.008] |
| MVCC | 128 | 8 | 23.398 [23.320, 23.465] | 23.791 [23.637, 23.887] | 22.934 [22.789, 23.121] |
| MVCC | 128 | 64 | 23.848 [23.125, 24.004] | 24.279 [24.148, 24.293] | 23.316 [23.211, 23.480] |
| MVCC | 1024 | 0 | 24.850 [24.719, 24.988] | 25.188 [25.121, 25.336] | 24.879 [24.535, 24.965] |
| MVCC | 1024 | 8 | 25.143 [25.094, 25.230] | 25.402 [25.297, 25.609] | 24.910 [24.816, 25.121] |
| Single version | 1 | 0 | 22.775 [22.383, 22.938] | 23.035 [22.898, 23.141] | 22.000 [21.789, 22.039] |
| Single version | 1 | 1 | 22.939 [22.594, 23.137] | 23.217 [22.770, 23.270] | 22.068 [21.891, 22.125] |
| Single version | 1 | 64 | 23.451 [23.336, 23.656] | 23.768 [23.637, 23.805] | 22.424 [21.961, 22.578] |
| Single version | 128 | 0 | 22.893 [22.680, 23.031] | 23.215 [22.766, 23.324] | 22.092 [21.746, 22.199] |
| Single version | 128 | 1 | 23.236 [23.129, 23.426] | 23.391 [23.008, 23.457] | 22.305 [22.129, 22.395] |
| Single version | 128 | 8 | 23.266 [23.137, 23.453] | 23.516 [23.164, 23.586] | 22.414 [22.285, 22.457] |
| Single version | 128 | 64 | 23.777 [23.672, 23.855] | 23.939 [23.891, 24.086] | 22.805 [22.234, 22.887] |
| Single version | 1024 | 0 | 24.738 [24.473, 24.984] | 25.004 [24.570, 25.133] | 23.072 [22.145, 23.625] |
| Single version | 1024 | 8 | 25.041 [24.883, 25.164] | 25.086 [24.809, 25.312] | 23.814 [23.160, 23.910] |

## Resident memory after updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 4.873 [4.871, 4.953] | 5.086 [5.082, 5.090] | 4.846 [4.844, 4.848] |
| MVCC | 1 | 1 | 5.062 [5.059, 5.062] | 5.271 [5.270, 5.277] | 4.844 [4.840, 4.910] |
| MVCC | 1 | 64 | 5.082 [5.078, 5.094] | 5.273 [5.270, 5.277] | 4.865 [4.840, 4.867] |
| MVCC | 128 | 0 | 4.984 [4.977, 4.988] | 5.102 [5.086, 5.117] | 5.014 [5.008, 5.016] |
| MVCC | 128 | 1 | 5.254 [5.250, 5.258] | 5.379 [5.352, 5.383] | 5.090 [5.090, 5.094] |
| MVCC | 128 | 8 | 5.254 [5.250, 5.258] | 5.379 [5.352, 5.383] | 5.090 [5.082, 5.098] |
| MVCC | 128 | 64 | 5.250 [5.246, 5.254] | 5.381 [5.355, 5.383] | 5.088 [5.082, 5.094] |
| MVCC | 1024 | 0 | 6.650 [6.648, 6.660] | 6.738 [6.734, 6.746] | 7.131 [7.129, 7.137] |
| MVCC | 1024 | 8 | 6.871 [6.863, 6.871] | 6.953 [6.953, 6.961] | 7.129 [7.125, 7.133] |
| Single version | 1 | 0 | 4.867 [4.863, 4.871] | 5.090 [5.086, 5.090] | 4.852 [4.848, 4.914] |
| Single version | 1 | 1 | 5.059 [5.055, 5.137] | 5.275 [5.270, 5.277] | 4.852 [4.848, 4.914] |
| Single version | 1 | 64 | 5.078 [5.078, 5.090] | 5.277 [5.273, 5.281] | 4.871 [4.848, 4.918] |
| Single version | 128 | 0 | 4.963 [4.949, 4.969] | 5.121 [5.094, 5.121] | 4.902 [4.887, 4.953] |
| Single version | 128 | 1 | 5.262 [5.242, 5.273] | 5.357 [5.355, 5.383] | 5.070 [5.020, 5.070] |
| Single version | 128 | 8 | 5.260 [5.242, 5.266] | 5.383 [5.355, 5.395] | 5.016 [5.008, 5.059] |
| Single version | 128 | 64 | 5.270 [5.219, 5.273] | 5.385 [5.355, 5.395] | 5.035 [5.016, 5.074] |
| Single version | 1024 | 0 | 6.750 [6.742, 6.750] | 6.840 [6.836, 6.844] | 6.000 [5.500, 6.492] |
| Single version | 1024 | 8 | 6.848 [6.746, 6.941] | 6.938 [6.840, 7.035] | 6.531 [5.957, 6.539] |

## Resident memory after updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.066 [17.844, 18.227] | 18.301 [18.207, 18.430] | 17.727 [17.645, 17.887] |
| MVCC | 1 | 1 | 18.078 [17.359, 18.227] | 18.387 [18.180, 18.449] | 17.779 [17.645, 17.895] |
| MVCC | 1 | 64 | 18.553 [18.480, 18.770] | 18.801 [18.734, 18.938] | 18.213 [18.156, 18.297] |
| MVCC | 128 | 0 | 18.170 [18.062, 18.344] | 18.379 [18.246, 18.391] | 17.674 [17.410, 17.781] |
| MVCC | 128 | 1 | 18.166 [18.039, 18.305] | 18.270 [18.234, 18.531] | 17.807 [17.586, 17.918] |
| MVCC | 128 | 8 | 18.145 [18.066, 18.207] | 18.412 [18.254, 18.508] | 17.840 [17.703, 18.035] |
| MVCC | 128 | 64 | 18.598 [17.875, 18.754] | 18.896 [18.793, 18.914] | 18.232 [18.121, 18.398] |
| MVCC | 1024 | 0 | 18.199 [18.066, 18.328] | 18.451 [18.379, 18.598] | 17.748 [17.406, 17.832] |
| MVCC | 1024 | 8 | 18.271 [18.223, 18.359] | 18.449 [18.336, 18.652] | 17.783 [17.688, 17.992] |
| Single version | 1 | 0 | 17.906 [17.520, 18.070] | 17.947 [17.809, 18.051] | 17.098 [16.941, 17.188] |
| Single version | 1 | 1 | 17.881 [17.539, 18.078] | 17.941 [17.496, 17.992] | 17.186 [17.039, 17.277] |
| Single version | 1 | 64 | 18.367 [18.258, 18.578] | 18.492 [18.359, 18.527] | 17.541 [17.109, 17.707] |
| Single version | 128 | 0 | 17.938 [17.715, 18.062] | 18.094 [17.648, 18.203] | 17.158 [16.855, 17.258] |
| Single version | 128 | 1 | 17.979 [17.871, 18.152] | 18.035 [17.652, 18.074] | 17.260 [17.109, 17.324] |
| Single version | 128 | 8 | 18.018 [17.879, 18.188] | 18.150 [17.770, 18.203] | 17.381 [17.270, 17.422] |
| Single version | 128 | 64 | 18.514 [18.441, 18.586] | 18.564 [18.504, 18.703] | 17.762 [17.176, 17.852] |
| Single version | 1024 | 0 | 17.988 [17.723, 18.234] | 18.164 [17.730, 18.297] | 17.076 [16.637, 17.133] |
| Single version | 1024 | 8 | 18.199 [18.105, 18.289] | 18.197 [17.773, 18.297] | 17.287 [16.758, 17.375] |

## Resident memory immediately after reopening: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 20.543 [20.195, 20.723] | 20.805 [20.711, 20.938] | 20.211 [20.098, 20.273] |
| MVCC | 1 | 1 | 20.605 [20.070, 20.754] | 21.012 [20.797, 21.059] | 20.359 [20.180, 20.520] |
| MVCC | 1 | 64 | 26.486 [26.391, 26.602] | 26.750 [26.699, 26.918] | 26.086 [25.984, 26.168] |
| MVCC | 128 | 0 | 20.885 [20.723, 21.027] | 20.885 [20.777, 20.941] | 20.605 [20.387, 20.754] |
| MVCC | 128 | 1 | 21.047 [20.879, 21.145] | 20.879 [20.840, 21.160] | 20.748 [20.609, 20.867] |
| MVCC | 128 | 8 | 21.729 [21.633, 21.832] | 21.793 [21.629, 21.879] | 21.574 [21.477, 21.637] |
| MVCC | 128 | 64 | 26.838 [26.289, 26.996] | 26.865 [26.766, 26.879] | 26.627 [26.562, 26.715] |
| MVCC | 1024 | 0 | 22.084 [21.762, 22.352] | 22.342 [22.238, 22.457] | 22.234 [22.027, 22.406] |
| MVCC | 1024 | 8 | 23.057 [22.848, 23.180] | 23.188 [23.012, 23.383] | 23.158 [23.066, 23.305] |
| Single version | 1 | 0 | 20.205 [19.801, 20.359] | 20.453 [20.316, 20.559] | 19.795 [19.582, 19.867] |
| Single version | 1 | 1 | 20.305 [19.934, 20.484] | 20.564 [20.109, 20.645] | 19.859 [19.668, 19.941] |
| Single version | 1 | 64 | 26.098 [26.062, 26.285] | 26.420 [26.340, 26.492] | 25.506 [25.168, 25.641] |
| Single version | 128 | 0 | 20.477 [20.055, 20.816] | 20.609 [20.148, 20.707] | 20.131 [19.812, 20.262] |
| Single version | 128 | 1 | 20.713 [20.426, 21.086] | 20.652 [20.266, 20.711] | 20.068 [19.914, 20.285] |
| Single version | 128 | 8 | 21.604 [21.547, 21.887] | 21.533 [21.148, 22.008] | 20.996 [20.883, 21.074] |
| Single version | 128 | 64 | 26.779 [26.504, 26.914] | 26.547 [26.477, 26.672] | 26.146 [25.605, 26.203] |
| Single version | 1024 | 0 | 21.877 [21.602, 22.113] | 22.027 [21.656, 22.219] | 21.074 [20.680, 21.141] |
| Single version | 1024 | 8 | 22.980 [22.879, 23.059] | 23.074 [22.625, 23.145] | 22.035 [21.605, 22.172] |

## Resident memory immediately after reopening: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 2.615 [2.613, 2.695] | 2.828 [2.824, 2.832] | 2.588 [2.586, 2.590] |
| MVCC | 1 | 1 | 2.617 [2.613, 2.617] | 2.826 [2.824, 2.832] | 2.586 [2.582, 2.590] |
| MVCC | 1 | 64 | 2.617 [2.613, 2.621] | 2.828 [2.824, 2.832] | 2.588 [2.582, 2.590] |
| MVCC | 128 | 0 | 2.910 [2.883, 2.930] | 2.828 [2.824, 2.832] | 2.930 [2.926, 2.930] |
| MVCC | 128 | 1 | 2.934 [2.934, 2.957] | 2.826 [2.824, 2.832] | 2.930 [2.926, 2.934] |
| MVCC | 128 | 8 | 2.951 [2.934, 2.957] | 2.824 [2.824, 2.828] | 2.930 [2.926, 2.934] |
| MVCC | 128 | 64 | 2.936 [2.930, 2.977] | 2.828 [2.824, 2.832] | 2.928 [2.922, 2.934] |
| MVCC | 1024 | 0 | 4.115 [3.895, 4.359] | 4.205 [4.203, 4.234] | 4.596 [4.578, 4.602] |
| MVCC | 1024 | 8 | 4.119 [3.902, 4.129] | 4.205 [3.980, 4.211] | 4.586 [4.559, 4.602] |
| Single version | 1 | 0 | 2.609 [2.605, 2.613] | 2.832 [2.828, 2.832] | 2.594 [2.590, 2.656] |
| Single version | 1 | 1 | 2.613 [2.609, 2.691] | 2.830 [2.824, 2.832] | 2.594 [2.590, 2.656] |
| Single version | 1 | 64 | 2.613 [2.613, 2.617] | 2.832 [2.828, 2.836] | 2.594 [2.590, 2.660] |
| Single version | 128 | 0 | 2.803 [2.668, 3.160] | 2.832 [2.828, 2.836] | 2.846 [2.844, 2.852] |
| Single version | 128 | 1 | 2.951 [2.668, 3.152] | 2.832 [2.828, 2.836] | 2.609 [2.609, 2.848] |
| Single version | 128 | 8 | 3.055 [2.949, 3.160] | 2.832 [2.828, 3.277] | 2.844 [2.609, 2.848] |
| Single version | 128 | 64 | 3.178 [2.910, 3.191] | 2.832 [2.828, 2.832] | 2.852 [2.848, 2.855] |
| Single version | 1024 | 0 | 4.229 [4.109, 4.230] | 4.256 [4.207, 4.320] | 3.889 [3.883, 3.895] |
| Single version | 1024 | 8 | 4.238 [4.230, 4.277] | 4.328 [4.324, 4.328] | 3.883 [3.879, 3.898] |

## Resident memory immediately after reopening: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 17.896 [17.582, 18.027] | 17.977 [17.883, 18.105] | 17.621 [17.508, 17.688] |
| MVCC | 1 | 1 | 17.988 [17.457, 18.137] | 18.186 [17.965, 18.234] | 17.775 [17.598, 17.930] |
| MVCC | 1 | 64 | 23.871 [23.773, 23.988] | 23.922 [23.871, 24.094] | 23.498 [23.395, 23.586] |
| MVCC | 128 | 0 | 17.975 [17.840, 18.141] | 18.055 [17.949, 18.113] | 17.676 [17.457, 17.828] |
| MVCC | 128 | 1 | 18.105 [17.945, 18.211] | 18.051 [18.016, 18.336] | 17.820 [17.680, 17.934] |
| MVCC | 128 | 8 | 18.785 [18.699, 18.879] | 18.969 [18.801, 19.055] | 18.643 [18.547, 18.707] |
| MVCC | 128 | 64 | 23.885 [23.359, 24.020] | 24.037 [23.934, 24.055] | 23.695 [23.637, 23.789] |
| MVCC | 1024 | 0 | 18.004 [17.777, 18.102] | 18.139 [18.027, 18.246] | 17.646 [17.430, 17.820] |
| MVCC | 1024 | 8 | 18.939 [18.883, 19.062] | 18.988 [18.859, 19.176] | 18.594 [18.469, 18.703] |
| Single version | 1 | 0 | 17.594 [17.195, 17.750] | 17.623 [17.484, 17.727] | 17.148 [16.992, 17.273] |
| Single version | 1 | 1 | 17.670 [17.324, 17.871] | 17.734 [17.281, 17.812] | 17.234 [17.074, 17.352] |
| Single version | 1 | 64 | 23.482 [23.445, 23.672] | 23.586 [23.504, 23.664] | 22.881 [22.574, 23.047] |
| Single version | 128 | 0 | 17.641 [17.387, 17.742] | 17.777 [17.320, 17.875] | 17.285 [16.965, 17.410] |
| Single version | 128 | 1 | 17.791 [17.680, 17.934] | 17.820 [17.434, 17.875] | 17.400 [17.246, 17.488] |
| Single version | 128 | 8 | 18.600 [18.426, 18.734] | 18.697 [18.316, 18.750] | 18.189 [18.129, 18.398] |
| Single version | 128 | 64 | 23.662 [23.582, 23.738] | 23.715 [23.645, 23.844] | 23.297 [22.754, 23.352] |
| Single version | 1024 | 0 | 17.648 [17.371, 17.895] | 17.818 [17.379, 17.945] | 17.184 [16.785, 17.254] |
| Single version | 1024 | 8 | 18.746 [18.641, 18.824] | 18.746 [18.297, 18.820] | 18.154 [17.719, 18.273] |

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

Campaign: `/home/shisoft/.cache/wasmtime-offset-mutator-fastpath-20261112/measured-v1`.

- [Variant summaries](summary.csv) and [pairwise summaries](pairwise_summary.csv).
- [Individual numeric observations](observations.csv) and [matched ratios](pairs.csv).
- [Source, binary, raw-input and analyzer bindings](inputs.json).
- `compare.py build` / `compare.py run` own source preparation and native execution; `analyze.py` owns independent revalidation and tabulation. This generator adds presentation only.
