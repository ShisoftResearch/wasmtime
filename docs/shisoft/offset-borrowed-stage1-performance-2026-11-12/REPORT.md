# Table and offset transaction comparison

Measured whole-runtime profiles using the same native harness, guest program and correctness protocol. This report compares the baseline offset runtime, optimized offsets, and object-table addressing. Timing ratios describe these complete runtime profiles; profiling is needed to apportion their costs.

Campaign scope label: `borrowed-offset-local-nvme`. Host: `Linux-7.0.0-30-generic-x86_64-with-glibc2.43`. File-backed storage results do not establish Optane/PMEM behavior or physical device traffic.

| Variant | Runtime source | Addressing |
|---|---|---|
| Baseline offset | `f9eb82b768d4b36d18ffcb7e01e884abe8a94c2a` | PersistentOffset |
| Optimized offset | `3a171dc8358dd0c6ba4280320e6227fe6173cef0` | PersistentOffset |
| Object table | `3a171dc8358dd0c6ba4280320e6227fe6173cef0` | ObjectTable |

Verified 324 native processes, with 6 matched repetitions per visibility/workload and all three variants. Initial log capacity is 512 blocks of 512 KiB (256 MiB) for every variant. Automatic GC is disabled on every Store. Full graph validation, host-alias checks, repeated-read checksums and completed-GC checks must pass before inclusion.

The tables retain across-trial min/max spreads. These are observed ranges, not confidence intervals or latency-tail estimates. All pairwise comparisons, including baseline/table, are available in the machine-readable summaries.

## Zero-history current-version direct reads

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 1.534 [1.501, 2.379] | 1.039 [1.031, 1.369] | 0.371 [0.362, 0.555] | 0.682 [0.575, 0.734] | 2.784 [2.467, 3.397] |
| MVCC | 128 | 0 | 1.542 [1.532, 2.021] | 1.077 [1.058, 1.485] | 0.387 [0.383, 1.944] | 0.696 [0.687, 0.735] | 2.753 [0.764, 2.839] |
| MVCC | 1024 | 0 | 1.527 [1.520, 1.594] | 1.061 [1.047, 1.079] | 0.403 [0.397, 0.621] | 0.688 [0.677, 0.705] | 2.631 [1.693, 2.700] |
| Single version | 1 | 0 | 1.048 [1.033, 1.070] | 0.610 [0.601, 0.615] | 0.427 [0.425, 0.443] | 0.579 [0.568, 0.592] | 1.426 [1.378, 1.446] |
| Single version | 128 | 0 | 1.074 [1.025, 1.359] | 0.622 [0.611, 0.862] | 0.449 [0.442, 0.650] | 0.579 [0.463, 0.635] | 1.379 [1.325, 1.429] |
| Single version | 1024 | 0 | 1.071 [1.058, 1.100] | 0.641 [0.629, 0.684] | 0.478 [0.469, 0.481] | 0.601 [0.580, 0.622] | 1.350 [1.307, 1.423] |

These cases seed the same graph at value 7 and perform zero update calls. The child has one published version; the metric reuses the existing timed direct-child repeat call, without extracting or forcing a latest physical pointer. It includes pglobal access, casts, a fixed field read, loop/checksum work and one transaction boundary. Warmup and the initial oracle have already touched the graph. This is a warm seeded-version control, not a cold read or an assertion that post-update roots contain the newest physical offset.

## Scalar repeats after one capability cast

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per fixed-field loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 0.461 [0.446, 1.033] | 0.092 [0.089, 0.139] | 0.135 [0.135, 0.172] | 0.196 [0.134, 0.212] | 0.676 [0.660, 0.808] |
| MVCC | 1 | 1 | 0.462 [0.445, 0.558] | 0.091 [0.089, 0.122] | 0.151 [0.136, 0.175] | 0.200 [0.168, 0.219] | 0.666 [0.538, 0.698] |
| MVCC | 1 | 64 | 0.459 [0.452, 0.506] | 0.091 [0.090, 0.165] | 0.136 [0.134, 0.781] | 0.201 [0.197, 0.325] | 0.670 [0.211, 0.775] |
| MVCC | 128 | 0 | 0.464 [0.460, 0.587] | 0.092 [0.089, 0.124] | 0.141 [0.140, 0.184] | 0.197 [0.191, 0.211] | 0.655 [0.632, 0.674] |
| MVCC | 128 | 1 | 0.466 [0.458, 0.589] | 0.091 [0.089, 0.096] | 0.141 [0.140, 0.191] | 0.195 [0.162, 0.198] | 0.645 [0.501, 0.651] |
| MVCC | 128 | 8 | 0.461 [0.453, 0.552] | 0.091 [0.089, 0.140] | 0.144 [0.140, 0.198] | 0.197 [0.196, 0.254] | 0.639 [0.618, 0.706] |
| MVCC | 128 | 64 | 0.457 [0.450, 0.468] | 0.090 [0.089, 0.094] | 0.141 [0.139, 0.143] | 0.197 [0.193, 0.210] | 0.642 [0.632, 0.677] |
| MVCC | 1024 | 0 | 0.464 [0.447, 0.474] | 0.091 [0.089, 0.096] | 0.144 [0.142, 0.204] | 0.195 [0.193, 0.204] | 0.635 [0.438, 0.662] |
| MVCC | 1024 | 8 | 0.456 [0.446, 0.463] | 0.094 [0.090, 0.137] | 0.143 [0.142, 0.147] | 0.207 [0.199, 0.299] | 0.662 [0.631, 0.937] |
| Single version | 1 | 0 | 0.493 [0.486, 0.499] | 0.094 [0.093, 0.096] | 0.217 [0.215, 0.219] | 0.191 [0.187, 0.195] | 0.433 [0.427, 0.443] |
| Single version | 1 | 1 | 0.515 [0.499, 0.582] | 0.101 [0.099, 0.148] | 0.219 [0.218, 0.286] | 0.202 [0.191, 0.255] | 0.462 [0.448, 0.518] |
| Single version | 1 | 64 | 0.499 [0.489, 0.623] | 0.100 [0.098, 0.127] | 0.219 [0.217, 0.285] | 0.202 [0.195, 0.204] | 0.454 [0.446, 0.467] |
| Single version | 128 | 0 | 0.503 [0.483, 0.593] | 0.095 [0.093, 0.143] | 0.224 [0.220, 0.271] | 0.192 [0.163, 0.241] | 0.423 [0.416, 0.526] |
| Single version | 128 | 1 | 0.504 [0.492, 0.515] | 0.101 [0.099, 0.105] | 0.223 [0.222, 0.225] | 0.200 [0.195, 0.209] | 0.454 [0.443, 0.467] |
| Single version | 128 | 8 | 0.500 [0.492, 0.528] | 0.099 [0.099, 0.100] | 0.226 [0.222, 0.228] | 0.200 [0.188, 0.202] | 0.439 [0.436, 0.451] |
| Single version | 128 | 64 | 0.510 [0.502, 0.581] | 0.101 [0.099, 0.136] | 0.225 [0.221, 0.276] | 0.198 [0.195, 0.235] | 0.449 [0.443, 0.495] |
| Single version | 1024 | 0 | 0.497 [0.492, 0.514] | 0.095 [0.093, 0.096] | 0.225 [0.223, 0.230] | 0.189 [0.187, 0.194] | 0.421 [0.418, 0.426] |
| Single version | 1024 | 8 | 0.516 [0.503, 0.533] | 0.102 [0.099, 0.149] | 0.229 [0.225, 0.259] | 0.197 [0.186, 0.293] | 0.445 [0.431, 0.575] |

