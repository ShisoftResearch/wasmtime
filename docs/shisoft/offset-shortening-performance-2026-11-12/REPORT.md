# Table and offset transaction comparison

Measured whole-runtime profiles using the same native harness, guest program and correctness protocol. This report compares unshortened offsets, shortened offsets, and object-table addressing. Timing ratios describe these complete runtime profiles; profiling is needed to apportion their costs.

Campaign scope label: `measured-local-nvme`. Host: `Linux-7.0.0-30-generic-x86_64-with-glibc2.43`. File-backed storage results do not establish Optane/PMEM behavior or physical device traffic.

| Variant | Runtime source | Addressing |
|---|---|---|
| Unshortened offset | `75394fa3c1d69b50834d0f3b9425f2e1c538652a` | PersistentOffset |
| Shortened offset | `462f8af2e9c268e5bf9f61db43cd100d826c2f6f` | PersistentOffset |
| Object table | `462f8af2e9c268e5bf9f61db43cd100d826c2f6f` | ObjectTable |

Verified 216 native processes, with 6 matched repetitions per visibility/workload and all three variants. Initial log capacity is 512 blocks of 512 KiB (256 MiB) for every variant. Automatic GC is disabled on every Store. Full graph validation, host-alias checks, repeated-read checksums and completed-GC checks must pass before inclusion.

The tables retain across-trial min/max spreads. These are observed ranges, not confidence intervals or latency-tail estimates. All pairwise comparisons, including unshortened/table, are available in the machine-readable summaries.

## Committed updates

Values are medians [minimum, maximum] across 6 matched trials, in ms per committed update. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial shortened/comparator ratios. Below 1 favors shortened offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table | Shortened / unshortened | Shortened / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 14.931 [13.009, 31.306] | 14.294 [12.933, 27.423] | 14.288 [12.779, 25.030] | 0.960 [0.646, 1.926] | 1.054 [0.579, 1.965] |
| MVCC | 1 | 64 | 14.666 [13.166, 23.484] | 15.194 [13.265, 27.723] | 12.095 [11.533, 19.935] | 1.031 [0.936, 1.218] | 1.224 [1.130, 1.391] |
| MVCC | 128 | 1 | 13.789 [12.632, 15.483] | 13.335 [12.445, 19.568] | 11.395 [10.815, 15.006] | 0.989 [0.853, 1.447] | 1.153 [0.931, 1.685] |
| MVCC | 128 | 64 | 14.399 [13.557, 17.917] | 14.746 [12.842, 15.340] | 12.499 [11.663, 13.827] | 0.946 [0.832, 1.068] | 1.153 [0.929, 1.271] |
| MVCC | 1024 | 1 | 14.518 [13.547, 23.015] | 17.203 [14.808, 26.371] | 14.072 [11.181, 24.947] | 1.059 [0.980, 1.391] | 1.133 [0.822, 2.158] |
| MVCC | 1024 | 8 | 13.492 [13.147, 14.733] | 13.927 [12.895, 18.554] | 11.572 [11.056, 12.475] | 1.010 [0.967, 1.374] | 1.171 [1.148, 1.633] |
| Single version | 1 | 1 | 13.688 [12.476, 26.560] | 15.478 [12.703, 31.363] | 11.755 [10.954, 23.279] | 1.143 [0.838, 1.692] | 1.260 [1.112, 1.347] |
| Single version | 1 | 64 | 15.015 [13.108, 21.952] | 15.419 [14.069, 29.661] | 12.662 [11.690, 23.040] | 1.052 [0.985, 1.351] | 1.215 [1.179, 1.287] |
| Single version | 128 | 1 | 13.652 [13.054, 31.070] | 13.809 [12.979, 26.522] | 11.782 [11.111, 30.768] | 0.962 [0.854, 1.061] | 1.168 [0.862, 1.218] |
| Single version | 128 | 64 | 14.022 [13.317, 15.786] | 14.900 [13.764, 15.800] | 12.032 [11.245, 14.340] | 1.025 [0.972, 1.128] | 1.199 [1.070, 1.305] |
| Single version | 1024 | 1 | 14.337 [13.936, 14.803] | 15.190 [14.269, 18.704] | 12.520 [11.619, 13.154] | 1.073 [0.974, 1.285] | 1.254 [1.114, 1.530] |
| Single version | 1024 | 8 | 14.725 [13.059, 25.309] | 16.935 [13.688, 27.651] | 14.582 [11.961, 20.029] | 1.068 [0.805, 1.484] | 1.180 [0.953, 1.430] |

Each update is one native guest transaction through commit/return. The displayed value divides summed native-call time by the exact commit count; sample recording and checksum guards are outside those call clocks.