The repeat_child_precast export obtains a read-capability local with one pglobal lookup and tref.cast_read before the loop. Each iteration reads the same scalar field and contributes to the checked checksum. The single cast, transaction boundary and loop arithmetic remain in the batch duration; casts and root lookup are absent from the per-iteration body. This sample runs after the original alias and child repeats, so it describes a hot scalar path. Only zero-update rows are seeded single-version controls; nonzero histories can still start from an old physical word. The existing alias metrics retain their original ordering.

## Committed updates

Values are medians [minimum, maximum] across 6 matched trials, in ms per committed update. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1 | 1 | 13.209 [12.605, 20.319] | 12.723 [12.598, 14.214] | 11.190 [10.977, 16.949] | 0.968 [0.686, 1.093] | 1.129 [0.839, 1.155] |
| MVCC | 1 | 64 | 13.199 [12.837, 27.483] | 12.938 [12.757, 28.047] | 11.229 [11.038, 23.667] | 1.000 [0.963, 1.021] | 1.160 [1.136, 1.185] |
| MVCC | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 128 | 1 | 12.777 [12.520, 21.258] | 12.710 [12.649, 12.937] | 11.001 [10.892, 21.053] | 0.992 [0.609, 1.016] | 1.152 [0.615, 1.167] |
| MVCC | 128 | 8 | 12.875 [12.682, 20.530] | 13.067 [12.701, 22.672] | 11.086 [10.895, 17.015] | 1.013 [0.982, 1.104] | 1.179 [1.060, 1.332] |
| MVCC | 128 | 64 | 12.916 [12.755, 15.272] | 13.053 [12.874, 14.210] | 11.114 [11.034, 11.296] | 1.006 [0.887, 1.112] | 1.167 [1.161, 1.288] |
| MVCC | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| MVCC | 1024 | 8 | 12.825 [12.531, 13.079] | 12.804 [12.647, 17.535] | 11.419 [11.028, 12.559] | 1.000 [0.968, 1.399] | 1.140 [1.017, 1.590] |
| Single version | 1 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1 | 1 | 12.596 [12.493, 18.545] | 12.675 [12.510, 15.944] | 11.132 [10.695, 24.413] | 1.005 [0.860, 1.031] | 1.130 [0.653, 1.177] |
| Single version | 1 | 64 | 13.963 [13.268, 23.774] | 13.527 [13.366, 23.236] | 11.414 [11.102, 23.563] | 0.990 [0.941, 1.007] | 1.194 [0.986, 1.223] |
| Single version | 128 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 128 | 1 | 12.733 [12.607, 15.160] | 12.775 [12.681, 12.979] | 11.109 [10.929, 11.772] | 1.001 [0.839, 1.021] | 1.157 [1.077, 1.169] |
| Single version | 128 | 8 | 13.378 [13.193, 14.110] | 13.201 [13.104, 13.614] | 11.524 [10.965, 16.616] | 0.997 [0.934, 1.008] | 1.164 [0.789, 1.202] |
| Single version | 128 | 64 | 13.626 [13.238, 14.815] | 13.876 [13.408, 15.462] | 11.282 [11.167, 11.769] | 1.023 [0.977, 1.053] | 1.231 [1.192, 1.314] |
| Single version | 1024 | 0 | N/A | N/A | N/A | N/A | N/A |
| Single version | 1024 | 8 | 13.492 [13.151, 14.420] | 13.576 [13.333, 22.052] | 11.733 [11.254, 17.143] | 1.005 [0.937, 1.656] | 1.186 [1.026, 1.286] |

Each update is one native guest transaction through commit/return. The displayed value divides summed native-call time by the exact commit count; sample recording and checksum guards are outside those call clocks. Zero-update rows have no timed commits: per-update durations/accounting and their ratios are N/A. Creation and the seed transaction still perform setup writes outside this window.

## Repeated alias reads after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 4.630 [4.584, 5.871] | 3.090 [3.053, 4.051] | 1.363 [1.350, 2.021] | 0.672 [0.659, 0.752] | 2.259 [2.005, 2.593] |
| MVCC | 1 | 1 | 4.798 [4.642, 5.789] | 3.122 [3.089, 5.029] | 1.608 [1.347, 1.977] | 0.663 [0.561, 0.869] | 2.289 [1.652, 2.543] |
| MVCC | 1 | 64 | 4.653 [4.618, 7.142] | 3.103 [3.046, 4.914] | 1.375 [1.348, 2.581] | 0.669 [0.653, 0.688] | 2.259 [1.904, 2.288] |
| MVCC | 128 | 0 | 5.216 [5.148, 6.746] | 4.430 [4.348, 7.573] | 1.586 [1.550, 3.758] | 0.850 [0.821, 1.123] | 2.800 [2.015, 2.808] |
| MVCC | 128 | 1 | 5.278 [5.249, 7.409] | 4.481 [4.409, 4.604] | 1.589 [1.529, 2.539] | 0.844 [0.621, 0.855] | 2.814 [1.813, 2.952] |
| MVCC | 128 | 8 | 5.299 [5.216, 6.781] | 4.503 [4.417, 6.439] | 1.581 [1.538, 3.562] | 0.854 [0.842, 0.950] | 2.866 [1.808, 2.897] |
| MVCC | 128 | 64 | 5.321 [5.181, 5.490] | 4.425 [4.326, 4.580] | 1.573 [1.529, 1.608] | 0.822 [0.796, 0.864] | 2.821 [2.791, 2.901] |
| MVCC | 1024 | 0 | 5.416 [5.354, 6.153] | 4.623 [4.523, 4.765] | 1.916 [1.867, 3.317] | 0.848 [0.774, 0.864] | 2.401 [1.395, 2.462] |
| MVCC | 1024 | 8 | 5.507 [5.447, 5.589] | 4.671 [4.588, 6.567] | 1.918 [1.900, 2.056] | 0.852 [0.828, 1.176] | 2.438 [2.398, 3.194] |
| Single version | 1 | 0 | 3.817 [3.769, 3.873] | 2.451 [2.434, 2.498] | 1.709 [1.694, 1.798] | 0.646 [0.630, 0.655] | 1.436 [1.370, 1.460] |
| Single version | 1 | 1 | 3.887 [3.833, 9.763] | 2.512 [2.477, 5.039] | 1.735 [1.714, 3.237] | 0.643 [0.516, 0.675] | 1.454 [1.444, 1.557] |
| Single version | 1 | 64 | 3.869 [3.838, 4.850] | 2.506 [2.448, 4.047] | 1.732 [1.720, 2.533] | 0.643 [0.621, 0.834] | 1.433 [1.394, 1.598] |
| Single version | 128 | 0 | 4.580 [4.492, 6.931] | 4.002 [3.969, 5.326] | 2.050 [1.987, 3.530] | 0.873 [0.677, 0.907] | 1.942 [1.509, 2.050] |
| Single version | 128 | 1 | 4.631 [4.528, 4.687] | 4.092 [4.046, 4.219] | 2.036 [2.010, 2.074] | 0.889 [0.878, 0.912] | 2.016 [1.976, 2.081] |
| Single version | 128 | 8 | 4.589 [4.499, 4.668] | 4.087 [4.066, 4.134] | 2.043 [2.013, 2.057] | 0.889 [0.875, 0.910] | 2.001 [1.988, 2.038] |
| Single version | 128 | 64 | 4.702 [4.567, 5.718] | 4.096 [4.042, 5.131] | 2.064 [2.020, 3.019] | 0.873 [0.859, 0.899] | 1.986 [1.700, 2.018] |
| Single version | 1024 | 0 | 4.811 [4.790, 4.884] | 4.293 [4.207, 4.430] | 2.384 [2.364, 2.398] | 0.892 [0.861, 0.922] | 1.809 [1.759, 1.865] |
| Single version | 1024 | 8 | 4.903 [4.878, 5.186] | 4.405 [4.341, 6.652] | 2.458 [2.410, 3.392] | 0.890 [0.868, 1.364] | 1.815 [1.755, 1.961] |

Each batch has 5000 iterations in one current-snapshot transaction. This amortizes host entry/commit overhead, while retaining the guest loop, indexing, casts, resolution and checksum work. It is not isolated scalar-load latency. Read-triggered forwarding-cache work remains inside native call timing. Committed-update count is not measured physical chain length.

## First persistent alias read after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per native transaction. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 12.720 [10.070, 41.020] | 10.755 [10.080, 35.860] | 3.815 [3.180, 18.470] | 0.857 [0.765, 1.109] | 2.810 [1.942, 3.409] |
| MVCC | 1 | 1 | 55.085 [41.120, 80.830] | 44.655 [41.190, 69.580] | 29.710 [19.740, 44.270] | 0.949 [0.747, 1.103] | 1.568 [1.488, 2.226] |
| MVCC | 1 | 64 | 98.591 [87.680, 196.990] | 90.905 [87.150, 180.840] | 14.505 [11.380, 47.310] | 0.939 [0.893, 1.026] | 6.259 [3.822, 7.658] |
| MVCC | 128 | 0 | 13.465 [11.310, 35.110] | 12.290 [11.630, 34.860] | 5.500 [4.990, 19.420] | 0.991 [0.812, 1.082] | 2.235 [1.792, 2.745] |
| MVCC | 128 | 1 | 40.950 [28.590, 84.190] | 42.105 [35.820, 52.260] | 24.955 [16.380, 45.510] | 1.058 [0.579, 1.366] | 1.725 [1.072, 2.544] |
| MVCC | 128 | 8 | 38.355 [35.380, 118.700] | 46.870 [36.080, 110.230] | 17.055 [11.320, 57.450] | 1.106 [0.929, 1.530] | 2.685 [1.919, 3.972] |
| MVCC | 128 | 64 | 93.875 [86.510, 138.440] | 89.710 [83.400, 145.720] | 15.750 [13.520, 20.270] | 0.965 [0.623, 1.138] | 6.181 [4.254, 8.805] |
| MVCC | 1024 | 0 | 13.265 [12.110, 14.600] | 12.850 [12.030, 16.200] | 6.250 [5.370, 10.090] | 1.025 [0.824, 1.225] | 2.309 [1.192, 2.519] |
| MVCC | 1024 | 8 | 44.325 [37.460, 61.560] | 47.080 [30.910, 107.140] | 24.315 [16.960, 43.410] | 1.151 [0.565, 2.454] | 1.981 [1.301, 6.317] |
| Single version | 1 | 0 | 10.930 [10.110, 15.440] | 12.020 [11.180, 12.710] | 4.520 [4.040, 4.910] | 1.085 [0.724, 1.257] | 2.665 [2.330, 3.146] |
| Single version | 1 | 1 | 36.230 [29.740, 91.660] | 47.020 [38.050, 93.300] | 20.390 [12.820, 46.590] | 1.245 [1.018, 1.386] | 2.256 [1.871, 3.215] |
| Single version | 1 | 64 | 34.725 [32.130, 113.420] | 37.885 [34.500, 105.450] | 15.750 [14.980, 52.640] | 1.066 [0.738, 1.126] | 2.288 [1.645, 2.497] |
| Single version | 128 | 0 | 13.015 [11.790, 34.580] | 14.580 [12.090, 33.180] | 5.775 [5.500, 15.420] | 1.099 [0.437, 1.309] | 2.352 [2.125, 3.147] |
| Single version | 128 | 1 | 38.100 [31.630, 48.270] | 42.460 [35.430, 57.340] | 28.480 [21.580, 30.330] | 1.167 [0.933, 1.500] | 1.727 [1.168, 1.958] |
| Single version | 128 | 8 | 36.740 [31.000, 40.680] | 34.920 [33.940, 37.360] | 17.280 [15.000, 19.690] | 0.962 [0.847, 1.113] | 2.012 [1.752, 2.410] |
| Single version | 128 | 64 | 40.555 [32.140, 78.140] | 38.620 [34.680, 79.150] | 16.870 [13.540, 28.680] | 1.028 [0.725, 1.192] | 2.361 [1.839, 2.829] |
| Single version | 1024 | 0 | 14.035 [12.440, 17.270] | 14.465 [13.620, 19.800] | 6.085 [5.390, 6.610] | 1.091 [0.789, 1.592] | 2.350 [2.135, 3.673] |
| Single version | 1024 | 8 | 42.405 [29.420, 62.110] | 39.295 [37.250, 109.910] | 20.005 [16.260, 55.900] | 1.052 [0.600, 2.919] | 1.981 [1.265, 2.748] |

This persistent array → parent → child read precedes the old host-alias read, separate-transaction loops, repeat batches and the post-update full oracle. The later host-alias observation is ordered after it and is not independently cold.

![Absolute update and repeated-alias costs by variant](comparison.png)

Bars show trial medians; error bars show across-trial min/max. Update panels start at zero; read panels use a logarithmic scale.

## Warm OS cache Store reopening before GC