## Repeated alias reads after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial shortened/comparator ratios. Below 1 favors shortened offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table | Shortened / unshortened | Shortened / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 38.096 [35.766, 44.986] | 44.593 [41.315, 50.719] | 1.616 [1.384, 1.849] | 1.171 [1.003, 1.295] | 28.735 [22.954, 34.940] |
| MVCC | 1 | 64 | 204.660 [195.032, 229.294] | 43.810 [40.670, 51.366] | 1.604 [1.406, 2.053] | 0.210 [0.202, 0.244] | 28.149 [21.247, 29.951] |
| MVCC | 128 | 1 | 38.153 [35.680, 41.217] | 42.708 [40.551, 49.686] | 1.710 [1.602, 2.420] | 1.152 [1.090, 1.254] | 25.502 [17.978, 29.639] |
| MVCC | 128 | 64 | 210.288 [202.026, 240.827] | 46.912 [40.897, 53.910] | 2.118 [1.649, 3.011] | 0.209 [0.193, 0.267] | 21.643 [14.976, 32.320] |
| MVCC | 1024 | 1 | 36.834 [35.618, 46.368] | 42.905 [41.227, 52.298] | 2.549 [1.973, 4.283] | 1.156 [1.080, 1.412] | 17.576 [12.210, 20.899] |
| MVCC | 1024 | 8 | 54.911 [53.979, 65.144] | 45.742 [41.395, 51.818] | 2.281 [2.069, 3.533] | 0.771 [0.713, 0.959] | 19.098 [13.145, 24.655] |
| Single version | 1 | 1 | 37.795 [32.598, 40.179] | 41.163 [37.258, 45.414] | 2.211 [1.784, 2.431] | 1.084 [0.997, 1.374] | 18.736 [16.635, 24.905] |
| Single version | 1 | 64 | 230.199 [195.034, 241.682] | 40.999 [37.515, 44.395] | 2.019 [1.779, 2.613] | 0.185 [0.158, 0.197] | 19.573 [16.003, 22.275] |
| Single version | 128 | 1 | 33.211 [32.675, 40.350] | 39.501 [37.880, 45.878] | 2.268 [2.111, 3.334] | 1.150 [1.137, 1.221] | 16.899 [13.760, 18.831] |
| Single version | 128 | 64 | 197.804 [194.989, 230.766] | 39.064 [37.498, 49.356] | 2.312 [2.092, 3.449] | 0.200 [0.189, 0.214] | 17.819 [14.311, 18.556] |
| Single version | 1024 | 1 | 33.795 [33.410, 39.410] | 38.790 [38.038, 43.834] | 4.350 [2.615, 5.059] | 1.156 [0.980, 1.289] | 8.891 [8.061, 14.890] |
| Single version | 1024 | 8 | 51.679 [50.780, 65.370] | 47.755 [38.303, 50.015] | 3.326 [2.618, 4.367] | 0.834 [0.735, 0.956] | 13.350 [10.997, 17.505] |

Each batch has 2000 iterations in one current-snapshot transaction. This amortizes host entry/commit overhead, while retaining the guest loop, indexing, casts, resolution and checksum work. It is not isolated scalar-load latency. Read-triggered forwarding-cache work remains inside native call timing. Committed-update count is not measured physical chain length.

## First persistent alias read after updates

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per native transaction. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial shortened/comparator ratios. Below 1 favors shortened offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table | Shortened / unshortened | Shortened / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 98.260 [68.610, 142.920] | 97.680 [70.940, 137.920] | 49.435 [42.000, 69.570] | 0.942 [0.791, 1.275] | 2.007 [1.235, 2.247] |
| MVCC | 1 | 64 | 255.955 [216.490, 346.640] | 315.870 [256.531, 460.600] | 48.115 [13.000, 55.140] | 1.257 [1.063, 1.419] | 7.790 [6.339, 19.733] |
| MVCC | 128 | 1 | 87.191 [64.540, 104.250] | 81.365 [52.820, 126.871] | 38.530 [33.200, 77.390] | 1.008 [0.727, 1.460] | 2.142 [1.440, 2.556] |
| MVCC | 128 | 64 | 280.050 [249.151, 315.610] | 378.060 [232.310, 483.320] | 52.535 [36.280, 70.360] | 1.301 [0.899, 1.594] | 7.348 [3.911, 8.873] |
| MVCC | 1024 | 1 | 83.436 [56.430, 132.110] | 96.685 [66.530, 127.200] | 40.880 [28.380, 65.870] | 1.134 [0.918, 1.462] | 2.273 [1.774, 2.812] |
| MVCC | 1024 | 8 | 110.025 [73.820, 151.610] | 130.260 [79.570, 213.440] | 50.310 [16.170, 68.310] | 0.989 [0.808, 2.264] | 3.024 [1.793, 7.959] |
| Single version | 1 | 1 | 97.410 [73.530, 165.160] | 117.465 [66.700, 132.090] | 53.175 [27.280, 83.361] | 1.195 [0.781, 1.369] | 2.233 [1.475, 2.445] |
| Single version | 1 | 64 | 331.810 [250.370, 392.240] | 128.425 [94.200, 423.120] | 52.140 [26.870, 81.180] | 0.401 [0.278, 1.079] | 2.674 [2.025, 5.212] |
| Single version | 128 | 1 | 96.550 [75.970, 150.540] | 93.846 [75.250, 142.150] | 39.345 [18.330, 66.020] | 1.008 [0.796, 1.464] | 2.376 [2.068, 4.105] |
| Single version | 128 | 64 | 252.180 [234.310, 463.310] | 114.035 [98.980, 155.070] | 44.765 [19.840, 80.900] | 0.436 [0.335, 0.512] | 2.554 [1.485, 5.821] |
| Single version | 1024 | 1 | 95.925 [78.960, 117.020] | 100.270 [65.640, 136.500] | 50.130 [29.740, 80.570] | 0.990 [0.806, 1.262] | 1.988 [1.433, 4.099] |
| Single version | 1024 | 8 | 106.475 [77.580, 168.590] | 160.280 [85.540, 167.670] | 60.330 [41.870, 79.140] | 1.120 [0.931, 2.141] | 2.124 [1.888, 3.288] |

This persistent array → parent → child read precedes the old host-alias read, separate-transaction loops, repeat batches and the post-update full oracle. The later host-alias observation is ordered after it and is not independently cold.

![Absolute update and repeated-alias costs by variant](comparison.png)

Bars show trial medians; error bars show across-trial min/max. Update panels start at zero; read panels use a logarithmic scale.

## Warm OS cache Store reopening before GC

Values are medians [minimum, maximum] across 6 matched trials, in ms per reopen. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial shortened/comparator ratios. Below 1 favors shortened offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table | Shortened / unshortened | Shortened / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 5.398 [2.129, 11.207] | 6.715 [2.159, 10.363] | 1.387 [1.143, 4.988] | 0.952 [0.413, 4.868] | 3.859 [0.538, 7.697] |
| MVCC | 1 | 64 | 11.491 [2.159, 13.152] | 9.714 [4.202, 14.142] | 1.791 [1.565, 4.021] | 1.026 [0.352, 3.602] | 3.991 [1.987, 7.448] |
| MVCC | 128 | 1 | 3.527 [2.384, 11.319] | 11.494 [2.319, 11.991] | 1.572 [1.385, 2.079] | 3.342 [0.207, 5.030] | 7.311 [1.674, 7.876] |
| MVCC | 128 | 64 | 12.275 [2.782, 13.337] | 13.486 [4.458, 15.090] | 2.353 [1.911, 6.535] | 1.140 [0.559, 3.842] | 4.585 [0.682, 6.939] |
| MVCC | 1024 | 1 | 14.190 [6.396, 18.682] | 7.544 [5.683, 17.600] | 3.878 [3.155, 6.844] | 0.722 [0.402, 1.106] | 1.913 [1.338, 2.622] |
| MVCC | 1024 | 8 | 14.816 [7.223, 16.363] | 16.080 [11.734, 19.029] | 3.907 [3.148, 7.131] | 1.073 [0.717, 2.635] | 4.346 [2.058, 5.846] |
| Single version | 1 | 1 | 2.522 [1.841, 11.592] | 6.955 [2.229, 10.841] | 1.744 [1.028, 4.183] | 1.177 [0.474, 5.889] | 3.140 [0.533, 10.542] |
| Single version | 1 | 64 | 11.814 [2.830, 13.439] | 8.152 [3.713, 15.521] | 2.689 [1.720, 6.764] | 0.996 [0.341, 1.312] | 2.634 [0.549, 7.132] |
| Single version | 128 | 1 | 4.465 [2.485, 11.907] | 11.032 [2.472, 12.447] | 1.961 [1.372, 4.490] | 1.031 [0.924, 4.419] | 4.906 [1.346, 8.004] |
| Single version | 128 | 64 | 6.328 [3.157, 12.973] | 6.054 [4.039, 13.371] | 2.199 [1.767, 2.930] | 1.180 [0.365, 2.447] | 3.037 [1.973, 4.897] |
| Single version | 1024 | 1 | 14.978 [6.585, 16.916] | 15.108 [5.758, 21.239] | 5.086 [3.690, 6.165] | 1.009 [0.874, 1.255] | 2.978 [1.561, 3.817] |
| Single version | 1024 | 8 | 14.786 [6.991, 16.821] | 15.611 [8.572, 19.218] | 5.892 [3.912, 13.542] | 1.165 [1.049, 1.316] | 3.140 [0.633, 3.938] |

## Repeated alias reads after reopening

Values are medians [minimum, maximum] across 6 matched trials, in microseconds per loop iteration. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial shortened/comparator ratios. Below 1 favors shortened offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table | Shortened / unshortened | Shortened / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 33.155 [32.215, 40.230] | 38.810 [37.818, 45.053] | 1.972 [1.583, 2.053] | 1.167 [1.067, 1.344] | 22.003 [18.606, 24.791] |
| MVCC | 1 | 64 | 201.369 [194.113, 241.078] | 40.918 [37.343, 47.487] | 1.716 [1.573, 2.072] | 0.195 [0.186, 0.215] | 23.397 [22.136, 24.240] |
| MVCC | 128 | 1 | 36.315 [32.141, 39.282] | 38.038 [37.672, 45.746] | 1.850 [1.801, 2.234] | 1.125 [0.962, 1.229] | 20.714 [16.995, 24.538] |
| MVCC | 128 | 64 | 206.473 [197.995, 226.490] | 45.435 [37.594, 50.167] | 2.380 [1.813, 2.863] | 0.205 [0.181, 0.251] | 18.966 [13.130, 27.668] |
| MVCC | 1024 | 1 | 33.211 [31.998, 41.698] | 38.596 [37.959, 50.204] | 2.479 [2.222, 3.374] | 1.167 [1.089, 1.388] | 15.959 [13.459, 17.262] |
| MVCC | 1024 | 8 | 51.532 [50.247, 61.325] | 43.245 [37.850, 49.199] | 2.301 [2.231, 3.581] | 0.754 [0.680, 0.949] | 16.914 [12.509, 21.450] |
| Single version | 1 | 1 | 36.845 [32.147, 41.527] | 41.399 [37.727, 46.030] | 2.302 [1.754, 2.636] | 1.127 [1.023, 1.408] | 19.060 [16.154, 21.506] |
| Single version | 1 | 64 | 225.708 [194.221, 240.064] | 41.324 [37.466, 57.532] | 1.980 [1.757, 2.418] | 0.194 [0.156, 0.242] | 21.165 [19.678, 23.794] |
| Single version | 128 | 1 | 34.847 [32.721, 40.817] | 39.287 [37.746, 45.831] | 2.246 [2.211, 3.569] | 1.142 [1.099, 1.161] | 17.033 [12.840, 17.875] |
| Single version | 128 | 64 | 204.929 [195.135, 232.033] | 38.227 [37.315, 47.283] | 2.343 [2.175, 3.675] | 0.192 [0.179, 0.215] | 17.125 [12.865, 17.965] |
| Single version | 1024 | 1 | 34.296 [33.402, 40.526] | 42.642 [39.394, 49.732] | 4.547 [2.917, 4.821] | 1.192 [1.172, 1.285] | 10.516 [8.478, 15.161] |
| Single version | 1024 | 8 | 54.401 [51.237, 66.921] | 47.593 [38.522, 51.626] | 4.420 [2.877, 4.740] | 0.754 [0.730, 0.916] | 11.371 [10.147, 13.504] |