Values are medians [minimum, maximum] across 6 matched trials, in ms per reopen. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 1.734 [1.332, 6.868] | 1.505 [1.301, 5.147] | 1.262 [1.018, 4.671] | 0.896 [0.706, 0.996] | 1.111 [1.014, 1.478] |
| MVCC | 1 | 1 | 1.642 [1.270, 4.986] | 1.512 [1.344, 1.698] | 1.338 [1.097, 4.490] | 0.908 [0.298, 1.095] | 1.110 [0.330, 1.323] |
| MVCC | 1 | 64 | 3.739 [2.725, 7.129] | 3.536 [2.744, 6.960] | 1.750 [1.521, 3.954] | 0.960 [0.847, 1.149] | 1.819 [1.386, 3.082] |
| MVCC | 128 | 0 | 2.100 [1.989, 2.207] | 2.075 [1.923, 5.246] | 1.578 [1.454, 3.331] | 1.004 [0.906, 2.377] | 1.389 [0.586, 2.213] |
| MVCC | 128 | 1 | 1.952 [1.584, 4.630] | 1.997 [1.827, 2.132] | 1.464 [1.427, 2.011] | 1.020 [0.416, 1.346] | 1.353 [0.957, 1.470] |
| MVCC | 128 | 8 | 3.388 [2.903, 7.703] | 3.711 [2.808, 7.647] | 1.589 [1.440, 3.048] | 0.997 [0.967, 1.174] | 2.296 [1.804, 3.113] |
| MVCC | 128 | 64 | 4.643 [3.277, 6.391] | 3.843 [3.051, 5.496] | 1.921 [1.568, 2.081] | 0.904 [0.477, 1.183] | 2.000 [1.814, 2.641] |
| MVCC | 1024 | 0 | 5.810 [5.309, 6.791] | 5.829 [5.692, 7.794] | 3.422 [3.258, 6.018] | 0.997 [0.860, 1.468] | 1.688 [0.988, 2.321] |
| MVCC | 1024 | 8 | 6.667 [6.302, 8.191] | 7.935 [6.389, 12.274] | 3.551 [3.278, 3.718] | 1.171 [0.981, 1.948] | 2.298 [1.836, 3.588] |
| Single version | 1 | 0 | 1.409 [1.271, 1.649] | 1.451 [1.184, 1.601] | 1.133 [1.083, 1.286] | 0.986 [0.919, 1.057] | 1.225 [1.006, 1.397] |
| Single version | 1 | 1 | 1.551 [1.327, 3.817] | 1.559 [1.369, 2.001] | 1.137 [1.065, 4.963] | 1.032 [0.524, 1.054] | 1.328 [0.403, 1.472] |
| Single version | 1 | 64 | 3.714 [2.911, 8.083] | 3.650 [2.827, 6.273] | 1.565 [1.399, 6.029] | 0.903 [0.776, 1.362] | 2.001 [1.041, 3.877] |
| Single version | 128 | 0 | 2.181 [2.013, 5.907] | 2.176 [1.923, 6.118] | 1.629 [1.345, 4.263] | 0.977 [0.846, 1.062] | 1.328 [1.224, 1.676] |
| Single version | 128 | 1 | 2.022 [1.893, 2.173] | 2.067 [1.948, 2.160] | 1.634 [1.395, 1.827] | 0.998 [0.984, 1.074] | 1.284 [1.136, 1.396] |
| Single version | 128 | 8 | 3.099 [2.181, 4.688] | 3.435 [2.998, 5.093] | 1.724 [1.511, 1.829] | 0.997 [0.814, 2.081] | 2.117 [1.653, 3.060] |
| Single version | 128 | 64 | 4.463 [3.244, 6.388] | 4.285 [3.320, 5.923] | 2.031 [1.942, 2.471] | 0.991 [0.759, 1.175] | 1.988 [1.694, 2.993] |
| Single version | 1024 | 0 | 5.966 [5.756, 6.043] | 5.994 [5.759, 6.135] | 3.692 [3.580, 6.975] | 0.999 [0.990, 1.048] | 1.624 [0.826, 1.677] |
| Single version | 1024 | 8 | 6.790 [6.588, 9.809] | 7.675 [6.717, 10.009] | 3.831 [3.599, 5.361] | 1.019 [0.685, 1.510] | 1.928 [1.268, 2.262] |

## Repeated alias reads after reopening

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 3.454 [3.413, 5.631] | 1.897 [1.876, 5.154] | 1.541 [1.525, 2.896] | 0.551 [0.501, 0.915] | 1.230 [1.223, 1.780] |
| MVCC | 1 | 1 | 3.504 [3.402, 4.309] | 1.909 [1.899, 2.351] | 1.545 [1.534, 4.390] | 0.545 [0.464, 0.560] | 1.234 [0.536, 1.246] |
| MVCC | 1 | 64 | 3.471 [3.448, 4.500] | 1.919 [1.887, 4.327] | 1.541 [1.523, 2.234] | 0.554 [0.543, 0.962] | 1.245 [1.232, 1.937] |
| MVCC | 128 | 0 | 4.002 [3.963, 5.251] | 3.189 [3.137, 4.014] | 1.791 [1.736, 4.684] | 0.793 [0.765, 0.803] | 1.776 [0.857, 1.807] |
| MVCC | 128 | 1 | 4.052 [4.017, 7.553] | 3.282 [3.195, 3.358] | 1.769 [1.722, 2.751] | 0.805 [0.445, 0.826] | 1.845 [1.221, 1.942] |
| MVCC | 128 | 8 | 4.068 [3.990, 5.098] | 3.266 [3.218, 4.899] | 1.758 [1.742, 2.774] | 0.806 [0.778, 0.961] | 1.845 [1.766, 1.875] |
| MVCC | 128 | 64 | 4.098 [4.009, 4.178] | 3.215 [3.174, 3.336] | 1.758 [1.731, 1.781] | 0.784 [0.771, 0.832] | 1.843 [1.807, 1.895] |
| MVCC | 1024 | 0 | 4.190 [4.164, 4.425] | 3.393 [3.317, 3.825] | 2.143 [2.118, 3.533] | 0.808 [0.772, 0.899] | 1.576 [0.967, 1.779] |
| MVCC | 1024 | 8 | 4.241 [4.194, 4.325] | 3.540 [3.387, 5.061] | 2.133 [2.094, 2.349] | 0.838 [0.790, 1.192] | 1.684 [1.593, 2.303] |
| Single version | 1 | 0 | 3.831 [3.796, 3.870] | 2.443 [2.418, 2.468] | 1.700 [1.695, 1.708] | 0.639 [0.628, 0.645] | 1.439 [1.422, 1.446] |
| Single version | 1 | 1 | 3.874 [3.807, 10.077] | 2.477 [2.410, 4.055] | 1.709 [1.701, 2.919] | 0.634 [0.402, 0.652] | 1.434 [1.389, 1.466] |
| Single version | 1 | 64 | 3.842 [3.775, 5.756] | 2.467 [2.418, 3.319] | 1.767 [1.683, 2.520] | 0.633 [0.577, 0.653] | 1.401 [1.317, 1.451] |
| Single version | 128 | 0 | 5.253 [4.670, 6.807] | 4.163 [4.113, 6.405] | 2.143 [2.101, 3.535] | 0.877 [0.654, 0.941] | 1.937 [1.812, 1.997] |
| Single version | 128 | 1 | 4.765 [4.662, 4.787] | 4.222 [4.185, 4.537] | 2.141 [2.109, 2.179] | 0.891 [0.874, 0.948] | 1.975 [1.940, 2.122] |
| Single version | 128 | 8 | 4.694 [4.674, 5.002] | 4.194 [4.132, 4.255] | 2.124 [2.113, 2.162] | 0.889 [0.843, 0.904] | 1.967 [1.939, 2.014] |
| Single version | 128 | 64 | 4.826 [4.701, 5.545] | 4.231 [4.172, 5.417] | 2.165 [2.100, 3.319] | 0.880 [0.846, 0.977] | 1.946 [1.632, 2.006] |
| Single version | 1024 | 0 | 5.107 [5.074, 5.302] | 4.562 [4.490, 4.629] | 2.663 [2.620, 2.785] | 0.896 [0.861, 0.901] | 1.724 [1.639, 1.751] |
| Single version | 1024 | 8 | 5.161 [5.105, 5.192] | 4.641 [4.565, 6.373] | 3.136 [2.661, 3.859] | 0.903 [0.881, 1.243] | 1.683 [1.276, 1.850] |

## Quiescent RetainedGraph collection to completion