## Quiescent RetainedGraph collection to completion

Values are medians [minimum, maximum] across 6 matched trials, in ms per completed collection. N/A means unavailable or incomplete accounting.

Ratios are medians [minimum, maximum] of matched within-trial shortened/comparator ratios. Below 1 favors shortened offsets for these duration metrics. Ratios are not ratios of rounded table medians.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table | Shortened / unshortened | Shortened / table |
|---|---:|---:|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 56.129 [48.765, 74.335] | 61.429 [50.583, 90.716] | 82.792 [79.663, 120.269] | 1.134 [0.984, 1.286] | 0.747 [0.634, 0.829] |
| MVCC | 1 | 64 | 129.314 [107.929, 302.923] | 121.218 [107.699, 230.490] | 193.459 [184.042, 484.551] | 0.937 [0.761, 1.222] | 0.602 [0.476, 0.741] |
| MVCC | 128 | 1 | 178.336 [170.598, 213.107] | 180.181 [169.907, 207.049] | 214.633 [207.696, 249.420] | 0.990 [0.972, 1.026] | 0.827 [0.775, 0.884] |
| MVCC | 128 | 64 | 266.256 [231.923, 289.563] | 273.220 [238.627, 314.681] | 351.080 [333.931, 406.241] | 1.051 [0.855, 1.161] | 0.767 [0.592, 0.924] |
| MVCC | 1024 | 1 | 1082.047 [1012.677, 1553.391] | 1076.785 [1001.316, 1615.226] | 1218.635 [1111.614, 1812.309] | 0.996 [0.932, 1.040] | 0.889 [0.825, 0.914] |
| MVCC | 1024 | 8 | 1045.411 [1006.292, 1126.490] | 1073.361 [995.962, 1260.746] | 1154.265 [1116.898, 1213.800] | 1.001 [0.962, 1.252] | 0.908 [0.892, 1.129] |
| Single version | 1 | 1 | 60.560 [48.875, 101.964] | 60.948 [49.073, 109.142] | 83.280 [78.025, 125.717] | 0.993 [0.824, 1.070] | 0.701 [0.580, 0.868] |
| Single version | 1 | 64 | 128.853 [114.003, 216.076] | 123.336 [111.564, 232.013] | 205.594 [184.652, 408.505] | 0.994 [0.914, 1.074] | 0.587 [0.565, 0.630] |
| Single version | 128 | 1 | 184.385 [172.263, 247.887] | 186.589 [178.330, 275.655] | 227.323 [204.779, 303.393] | 1.051 [0.988, 1.112] | 0.876 [0.721, 0.909] |
| Single version | 128 | 64 | 249.235 [241.419, 303.221] | 256.140 [234.746, 275.914] | 336.336 [316.045, 430.279] | 0.979 [0.876, 1.141] | 0.745 [0.618, 0.831] |
| Single version | 1024 | 1 | 1034.083 [1015.524, 1113.769] | 1076.262 [1010.223, 1254.379] | 1221.517 [1138.809, 1278.769] | 1.015 [0.983, 1.206] | 0.891 [0.818, 1.011] |
| Single version | 1024 | 8 | 1084.276 [998.697, 1557.170] | 1243.313 [1023.584, 1705.994] | 1282.366 [1102.129, 1652.900] | 1.068 [0.974, 1.206] | 0.944 [0.907, 1.032] |

Reopening reuses the compiled Engine/Module and creates a fresh Store, reapplies configuration and instantiates the same module. It is not process startup or an OS/device-cache eviction. GC follows reopening, reads and validation, with host aliases released. Its wall loop includes API calls and driver counter recording; neither GC nor reopening contributes to write/read call clocks.

## Linux write accounting during updates

Values are medians [minimum, maximum] across 6 matched trials, in KiB per committed update. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 164.000 [40.000, 164.000] | 40.000 [40.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 1 | 64 | 41.938 [40.000, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 128 | 64 | 41.938 [40.000, 41.938] | 41.938 [41.938, 41.938] | 32.000 [32.000, 32.000] |
| MVCC | 1024 | 1 | 164.000 [164.000, 164.000] | 164.000 [40.000, 164.000] | 32.000 [32.000, 32.000] |
| MVCC | 1024 | 8 | 55.500 [55.500, 55.500] | 55.500 [55.500, 55.500] | 32.000 [32.000, 32.000] |
| Single version | 1 | 1 | 164.000 [164.000, 164.000] | 164.000 [40.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 1 | 64 | 41.938 [41.938, 41.938] | 165.938 [43.875, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 128 | 1 | 164.000 [164.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 128 | 64 | 41.938 [41.938, 41.938] | 165.938 [165.938, 165.938] | 32.000 [32.000, 32.000] |
| Single version | 1024 | 1 | 164.000 [40.000, 164.000] | 164.000 [164.000, 164.000] | 32.000 [32.000, 32.000] |
| Single version | 1024 | 8 | 55.500 [55.500, 55.500] | 151.500 [151.500, 151.500] | 32.000 [32.000, 32.000] |

## Linux write accounting during post-update reads

Values are medians [minimum, maximum] across 6 matched trials, in KiB per complete read phase. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 64 | 0.000 [0.000, 0.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 64 | 0.000 [0.000, 0.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 8 | 0.000 [0.000, 0.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 64 | 0.000 [0.000, 0.000] | 128.000 [4.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 64 | 0.000 [0.000, 0.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 8 | 0.000 [0.000, 0.000] | 128.000 [128.000, 128.000] | 0.000 [0.000, 0.000] |

## Linux write accounting during reopened reads

Values are medians [minimum, maximum] across 6 matched trials, in KiB per complete reopened read phase. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 128 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| MVCC | 1024 | 8 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 128 | 64 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 1 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |
| Single version | 1024 | 8 | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] | 0.000 [0.000, 0.000] |

These are optional `/proc/self/io` process counters sampled outside call clocks. Read phases include first/host-alias checks, separate transactions, repeat batches, rooting conversions and checksum guards. Unflushed mapped cache stores can produce zero deltas. Zero accounting does not mean no cache writes or no PMEM traffic. Delayed writeback and process attribution prevent interpreting these values as physical traffic, flush counts or object-record bytes. `wchar`, `syscw` and cancelled-write deltas are also retained in the CSVs. Logical file length includes capacity and is reported separately from accounting.

## Resident memory before updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 20.635 [19.391, 22.613] | 22.457 [21.523, 23.203] | 22.242 [21.918, 22.492] |
| MVCC | 1 | 64 | 21.568 [20.496, 22.473] | 22.602 [22.230, 23.121] | 22.396 [22.164, 22.531] |
| MVCC | 128 | 1 | 20.936 [20.754, 22.867] | 22.738 [22.398, 23.352] | 22.619 [22.520, 23.156] |
| MVCC | 128 | 64 | 21.500 [20.750, 22.727] | 23.025 [22.648, 23.324] | 22.639 [22.363, 23.098] |
| MVCC | 1024 | 1 | 23.586 [22.551, 24.559] | 24.621 [24.449, 25.113] | 24.820 [24.504, 24.953] |
| MVCC | 1024 | 8 | 22.689 [22.496, 24.594] | 24.490 [24.062, 25.246] | 24.689 [24.297, 24.883] |
| Single version | 1 | 1 | 21.160 [20.008, 22.742] | 21.430 [20.137, 22.570] | 21.793 [21.691, 21.914] |
| Single version | 1 | 64 | 21.211 [20.008, 22.824] | 21.260 [19.973, 22.598] | 21.760 [21.680, 21.926] |
| Single version | 128 | 1 | 21.330 [20.199, 22.648] | 21.480 [20.305, 22.691] | 21.969 [21.832, 22.188] |
| Single version | 128 | 64 | 20.334 [19.105, 22.551] | 20.463 [19.074, 22.707] | 21.896 [21.754, 22.164] |
| Single version | 1024 | 1 | 22.830 [22.070, 24.730] | 23.420 [22.188, 24.594] | 22.564 [22.426, 22.723] |
| Single version | 1024 | 8 | 23.262 [22.062, 24.730] | 23.365 [22.195, 24.598] | 22.664 [22.320, 22.770] |

## Resident memory before updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 4.855 [4.855, 4.867] | 4.871 [4.855, 4.875] | 4.832 [4.828, 4.832] |
| MVCC | 1 | 64 | 4.855 [4.852, 4.871] | 4.855 [4.855, 4.859] | 4.832 [4.828, 4.832] |
| MVCC | 128 | 1 | 4.979 [4.977, 4.980] | 4.973 [4.945, 4.977] | 5.004 [4.996, 5.391] |
| MVCC | 128 | 64 | 4.979 [4.977, 4.980] | 4.973 [4.973, 4.977] | 5.199 [5.004, 5.391] |
| MVCC | 1024 | 1 | 6.645 [6.641, 6.645] | 6.641 [6.641, 6.645] | 7.121 [7.121, 7.121] |
| MVCC | 1024 | 8 | 6.645 [6.641, 6.645] | 6.641 [6.641, 6.645] | 7.121 [7.121, 7.125] |
| Single version | 1 | 1 | 4.865 [4.863, 4.867] | 4.859 [4.855, 4.871] | 4.834 [4.828, 4.898] |
| Single version | 1 | 64 | 4.863 [4.863, 4.867] | 4.859 [4.855, 4.875] | 4.832 [4.832, 4.898] |
| Single version | 128 | 1 | 4.951 [4.938, 4.953] | 4.963 [4.961, 4.965] | 4.910 [4.895, 4.918] |
| Single version | 128 | 64 | 4.951 [4.949, 4.953] | 4.961 [4.961, 4.965] | 4.910 [4.898, 4.922] |
| Single version | 1024 | 1 | 6.738 [6.734, 6.742] | 6.750 [6.746, 6.750] | 5.492 [5.492, 5.496] |
| Single version | 1024 | 8 | 6.738 [6.734, 6.742] | 6.750 [6.746, 6.750] | 5.490 [5.488, 5.496] |

## Resident memory before updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 15.779 [14.523, 17.758] | 17.592 [16.648, 18.332] | 17.412 [17.086, 17.660] |
| MVCC | 1 | 64 | 16.705 [15.629, 17.617] | 17.744 [17.375, 18.266] | 17.566 [17.336, 17.699] |
| MVCC | 128 | 1 | 15.957 [15.773, 17.887] | 17.777 [17.426, 18.375] | 17.592 [17.516, 17.766] |
| MVCC | 128 | 64 | 16.520 [15.770, 17.750] | 18.053 [17.676, 18.352] | 17.605 [17.156, 17.707] |
| MVCC | 1024 | 1 | 16.941 [15.910, 17.918] | 17.979 [17.809, 18.469] | 17.699 [17.383, 17.832] |
| MVCC | 1024 | 8 | 16.045 [15.852, 17.949] | 17.850 [17.422, 18.602] | 17.566 [17.172, 17.762] |
| Single version | 1 | 1 | 16.295 [15.145, 17.879] | 16.572 [15.277, 17.715] | 16.945 [16.832, 17.086] |
| Single version | 1 | 64 | 16.344 [15.145, 17.961] | 16.402 [15.098, 17.738] | 16.928 [16.848, 17.082] |
| Single version | 128 | 1 | 16.381 [15.258, 17.695] | 16.518 [15.344, 17.727] | 17.059 [16.914, 17.289] |
| Single version | 128 | 64 | 15.385 [14.152, 17.598] | 15.502 [14.109, 17.746] | 16.988 [16.855, 17.262] |
| Single version | 1024 | 1 | 16.090 [15.328, 17.992] | 16.672 [15.438, 17.844] | 17.072 [16.934, 17.230] |
| Single version | 1024 | 8 | 16.525 [15.324, 17.992] | 16.615 [15.445, 17.848] | 17.174 [16.832, 17.281] |

## Resident memory after updates: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 20.885 [19.645, 22.898] | 22.654 [21.746, 23.402] | 22.281 [21.926, 22.500] |
| MVCC | 1 | 64 | 22.352 [21.266, 23.246] | 23.309 [22.938, 23.828] | 22.906 [22.746, 23.031] |
| MVCC | 128 | 1 | 21.266 [21.086, 23.230] | 23.014 [22.734, 23.625] | 22.705 [22.605, 23.164] |
| MVCC | 128 | 64 | 22.393 [21.574, 23.586] | 23.791 [23.387, 24.090] | 23.148 [23.004, 23.598] |
| MVCC | 1024 | 1 | 23.838 [22.793, 24.871] | 24.846 [24.676, 25.336] | 24.828 [24.574, 24.961] |
| MVCC | 1024 | 8 | 22.988 [22.793, 24.941] | 24.771 [24.406, 25.527] | 24.752 [24.359, 24.945] |
| Single version | 1 | 1 | 21.355 [20.203, 22.938] | 21.625 [20.332, 22.766] | 21.863 [21.711, 22.016] |
| Single version | 1 | 64 | 21.918 [20.715, 23.145] | 21.967 [20.684, 23.305] | 22.334 [22.035, 22.551] |
| Single version | 128 | 1 | 21.609 [20.480, 22.922] | 21.773 [20.598, 22.984] | 22.086 [21.992, 22.375] |
| Single version | 128 | 64 | 21.100 [19.918, 23.316] | 21.248 [19.922, 23.492] | 22.525 [22.375, 22.906] |
| Single version | 1024 | 1 | 23.119 [22.078, 24.738] | 23.617 [22.387, 24.789] | 23.037 [23.012, 23.312] |
| Single version | 1024 | 8 | 23.324 [22.125, 24.793] | 23.617 [22.449, 24.848] | 23.225 [22.840, 23.414] |

## Resident memory after updates: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 5.043 [5.043, 5.059] | 5.062 [5.043, 5.066] | 4.832 [4.828, 4.832] |
| MVCC | 1 | 64 | 5.062 [5.059, 5.082] | 5.062 [5.062, 5.066] | 4.848 [4.832, 4.852] |
| MVCC | 128 | 1 | 5.244 [5.242, 5.246] | 5.238 [5.215, 5.242] | 5.082 [5.074, 5.391] |
| MVCC | 128 | 64 | 5.244 [5.242, 5.246] | 5.238 [5.238, 5.242] | 5.238 [5.082, 5.391] |
| MVCC | 1024 | 1 | 6.824 [6.820, 6.824] | 6.859 [6.859, 6.859] | 7.121 [7.121, 7.121] |
| MVCC | 1024 | 8 | 6.824 [6.820, 6.824] | 6.859 [6.859, 6.863] | 7.121 [7.121, 7.125] |
| Single version | 1 | 1 | 5.053 [5.051, 5.055] | 5.047 [5.043, 5.062] | 4.834 [4.828, 4.898] |
| Single version | 1 | 64 | 5.070 [5.070, 5.074] | 5.066 [5.062, 5.086] | 4.852 [4.832, 4.898] |
| Single version | 128 | 1 | 5.219 [5.215, 5.254] | 5.248 [5.246, 5.250] | 5.006 [4.996, 5.020] |
| Single version | 128 | 64 | 5.217 [5.215, 5.219] | 5.246 [5.246, 5.250] | 5.008 [4.996, 5.020] |
| Single version | 1024 | 1 | 6.738 [6.734, 6.742] | 6.938 [6.934, 6.941] | 5.949 [5.945, 5.949] |
| Single version | 1024 | 8 | 6.738 [6.734, 6.742] | 6.938 [6.938, 6.941] | 5.947 [5.945, 5.949] |

## Resident memory after updates: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 15.842 [14.586, 17.855] | 17.600 [16.680, 18.340] | 17.451 [17.094, 17.668] |
| MVCC | 1 | 64 | 17.279 [16.188, 18.184] | 18.244 [17.875, 18.766] | 18.066 [17.898, 18.199] |
| MVCC | 128 | 1 | 16.021 [15.840, 17.984] | 17.785 [17.496, 18.383] | 17.600 [17.523, 17.773] |
| MVCC | 128 | 64 | 17.146 [16.328, 18.344] | 18.553 [18.148, 18.852] | 18.064 [17.656, 18.207] |
| MVCC | 1024 | 1 | 17.014 [15.973, 18.051] | 17.986 [17.816, 18.477] | 17.707 [17.453, 17.840] |
| MVCC | 1024 | 8 | 16.164 [15.969, 18.117] | 17.912 [17.547, 18.664] | 17.629 [17.234, 17.824] |
| Single version | 1 | 1 | 16.303 [15.152, 17.887] | 16.580 [15.285, 17.723] | 17.010 [16.879, 17.180] |
| Single version | 1 | 64 | 16.844 [15.645, 18.074] | 16.902 [15.598, 18.238] | 17.492 [17.203, 17.652] |
| Single version | 128 | 1 | 16.389 [15.266, 17.703] | 16.525 [15.352, 17.734] | 17.078 [16.996, 17.359] |
| Single version | 128 | 64 | 15.885 [14.699, 18.098] | 16.002 [14.672, 18.246] | 17.518 [17.355, 17.887] |
| Single version | 1024 | 1 | 16.379 [15.336, 18.000] | 16.680 [15.445, 17.852] | 17.090 [17.066, 17.363] |
| Single version | 1024 | 8 | 16.588 [15.387, 18.055] | 16.678 [15.508, 17.910] | 17.277 [16.895, 17.469] |

## Resident memory immediately after reopening: VmRSS

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 18.381 [17.473, 20.301] | 20.084 [19.402, 20.789] | 20.010 [19.891, 20.355] |
| MVCC | 1 | 64 | 25.113 [24.234, 26.004] | 26.033 [25.750, 26.566] | 25.945 [25.785, 26.113] |
| MVCC | 128 | 1 | 18.861 [18.668, 20.742] | 20.656 [20.242, 21.105] | 20.678 [20.453, 21.250] |
| MVCC | 128 | 64 | 25.631 [24.652, 27.723] | 26.857 [26.301, 27.145] | 26.568 [26.270, 27.094] |
| MVCC | 1024 | 1 | 20.887 [19.758, 21.926] | 21.930 [21.590, 22.285] | 22.352 [22.086, 22.484] |
| MVCC | 1024 | 8 | 20.799 [20.715, 22.887] | 22.617 [22.328, 23.324] | 23.027 [22.844, 23.219] |
| Single version | 1 | 1 | 18.705 [17.574, 20.340] | 18.971 [17.793, 20.180] | 19.684 [19.613, 19.793] |
| Single version | 1 | 64 | 24.629 [23.434, 27.371] | 24.711 [23.449, 25.938] | 25.441 [25.180, 25.609] |
| Single version | 128 | 1 | 19.090 [17.957, 20.379] | 19.490 [18.355, 20.746] | 20.064 [19.977, 20.406] |
| Single version | 128 | 64 | 23.941 [23.145, 26.133] | 24.334 [23.367, 26.555] | 25.926 [25.773, 26.184] |
| Single version | 1024 | 1 | 20.502 [19.348, 21.898] | 20.709 [19.469, 22.031] | 21.117 [21.012, 21.297] |
| Single version | 1024 | 8 | 21.383 [20.168, 22.805] | 21.537 [20.293, 22.875] | 22.043 [21.730, 22.227] |

## Resident memory immediately after reopening: RssAnon

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 2.598 [2.598, 2.609] | 2.613 [2.598, 2.617] | 2.574 [2.570, 2.574] |
| MVCC | 1 | 64 | 2.598 [2.594, 2.613] | 2.598 [2.598, 2.602] | 2.574 [2.570, 2.574] |
| MVCC | 128 | 1 | 2.941 [2.938, 2.945] | 2.922 [2.918, 3.129] | 2.922 [2.918, 3.383] |
| MVCC | 128 | 64 | 2.941 [2.938, 2.945] | 2.918 [2.914, 2.926] | 3.154 [2.922, 3.383] |
| MVCC | 1024 | 1 | 3.951 [3.734, 4.117] | 4.125 [3.887, 4.129] | 4.586 [4.547, 4.590] |
| MVCC | 1024 | 8 | 3.961 [3.953, 4.121] | 4.133 [4.109, 4.137] | 4.572 [4.555, 4.594] |
| Single version | 1 | 1 | 2.607 [2.605, 2.609] | 2.602 [2.598, 2.613] | 2.576 [2.570, 2.641] |
| Single version | 1 | 64 | 2.605 [2.605, 2.609] | 2.602 [2.598, 2.617] | 2.574 [2.574, 2.641] |
| Single version | 128 | 1 | 2.879 [2.875, 2.910] | 3.162 [3.160, 3.164] | 2.828 [2.828, 2.832] |
| Single version | 128 | 64 | 2.893 [2.887, 2.895] | 3.160 [3.160, 3.164] | 2.840 [2.836, 2.898] |
| Single version | 1024 | 1 | 4.182 [4.141, 4.223] | 4.229 [4.219, 4.430] | 3.875 [3.871, 3.879] |
| Single version | 1024 | 8 | 4.227 [4.223, 4.422] | 4.336 [4.234, 4.434] | 3.875 [3.875, 3.879] |

## Resident memory immediately after reopening: RssFile

Values are medians [minimum, maximum] across 6 matched trials, in MiB of process-wide resident accounting. N/A means unavailable or incomplete accounting.

| Visibility | Parents | Commits | Unshortened offset | Shortened offset | Object table |
|---|---:|---:|---:|---:|---:|
| MVCC | 1 | 1 | 15.783 [14.863, 17.703] | 17.477 [16.785, 18.176] | 17.438 [17.316, 17.781] |
| MVCC | 1 | 64 | 22.518 [21.625, 23.398] | 23.432 [23.152, 23.969] | 23.373 [23.215, 23.539] |
| MVCC | 128 | 1 | 15.918 [15.727, 17.801] | 17.629 [17.324, 18.184] | 17.699 [17.531, 17.867] |
| MVCC | 128 | 64 | 22.689 [21.711, 24.777] | 23.936 [23.387, 24.227] | 23.523 [23.297, 23.711] |
| MVCC | 1024 | 1 | 16.922 [15.809, 17.980] | 17.807 [17.637, 18.297] | 17.777 [17.496, 17.910] |
| MVCC | 1024 | 8 | 16.842 [16.648, 18.766] | 18.498 [18.195, 19.188] | 18.453 [18.258, 18.660] |
| Single version | 1 | 1 | 16.098 [14.969, 17.734] | 16.371 [15.191, 17.582] | 17.107 [17.000, 17.215] |
| Single version | 1 | 64 | 22.020 [20.828, 24.766] | 22.111 [20.832, 23.336] | 22.867 [22.605, 23.000] |
| Single version | 128 | 1 | 16.209 [15.082, 17.500] | 16.328 [15.195, 17.582] | 17.234 [17.148, 17.578] |
| Single version | 128 | 64 | 21.051 [20.250, 23.238] | 21.174 [20.203, 23.395] | 23.057 [22.934, 23.340] |
| Single version | 1024 | 1 | 16.318 [15.125, 17.758] | 16.482 [15.234, 17.676] | 17.240 [17.137, 17.422] |
| Single version | 1024 | 8 | 17.152 [15.945, 18.578] | 17.221 [16.055, 18.441] | 18.166 [17.855, 18.348] |

RSS snapshots are optional, approximate `/proc/self/status` accounting converted to bytes, outside timed windows and before reopened guest reads/oracles. They include engine/code, mappings, allocator state and harness allocations; they do not isolate object payload RAM or exact heap size.

## Verification and scope

- Plan order: `rotating three-variant order, reversed in second three rounds`. CPU pin: 14. The controller does not reserve an exclusive core or stop unrelated jobs. Host and per-case load snapshots remain in the raw evidence; paired ranges do not remove all machine noise.
- Per read phase: 100 separate alias transactions and 100 separate direct-child transactions, plus first-alias/host checks where applicable and 2000 repeat iterations per path.
- Distinct parents share one child; padding fields per parent: 1. The child starts at 7 and ends at 7 plus the exact committed-update count. The complete graph and aliases are checked after writes, reopening, GC, and reopening GC results.
- Both visibility profiles read current committed state. There is no pinned old MVCC snapshot across updates, concurrent writer, moving-GC experiment or power-failure test.
- Compilation, instantiation, seeding, initial read warmup and full graph oracles are outside native call timing. Commit and any read-triggered maintenance within the guest/runtime call remain timed.
- Source facts or a source diagram do not by themselves apportion measured costs. No traversal counts or profile-based causal attribution are inferred from timing ratios.
- Analysis rechecks the exact campaign validator, archived runner, build manifest, binaries, plan, every stdout/stderr and validation receipt, then reruns native contracts. Missing variants, duplicate trials, altered checksums or incomplete campaigns are rejected.

## Reproduction and evidence

Campaign: `/home/shisoft/.cache/wasmtime-offset-shortening-comparison-20261112/measured-v1`.

- [Variant summaries](summary.csv) and [pairwise summaries](pairwise_summary.csv).
- [Individual numeric observations](observations.csv) and [matched ratios](pairs.csv).
- [Source, binary, raw-input and analyzer bindings](inputs.json).
- `compare.py build` / `compare.py run` own source preparation and native execution; `analyze.py` owns independent revalidation and tabulation. This generator adds presentation only.