Values are medians [minimum, maximum] across 6 matched trials, in ms per completed collection. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial optimized/comparator ratios. Below 1 favors optimized offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table | Optimized / baseline | Optimized / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 52.771 [46.772, 122.494] | 48.289 [47.030, 78.684] | 72.961 [71.286, 207.027] | 0.934 [0.642, 1.038] | 0.657 [0.380, 0.700] |
| MVCC | 1 | 1 | 51.322 [48.856, 81.275] | 50.397 [48.559, 103.296] | 76.012 [73.987, 103.750] | 1.008 [0.799, 1.271] | 0.672 [0.641, 0.996] |
| MVCC | 1 | 64 | 111.165 [108.861, 151.848] | 107.960 [104.977, 273.724] | 190.285 [182.129, 381.167] | 0.983 [0.926, 1.803] | 0.574 [0.526, 0.718] |
| MVCC | 128 | 0 | 166.827 [162.116, 306.208] | 166.303 [163.747, 275.023] | 207.422 [199.178, 340.911] | 0.998 [0.898, 1.036] | 0.802 [0.787, 0.860] |
| MVCC | 128 | 1 | 171.454 [168.776, 310.514] | 171.738 [169.934, 221.437] | 205.475 [202.438, 262.471] | 1.000 [0.561, 1.289] | 0.831 [0.664, 1.093] |
| MVCC | 128 | 8 | 176.269 [172.396, 301.996] | 175.858 [172.127, 307.361] | 223.974 [216.722, 394.976] | 1.008 [0.972, 1.029] | 0.781 [0.768, 0.826] |
| MVCC | 128 | 64 | 230.179 [228.159, 271.941] | 229.562 [224.441, 233.758] | 317.272 [309.205, 324.159] | 0.987 [0.836, 1.024] | 0.731 [0.701, 0.756] |
| MVCC | 1024 | 0 | 1017.605 [982.600, 1062.055] | 994.035 [987.987, 1054.939] | 1145.585 [1129.398, 1361.796] | 0.995 [0.936, 1.026] | 0.872 [0.726, 0.929] |
| MVCC | 1024 | 8 | 1014.663 [998.425, 1020.708] | 1021.179 [1004.481, 1130.127] | 1114.710 [1089.344, 1159.786] | 1.008 [0.994, 1.108] | 0.921 [0.882, 0.978] |
| Single version | 1 | 0 | 48.943 [47.237, 51.631] | 47.911 [46.763, 50.688] | 71.999 [71.741, 73.424] | 0.983 [0.909, 1.073] | 0.660 [0.650, 0.707] |
| Single version | 1 | 1 | 48.568 [47.686, 108.058] | 48.668 [47.942, 67.103] | 74.954 [74.179, 128.711] | 1.002 [0.621, 1.018] | 0.644 [0.521, 0.701] |
| Single version | 1 | 64 | 110.731 [106.455, 184.319] | 108.473 [105.060, 158.719] | 190.811 [187.287, 248.068] | 0.988 [0.861, 1.019] | 0.572 [0.541, 0.640] |
| Single version | 128 | 0 | 172.909 [161.881, 297.855] | 167.269 [164.426, 323.234] | 203.544 [200.942, 357.312] | 0.990 [0.806, 1.085] | 0.823 [0.808, 0.905] |
| Single version | 128 | 1 | 171.634 [167.973, 173.240] | 174.349 [170.116, 180.760] | 208.847 [202.522, 217.439] | 1.013 [1.009, 1.049] | 0.838 [0.829, 0.854] |
| Single version | 128 | 8 | 175.164 [172.750, 177.238] | 178.861 [174.330, 192.723] | 215.787 [215.040, 229.315] | 1.018 [1.009, 1.116] | 0.825 [0.780, 0.894] |
| Single version | 128 | 64 | 237.732 [224.232, 292.973] | 231.043 [227.409, 263.161] | 327.025 [316.438, 336.335] | 0.992 [0.781, 1.076] | 0.716 [0.695, 0.782] |
| Single version | 1024 | 0 | 998.650 [985.112, 1009.486] | 1008.273 [994.529, 1239.031] | 1124.514 [1109.611, 1165.521] | 1.009 [0.995, 1.255] | 0.899 [0.853, 1.102] |
| Single version | 1024 | 8 | 1017.524 [1001.633, 1095.621] | 1030.311 [1012.682, 1784.514] | 1120.450 [1098.503, 1527.034] | 1.016 [0.924, 1.711] | 0.928 [0.905, 1.169] |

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
| Single version | 128 | 64 | 165.938 [138.812, 165.938] | 165.938 [165.938, 165.938] | 32.000 [32.000, 32.000] |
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
| Single version | 128 | 64 | 128.000 [4.000, 128.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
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
| MVCC | 1 | 0 | 23.748 [22.773, 23.891] | 23.963 [23.461, 24.105] | 23.055 [22.152, 23.301] |
| MVCC | 1 | 1 | 23.816 [22.945, 23.961] | 24.027 [23.676, 24.109] | 23.188 [22.656, 23.242] |
| MVCC | 1 | 64 | 23.738 [22.816, 23.828] | 23.990 [23.602, 24.117] | 23.139 [22.297, 23.238] |
| MVCC | 128 | 0 | 23.771 [23.031, 23.949] | 23.963 [23.527, 24.098] | 23.273 [22.449, 23.402] |
| MVCC | 128 | 1 | 23.736 [22.938, 23.930] | 24.023 [23.574, 24.137] | 23.223 [22.637, 23.418] |
| MVCC | 128 | 8 | 23.750 [23.199, 23.949] | 23.967 [23.680, 24.094] | 23.332 [22.406, 23.430] |
| MVCC | 128 | 64 | 23.709 [23.059, 23.875] | 24.020 [23.582, 24.121] | 23.268 [22.520, 23.426] |
| MVCC | 1024 | 0 | 25.541 [24.566, 25.684] | 25.898 [25.582, 25.992] | 25.396 [24.504, 25.527] |
| MVCC | 1024 | 8 | 25.549 [24.797, 25.695] | 25.871 [25.410, 25.988] | 25.434 [24.387, 25.551] |
| Single version | 1 | 0 | 23.273 [22.777, 23.531] | 23.574 [23.129, 23.652] | 22.291 [21.754, 22.543] |
| Single version | 1 | 1 | 23.188 [22.668, 23.398] | 23.584 [23.129, 23.777] | 22.242 [21.832, 22.480] |
| Single version | 1 | 64 | 23.303 [22.570, 23.531] | 23.584 [23.113, 23.758] | 22.258 [21.695, 22.504] |
| Single version | 128 | 0 | 23.266 [22.914, 23.547] | 23.564 [23.176, 23.711] | 22.637 [22.109, 22.898] |
| Single version | 128 | 1 | 23.396 [22.758, 23.543] | 23.621 [23.199, 23.680] | 22.447 [21.926, 22.602] |
| Single version | 128 | 8 | 23.361 [22.867, 23.516] | 23.510 [23.203, 23.676] | 22.459 [21.906, 22.672] |
| Single version | 128 | 64 | 22.941 [22.758, 23.508] | 23.496 [23.129, 23.680] | 22.430 [22.000, 22.891] |
| Single version | 1024 | 0 | 25.225 [24.531, 25.508] | 25.496 [25.199, 25.641] | 24.080 [21.328, 24.496] |
| Single version | 1024 | 8 | 25.146 [24.551, 25.379] | 25.615 [25.125, 25.664] | 24.035 [21.801, 24.508] |

## Resident memory before updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 5.084 [5.082, 5.090] | 5.086 [5.082, 5.086] | 4.846 [4.844, 4.848] |
| MVCC | 1 | 1 | 5.086 [5.082, 5.086] | 5.086 [5.082, 5.090] | 4.848 [4.844, 4.848] |
| MVCC | 1 | 64 | 5.082 [5.078, 5.086] | 5.086 [5.086, 5.086] | 4.844 [4.844, 4.848] |
| MVCC | 128 | 0 | 5.086 [5.082, 5.086] | 5.082 [5.082, 5.086] | 5.012 [5.008, 5.012] |
| MVCC | 128 | 1 | 5.084 [5.082, 5.121] | 5.086 [5.082, 5.113] | 5.010 [5.008, 5.012] |
| MVCC | 128 | 8 | 5.086 [5.082, 5.090] | 5.086 [5.082, 5.125] | 5.010 [5.008, 5.012] |
| MVCC | 128 | 64 | 5.086 [5.082, 5.121] | 5.086 [5.082, 5.090] | 5.012 [5.012, 5.016] |
| MVCC | 1024 | 0 | 6.738 [6.730, 6.742] | 6.738 [6.734, 6.738] | 7.133 [7.129, 7.133] |
| MVCC | 1024 | 8 | 6.738 [6.734, 6.742] | 6.734 [6.734, 6.738] | 7.133 [7.129, 7.133] |
| Single version | 1 | 0 | 5.088 [5.086, 5.090] | 5.090 [5.090, 5.094] | 4.850 [4.848, 4.852] |
| Single version | 1 | 1 | 5.090 [5.082, 5.090] | 5.094 [5.090, 5.094] | 4.852 [4.848, 4.852] |
| Single version | 1 | 64 | 5.086 [5.086, 5.090] | 5.094 [5.090, 5.094] | 4.852 [4.852, 4.914] |
| Single version | 128 | 0 | 5.090 [5.086, 5.121] | 5.094 [5.090, 5.129] | 4.918 [4.914, 4.918] |
| Single version | 128 | 1 | 5.090 [5.090, 5.094] | 5.090 [5.090, 5.090] | 4.918 [4.914, 4.945] |
| Single version | 128 | 8 | 5.090 [5.090, 5.090] | 5.090 [5.086, 5.129] | 4.918 [4.914, 4.922] |
| Single version | 128 | 64 | 5.090 [5.086, 5.094] | 5.092 [5.090, 5.125] | 4.918 [4.914, 4.922] |
| Single version | 1024 | 0 | 6.844 [6.840, 6.844] | 6.842 [6.840, 6.844] | 6.486 [5.500, 6.492] |
| Single version | 1024 | 8 | 6.844 [6.836, 6.844] | 6.844 [6.844, 6.848] | 6.488 [5.504, 6.492] |

## Resident memory before updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.664 [17.691, 18.805] | 18.877 [18.379, 19.020] | 18.209 [17.309, 18.457] |
| MVCC | 1 | 1 | 18.732 [17.859, 18.875] | 18.941 [18.594, 19.023] | 18.342 [17.809, 18.395] |
| MVCC | 1 | 64 | 18.656 [17.734, 18.750] | 18.904 [18.516, 19.031] | 18.295 [17.449, 18.395] |
| MVCC | 128 | 0 | 18.688 [17.945, 18.867] | 18.879 [18.445, 19.016] | 18.262 [17.438, 18.391] |
| MVCC | 128 | 1 | 18.654 [17.852, 18.844] | 18.938 [18.480, 19.051] | 18.213 [17.629, 18.406] |
| MVCC | 128 | 8 | 18.662 [18.117, 18.867] | 18.861 [18.594, 19.012] | 18.322 [17.398, 18.418] |
| MVCC | 128 | 64 | 18.625 [17.945, 18.758] | 18.936 [18.496, 19.035] | 18.256 [17.504, 18.414] |
| MVCC | 1024 | 0 | 18.803 [17.836, 18.941] | 19.160 [18.848, 19.254] | 18.264 [17.371, 18.395] |
| MVCC | 1024 | 8 | 18.812 [18.059, 18.957] | 19.135 [18.676, 19.254] | 18.301 [17.258, 18.418] |
| Single version | 1 | 0 | 18.186 [17.691, 18.441] | 18.484 [18.039, 18.562] | 17.441 [16.906, 17.691] |
| Single version | 1 | 1 | 18.100 [17.578, 18.309] | 18.492 [18.035, 18.684] | 17.391 [16.980, 17.629] |
| Single version | 1 | 64 | 18.215 [17.484, 18.441] | 18.492 [18.020, 18.664] | 17.406 [16.844, 17.590] |
| Single version | 128 | 0 | 18.176 [17.824, 18.453] | 18.471 [18.082, 18.582] | 17.719 [17.191, 17.980] |
| Single version | 128 | 1 | 18.307 [17.668, 18.453] | 18.531 [18.109, 18.590] | 17.529 [17.012, 17.656] |
| Single version | 128 | 8 | 18.271 [17.777, 18.426] | 18.420 [18.113, 18.547] | 17.543 [16.988, 17.758] |
| Single version | 128 | 64 | 17.854 [17.668, 18.414] | 18.406 [18.035, 18.586] | 17.512 [17.086, 17.977] |
| Single version | 1024 | 0 | 18.381 [17.691, 18.664] | 18.652 [18.359, 18.797] | 17.857 [15.828, 18.012] |
| Single version | 1024 | 8 | 18.307 [17.707, 18.535] | 18.770 [18.281, 18.820] | 17.705 [16.297, 18.020] |

## Resident memory after updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 23.748 [22.773, 23.891] | 23.963 [23.461, 24.105] | 23.055 [22.152, 23.301] |
| MVCC | 1 | 1 | 24.012 [23.141, 24.156] | 24.223 [23.898, 24.305] | 23.195 [22.664, 23.250] |
| MVCC | 1 | 64 | 24.426 [23.504, 24.453] | 24.678 [24.289, 24.805] | 23.639 [22.816, 23.738] |
| MVCC | 128 | 0 | 23.771 [23.031, 23.949] | 23.963 [23.527, 24.098] | 23.273 [22.449, 23.402] |
| MVCC | 128 | 1 | 24.010 [23.211, 24.203] | 24.297 [23.867, 24.410] | 23.309 [22.723, 23.504] |
| MVCC | 128 | 8 | 24.078 [23.527, 24.277] | 24.295 [24.008, 24.422] | 23.496 [22.609, 23.570] |
| MVCC | 128 | 64 | 24.475 [23.824, 24.641] | 24.785 [24.348, 24.887] | 23.846 [23.098, 24.004] |
| MVCC | 1024 | 0 | 25.541 [24.566, 25.684] | 25.898 [25.582, 25.992] | 25.396 [24.504, 25.527] |
| MVCC | 1024 | 8 | 25.828 [25.078, 25.973] | 26.150 [25.691, 26.266] | 25.496 [24.449, 25.613] |
| Single version | 1 | 0 | 23.273 [22.777, 23.531] | 23.574 [23.129, 23.652] | 22.291 [21.754, 22.543] |
| Single version | 1 | 1 | 23.383 [22.863, 23.594] | 23.779 [23.324, 23.973] | 22.250 [21.879, 22.488] |
| Single version | 1 | 64 | 23.990 [23.258, 24.219] | 24.271 [23.801, 24.445] | 22.777 [22.234, 23.004] |
| Single version | 128 | 0 | 23.266 [22.914, 23.547] | 23.564 [23.176, 23.711] | 22.637 [22.109, 22.898] |
| Single version | 128 | 1 | 23.689 [23.074, 23.836] | 23.914 [23.492, 23.973] | 22.576 [22.098, 22.688] |
| Single version | 128 | 8 | 23.709 [23.215, 23.863] | 23.857 [23.551, 24.023] | 22.643 [22.129, 22.855] |
| Single version | 128 | 64 | 23.623 [23.523, 24.316] | 24.281 [23.938, 24.465] | 23.070 [22.656, 23.512] |
| Single version | 1024 | 0 | 25.225 [24.531, 25.508] | 25.496 [25.199, 25.641] | 24.080 [21.391, 24.496] |
| Single version | 1024 | 8 | 25.303 [24.801, 25.633] | 25.865 [25.188, 25.918] | 24.141 [23.055, 24.613] |

## Resident memory after updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 5.084 [5.082, 5.090] | 5.086 [5.082, 5.086] | 4.846 [4.844, 4.848] |
| MVCC | 1 | 1 | 5.273 [5.270, 5.273] | 5.273 [5.270, 5.277] | 4.848 [4.844, 4.848] |
| MVCC | 1 | 64 | 5.270 [5.266, 5.273] | 5.273 [5.273, 5.273] | 4.844 [4.844, 4.867] |
| MVCC | 128 | 0 | 5.086 [5.082, 5.086] | 5.082 [5.082, 5.086] | 5.012 [5.008, 5.012] |
| MVCC | 128 | 1 | 5.350 [5.348, 5.387] | 5.352 [5.348, 5.379] | 5.088 [5.086, 5.090] |
| MVCC | 128 | 8 | 5.352 [5.348, 5.355] | 5.352 [5.348, 5.391] | 5.088 [5.086, 5.090] |
| MVCC | 128 | 64 | 5.352 [5.348, 5.387] | 5.352 [5.348, 5.355] | 5.090 [5.090, 5.094] |
| MVCC | 1024 | 0 | 6.738 [6.730, 6.742] | 6.738 [6.734, 6.738] | 7.133 [7.129, 7.133] |
| MVCC | 1024 | 8 | 6.953 [6.953, 6.961] | 6.953 [6.949, 6.953] | 7.133 [7.129, 7.133] |
| Single version | 1 | 0 | 5.088 [5.086, 5.090] | 5.090 [5.090, 5.094] | 4.850 [4.848, 4.852] |
| Single version | 1 | 1 | 5.277 [5.270, 5.277] | 5.281 [5.277, 5.281] | 4.852 [4.848, 4.852] |
| Single version | 1 | 64 | 5.273 [5.273, 5.277] | 5.281 [5.277, 5.281] | 4.852 [4.852, 4.914] |
| Single version | 128 | 0 | 5.090 [5.086, 5.121] | 5.094 [5.090, 5.129] | 4.918 [4.914, 4.918] |
| Single version | 128 | 1 | 5.375 [5.375, 5.402] | 5.375 [5.375, 5.375] | 5.037 [5.023, 5.039] |
| Single version | 128 | 8 | 5.375 [5.375, 5.375] | 5.375 [5.352, 5.414] | 5.039 [5.035, 5.039] |
| Single version | 128 | 64 | 5.363 [5.352, 5.402] | 5.377 [5.375, 5.402] | 5.039 [5.035, 5.039] |
| Single version | 1024 | 0 | 6.844 [6.840, 6.844] | 6.842 [6.840, 6.844] | 6.486 [5.500, 6.492] |
| Single version | 1024 | 8 | 7.033 [6.844, 7.035] | 7.033 [6.844, 7.039] | 6.531 [5.957, 6.535] |

## Resident memory after updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.664 [17.691, 18.805] | 18.877 [18.379, 19.020] | 18.209 [17.309, 18.457] |
| MVCC | 1 | 1 | 18.740 [17.867, 18.883] | 18.949 [18.629, 19.031] | 18.350 [17.816, 18.402] |
| MVCC | 1 | 64 | 19.156 [18.234, 19.188] | 19.404 [19.016, 19.531] | 18.795 [17.949, 18.895] |
| MVCC | 128 | 0 | 18.688 [17.945, 18.867] | 18.879 [18.445, 19.016] | 18.262 [17.438, 18.391] |
| MVCC | 128 | 1 | 18.662 [17.859, 18.852] | 18.945 [18.488, 19.059] | 18.221 [17.637, 18.414] |
| MVCC | 128 | 8 | 18.725 [18.180, 18.930] | 18.924 [18.656, 19.074] | 18.408 [17.523, 18.480] |
| MVCC | 128 | 64 | 19.125 [18.445, 19.258] | 19.436 [18.996, 19.535] | 18.756 [18.004, 18.914] |
| MVCC | 1024 | 0 | 18.803 [17.836, 18.941] | 19.160 [18.848, 19.254] | 18.264 [17.371, 18.395] |
| MVCC | 1024 | 8 | 18.875 [18.121, 19.020] | 19.197 [18.738, 19.316] | 18.363 [17.320, 18.480] |
| Single version | 1 | 0 | 18.186 [17.691, 18.441] | 18.484 [18.039, 18.562] | 17.441 [16.906, 17.691] |
| Single version | 1 | 1 | 18.107 [17.586, 18.316] | 18.500 [18.043, 18.691] | 17.398 [17.027, 17.637] |
| Single version | 1 | 64 | 18.715 [17.984, 18.941] | 18.992 [18.520, 19.164] | 17.926 [17.383, 18.090] |
| Single version | 128 | 0 | 18.176 [17.824, 18.453] | 18.471 [18.082, 18.582] | 17.719 [17.191, 17.980] |
| Single version | 128 | 1 | 18.314 [17.676, 18.461] | 18.539 [18.117, 18.598] | 17.537 [17.062, 17.664] |
| Single version | 128 | 8 | 18.334 [17.840, 18.488] | 18.482 [18.176, 18.609] | 17.605 [17.090, 17.820] |
| Single version | 128 | 64 | 18.266 [18.168, 18.914] | 18.906 [18.535, 19.086] | 18.031 [17.621, 18.477] |
| Single version | 1024 | 0 | 18.381 [17.691, 18.664] | 18.652 [18.359, 18.797] | 17.857 [15.891, 18.012] |
| Single version | 1024 | 8 | 18.369 [17.770, 18.598] | 18.832 [18.344, 18.883] | 17.768 [17.094, 18.082] |

## Resident memory immediately after reopening: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 21.166 [20.191, 21.309] | 21.256 [20.957, 21.426] | 20.523 [19.633, 20.719] |
| MVCC | 1 | 1 | 21.359 [20.480, 21.496] | 21.463 [21.211, 21.520] | 20.723 [20.316, 20.789] |
| MVCC | 1 | 64 | 27.107 [26.211, 27.156] | 27.252 [27.000, 27.395] | 26.490 [25.691, 26.570] |
| MVCC | 128 | 0 | 21.193 [20.445, 21.363] | 21.273 [20.996, 21.418] | 20.912 [20.102, 20.992] |
| MVCC | 128 | 1 | 21.287 [20.469, 21.461] | 21.436 [21.105, 21.543] | 20.984 [20.406, 21.141] |
| MVCC | 128 | 8 | 22.102 [21.551, 22.301] | 22.205 [22.031, 22.355] | 21.906 [21.070, 21.957] |
| MVCC | 128 | 64 | 27.096 [26.410, 27.227] | 27.295 [27.027, 27.395] | 26.867 [26.203, 26.984] |
| MVCC | 1024 | 0 | 22.656 [21.641, 22.805] | 22.852 [22.680, 22.930] | 22.531 [21.656, 22.641] |
| MVCC | 1024 | 8 | 23.617 [22.855, 23.754] | 23.760 [23.238, 24.137] | 23.541 [22.605, 23.562] |
| Single version | 1 | 0 | 20.691 [20.195, 20.957] | 20.877 [20.422, 20.973] | 19.959 [19.379, 20.211] |
| Single version | 1 | 1 | 20.742 [20.203, 20.934] | 20.994 [20.539, 21.188] | 20.027 [19.578, 20.266] |
| Single version | 1 | 64 | 26.666 [26.039, 26.863] | 26.861 [26.438, 27.020] | 25.871 [25.238, 26.086] |
| Single version | 128 | 0 | 20.826 [20.367, 21.105] | 20.906 [20.562, 21.363] | 20.363 [19.988, 20.582] |
| Single version | 128 | 1 | 20.928 [20.289, 21.074] | 21.070 [20.656, 21.449] | 20.092 [19.891, 20.312] |
| Single version | 128 | 8 | 21.725 [21.312, 21.867] | 21.736 [21.445, 22.312] | 20.949 [20.668, 21.121] |
| Single version | 128 | 64 | 26.607 [26.141, 28.316] | 27.215 [26.387, 27.402] | 26.146 [25.914, 26.461] |
| Single version | 1024 | 0 | 22.312 [21.703, 22.555] | 22.334 [22.070, 22.461] | 21.459 [19.859, 21.551] |
| Single version | 1024 | 8 | 23.221 [22.621, 23.453] | 23.428 [23.059, 23.531] | 22.309 [22.047, 22.488] |

## Resident memory immediately after reopening: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 2.826 [2.824, 2.832] | 2.828 [2.824, 2.828] | 2.588 [2.586, 2.590] |
| MVCC | 1 | 1 | 2.828 [2.824, 2.828] | 2.828 [2.824, 2.832] | 2.590 [2.586, 2.590] |
| MVCC | 1 | 64 | 2.824 [2.820, 2.828] | 2.828 [2.828, 2.828] | 2.586 [2.586, 2.590] |
| MVCC | 128 | 0 | 2.828 [2.824, 2.828] | 2.824 [2.824, 2.828] | 2.930 [2.930, 2.930] |
| MVCC | 128 | 1 | 2.824 [2.824, 2.828] | 2.828 [2.824, 2.832] | 2.930 [2.926, 2.934] |
| MVCC | 128 | 8 | 2.828 [2.824, 2.832] | 2.828 [2.824, 2.828] | 2.930 [2.926, 2.930] |
| MVCC | 128 | 64 | 2.826 [2.824, 2.828] | 2.828 [2.824, 2.832] | 2.930 [2.930, 2.934] |
| MVCC | 1024 | 0 | 4.125 [3.984, 4.230] | 4.227 [4.199, 4.230] | 4.572 [4.555, 4.598] |
| MVCC | 1024 | 8 | 4.211 [4.203, 4.234] | 4.209 [3.980, 4.449] | 4.566 [4.559, 4.598] |
| Single version | 1 | 0 | 2.830 [2.828, 2.832] | 2.832 [2.832, 2.836] | 2.592 [2.590, 2.594] |
| Single version | 1 | 1 | 2.832 [2.824, 2.832] | 2.836 [2.832, 2.836] | 2.594 [2.590, 2.594] |
| Single version | 1 | 64 | 2.828 [2.828, 2.832] | 2.836 [2.832, 2.836] | 2.594 [2.594, 2.656] |
| Single version | 128 | 0 | 2.832 [2.828, 3.285] | 2.838 [2.832, 3.285] | 2.848 [2.844, 2.848] |
| Single version | 128 | 1 | 2.832 [2.832, 2.836] | 2.832 [2.832, 3.285] | 2.658 [2.609, 2.844] |
| Single version | 128 | 8 | 2.832 [2.832, 3.281] | 2.832 [2.828, 3.285] | 2.609 [2.605, 2.844] |
| Single version | 128 | 64 | 2.834 [2.828, 3.289] | 3.287 [2.836, 3.293] | 2.850 [2.844, 2.910] |
| Single version | 1024 | 0 | 4.248 [4.215, 4.285] | 4.213 [4.207, 4.258] | 3.887 [3.887, 3.895] |
| Single version | 1024 | 8 | 4.330 [4.324, 4.332] | 4.328 [4.215, 4.332] | 3.885 [3.883, 3.891] |

## Resident memory immediately after reopening: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Baseline offset | Optimized offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 0 | 18.340 [17.367, 18.480] | 18.428 [18.133, 18.598] | 17.936 [17.047, 18.133] |
| MVCC | 1 | 1 | 18.533 [17.652, 18.668] | 18.637 [18.387, 18.691] | 18.135 [17.727, 18.199] |
| MVCC | 1 | 64 | 24.283 [23.387, 24.336] | 24.424 [24.172, 24.566] | 23.902 [23.102, 23.984] |
| MVCC | 128 | 0 | 18.367 [17.617, 18.539] | 18.447 [18.172, 18.594] | 17.982 [17.172, 18.062] |
| MVCC | 128 | 1 | 18.463 [17.641, 18.633] | 18.607 [18.273, 18.715] | 18.055 [17.480, 18.207] |
| MVCC | 128 | 8 | 19.271 [18.727, 19.477] | 19.377 [19.203, 19.531] | 18.979 [18.145, 19.027] |
| MVCC | 128 | 64 | 24.270 [23.586, 24.398] | 24.469 [24.199, 24.566] | 23.938 [23.270, 24.055] |
| MVCC | 1024 | 0 | 18.539 [17.609, 18.590] | 18.623 [18.480, 18.699] | 17.975 [17.082, 18.043] |
| MVCC | 1024 | 8 | 19.398 [18.645, 19.543] | 19.543 [19.258, 19.688] | 18.973 [18.031, 19.004] |
| Single version | 1 | 0 | 17.861 [17.367, 18.125] | 18.045 [17.590, 18.137] | 17.367 [16.789, 17.617] |
| Single version | 1 | 1 | 17.912 [17.371, 18.102] | 18.160 [17.703, 18.352] | 17.434 [16.984, 17.672] |
| Single version | 1 | 64 | 23.836 [23.211, 24.031] | 24.027 [23.602, 24.184] | 23.277 [22.645, 23.430] |
| Single version | 128 | 0 | 17.861 [17.535, 18.125] | 18.018 [17.645, 18.129] | 17.516 [17.141, 17.738] |
| Single version | 128 | 1 | 18.096 [17.457, 18.242] | 18.195 [17.793, 18.254] | 17.475 [17.051, 17.570] |
| Single version | 128 | 8 | 18.893 [18.387, 19.035] | 18.904 [18.613, 19.031] | 18.277 [17.848, 18.492] |
| Single version | 128 | 64 | 23.756 [23.309, 25.031] | 23.928 [23.551, 24.109] | 23.297 [23.004, 23.617] |
| Single version | 1024 | 0 | 18.043 [17.465, 18.312] | 18.098 [17.859, 18.246] | 17.570 [15.973, 17.660] |
| Single version | 1024 | 8 | 18.893 [18.293, 19.121] | 19.152 [18.727, 19.203] | 18.424 [18.164, 18.605] |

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

Campaign: `/home/shisoft/.cache/wasmtime-offset-borrowed-reader-20261112/measured-v1`.

- [Variant summaries](summary.csv) and [pairwise summaries](pairwise_summary.csv).
- [Individual numeric observations](observations.csv) and [matched ratios](pairs.csv).
- [Source, binary, raw-input and analyzer bindings](inputs.json).
- `compare.py build` / `compare.py run` own source preparation and native execution; `analyze.py` owns independent revalidation and tabulation. This generator adds presentation only.
