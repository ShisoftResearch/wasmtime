# Logging cost model runs: summary

## Commit latency, probe off (phase T)

| phase | cell | kind | K | workers | reps | median of mean (µs) | mean ± 95% CI | min..max | median p50 | median p99 (worst worker) |
|---|---|---|---|---|---|---|---|---|---|---|
| K | sv.table.redo | object | 4 | 1 | 5 | 60.0 | 60.40 ± 1.42 | 59.0..62.1 | 58.1 | 77.3 |
| K | sv.table.redo | tmemory | 4 | 1 | 5 | 32.5 | 32.67 ± 1.40 | 31.5..34.5 | 31.3 | 46.7 |
| K | sv.table.undo | object | 4 | 1 | 5 | 58.0 | 57.90 ± 0.73 | 57.0..58.6 | 56.2 | 75.4 |
| K | sv.table.undo | tmemory | 4 | 1 | 5 | 32.1 | 32.38 ± 0.98 | 31.8..33.7 | 31.0 | 42.1 |
| K | sv.table.zero | object | 4 | 1 | 5 | 50.0 | 50.12 ± 0.72 | 49.4..51.0 | 48.3 | 65.6 |
| K | sv.table.zero | tmemory | 4 | 1 | 5 | 31.9 | 31.84 ± 0.52 | 31.3..32.4 | 30.8 | 40.7 |
| T | sv.table.redo | object | 1 | 1 | 5 | 36.9 | 37.05 ± 0.65 | 36.5..37.6 | 34.9 | 52.2 |
| T | sv.table.redo | object | 1 | 8 | 5 | 190.1 | 189.88 ± 5.42 | 183.7..194.9 | 196.9 | 301.5 |
| T | sv.table.redo | tmemory | 1 | 1 | 5 | 16.0 | 15.99 ± 0.39 | 15.6..16.4 | 15.5 | 21.9 |
| T | sv.table.redo | tmemory | 1 | 8 | 5 | 37.4 | 37.15 ± 1.81 | 35.7..39.1 | 45.1 | 87.4 |
| T | sv.table.undo | object | 1 | 1 | 5 | 36.3 | 36.95 ± 1.89 | 35.6..39.3 | 33.9 | 58.9 |
| T | sv.table.undo | object | 1 | 8 | 5 | 190.8 | 188.38 ± 10.88 | 174.0..197.0 | 192.8 | 262.7 |
| T | sv.table.undo | tmemory | 1 | 1 | 5 | 15.8 | 15.81 ± 0.18 | 15.7..16.0 | 15.5 | 22.9 |
| T | sv.table.undo | tmemory | 1 | 8 | 5 | 34.7 | 34.42 ± 1.86 | 32.0..36.2 | 41.8 | 73.8 |
| T | sv.table.zero | object | 1 | 1 | 5 | 33.0 | 33.39 ± 1.18 | 32.7..35.0 | 31.9 | 45.3 |
| T | sv.table.zero | object | 1 | 8 | 5 | 192.1 | 192.08 ± 4.02 | 188.6..196.4 | 199.5 | 314.6 |
| T | sv.table.zero | tmemory | 1 | 1 | 5 | 15.8 | 15.79 ± 0.33 | 15.4..16.0 | 15.5 | 23.5 |
| T | sv.table.zero | tmemory | 1 | 8 | 5 | 36.1 | 36.12 ± 3.05 | 32.3..38.5 | 41.7 | 75.7 |

## Persistence operations per commit, 1 worker (phase S, probe on)

| cell | kind | K | writes | write B | atomic | flush ranges | flush lines | fences | events per commit |
|---|---|---|---|---|---|---|---|---|---|
| sv.table.redo | object | 1 | 6.00 | 280 | 0.00 | 6.00 | 9.50 | 5.00 | stream.held 1.00 |
| sv.table.redo | object | 4 | 21.00 | 1024 | 0.00 | 12.00 | 25.00 | 8.00 | stream.held 1.00 |
| sv.table.redo | tmemory | 1 | 6.00 | 264 | 0.00 | 6.00 | 8.37 | 5.00 | stream.held 1.00 |
| sv.table.redo | tmemory | 4 | 21.00 | 960 | 0.00 | 12.00 | 20.50 | 8.00 | stream.held 1.00 |
| sv.table.undo | object | 1 | 6.00 | 280 | 0.00 | 6.00 | 9.50 | 5.00 | stream.held 1.00 |
| sv.table.undo | object | 4 | 21.00 | 1024 | 0.00 | 12.00 | 25.00 | 8.00 | stream.held 1.00 |
| sv.table.undo | tmemory | 1 | 6.00 | 264 | 0.00 | 6.00 | 8.37 | 5.00 | stream.held 1.00 |
| sv.table.undo | tmemory | 4 | 21.00 | 960 | 0.00 | 12.00 | 20.50 | 8.00 | stream.held 1.00 |
| sv.table.zero | object | 1 | 5.00 | 208 | 0.00 | 5.00 | 7.50 | 4.00 | stream.held 1.00 |
| sv.table.zero | object | 4 | 17.00 | 736 | 0.00 | 8.00 | 17.00 | 7.00 | stream.held 1.00 |
| sv.table.zero | tmemory | 1 | 6.00 | 264 | 0.00 | 6.00 | 8.37 | 5.00 | stream.held 1.00 |
| sv.table.zero | tmemory | 4 | 21.00 | 960 | 0.00 | 12.00 | 20.50 | 8.00 | stream.held 1.00 |

## Step breakdown, probe on (phase P, median of 3 reps; ns and ops per commit)

### sv.table.redo object K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 12357 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 8037 | 4.00 | 6.00 | 3.00 |
| lp.authority | 4391 | 1.00 | 1.50 | 1.00 |
| redo.install_object_homes | 2221 | 1.00 | 2.00 | 1.00 |
| sv.complete | 1987 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 1891 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1444 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1237 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1001 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 716 | 0.00 | 0.00 | 0.00 |
| sv.validate | 567 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 471 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 424 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 327 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 297 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 232 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 194 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 190 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 159 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 133 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 115 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 104 | 0.00 | 0.00 | 0.00 |
| redo.service_home_installs | 84 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 83 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 70 | 0.00 | 0.00 | 0.00 |
| redo.install_tmemory_homes | 70 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 69 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 64 | 0.00 | 0.00 | 0.00 |
| sv.admission | 55 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 39394 | | | |

### sv.table.redo object K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 155380 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 9509 | 4.00 | 6.00 | 3.00 |
| sv.stage_objects | 5690 | 0.00 | 0.00 | 0.00 |
| lp.authority | 4867 | 1.00 | 1.50 | 1.00 |
| redo.install_object_homes | 3024 | 1.00 | 2.00 | 1.00 |
| sv.complete | 2391 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1791 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1694 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1179 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 832 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 724 | 0.00 | 0.00 | 0.00 |
| sv.validate | 648 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 554 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 415 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 371 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 314 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 298 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 260 | 0.00 | 0.00 | 0.00 |
| redo.service_home_installs | 193 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 185 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 156 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 126 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 101 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 94 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 74 | 0.00 | 0.00 | 0.00 |
| redo.install_tmemory_homes | 73 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 70 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 68 | 0.00 | 0.00 | 0.00 |
| sv.admission | 67 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 191135 | | | |

### sv.table.redo tmemory K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 6946 | 4.00 | 5.88 | 3.00 |
| lp.authority | 3786 | 1.00 | 1.50 | 1.00 |
| tm.epilogue | 1836 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1375 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1191 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 918 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 540 | 0.00 | 0.00 | 0.00 |
| tm.remove_staged | 267 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 180 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 74 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 17186 | | | |

### sv.table.redo tmemory K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 14407 | 4.00 | 5.88 | 3.00 |
| lp.authority | 7754 | 1.00 | 1.50 | 1.00 |
| tm.epilogue | 3886 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 2886 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2719 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 2097 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 1216 | 0.00 | 0.00 | 0.00 |
| tm.remove_staged | 483 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 317 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 144 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 36163 | | | |

### sv.table.undo object K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 13084 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 8257 | 4.00 | 6.00 | 3.00 |
| lp.authority | 4485 | 1.00 | 1.50 | 1.00 |
| sv.complete | 2040 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 1998 | 0.00 | 0.00 | 0.00 |
| undo.write_homes | 1495 | 1.00 | 2.00 | 1.00 |
| sv.permits | 1491 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1251 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1086 | 0.00 | 0.00 | 0.00 |
| sv.validate | 632 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 610 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 451 | 0.00 | 0.00 | 0.00 |
| undo.register_pre_images | 401 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 361 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 356 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 319 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 182 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 182 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 163 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 131 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 103 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 101 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 97 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 72 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 71 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 68 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 60 | 0.00 | 0.00 | 0.00 |
| sv.admission | 56 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 40138 | | | |

### sv.table.undo object K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 151708 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 9420 | 4.00 | 6.00 | 3.00 |
| sv.stage_objects | 5530 | 0.00 | 0.00 | 0.00 |
| lp.authority | 4808 | 1.00 | 1.50 | 1.00 |
| sv.complete | 2344 | 0.00 | 0.00 | 0.00 |
| undo.write_homes | 2027 | 1.00 | 2.00 | 1.00 |
| sv.permits | 1835 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1787 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1208 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 818 | 0.00 | 0.00 | 0.00 |
| sv.validate | 637 | 0.00 | 0.00 | 0.00 |
| undo.register_pre_images | 627 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 553 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 521 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 394 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 349 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 285 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 191 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 184 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 140 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 105 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 102 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 97 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 78 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 77 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 71 | 0.00 | 0.00 | 0.00 |
| sv.admission | 68 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 68 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 186459 | | | |

### sv.table.undo tmemory K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 6766 | 4.00 | 5.88 | 3.00 |
| lp.authority | 3780 | 1.00 | 1.50 | 1.00 |
| tm.epilogue | 1751 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1350 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1148 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 913 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 315 | 0.00 | 0.00 | 0.00 |
| tm.remove_staged | 221 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 133 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 53 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 16473 | | | |

### sv.table.undo tmemory K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 14474 | 4.00 | 5.88 | 3.00 |
| lp.authority | 8002 | 1.00 | 1.50 | 1.00 |
| tm.epilogue | 3919 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 3003 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2801 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 2083 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 732 | 0.00 | 0.00 | 0.00 |
| tm.remove_staged | 430 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 251 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 106 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 35936 | | | |

### sv.table.zero object K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 12113 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 7381 | 4.00 | 6.00 | 3.00 |
| lp.authority | 4273 | 1.00 | 1.50 | 1.00 |
| sv.complete | 1748 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 1730 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 1495 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1229 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1117 | 0.00 | 0.00 | 0.00 |
| sv.promote | 945 | 0.00 | 0.00 | 0.00 |
| sv.validate | 531 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 317 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 317 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 268 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 189 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 188 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 176 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 126 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 114 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 80 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 75 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 71 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 69 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 69 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 64 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 61 | 0.00 | 0.00 | 0.00 |
| sv.admission | 57 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 35296 | | | |

### sv.table.zero object K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 153102 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 9419 | 4.00 | 6.00 | 3.00 |
| sv.stage_objects | 5383 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 5113 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5065 | 1.00 | 1.50 | 1.00 |
| sv.complete | 2265 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1724 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1665 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1154 | 0.00 | 0.00 | 0.00 |
| sv.validate | 629 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 462 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 388 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 323 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 305 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 266 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 243 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 154 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 150 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 87 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 86 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 80 | 0.00 | 0.00 | 0.00 |
| sv.admission | 75 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 67 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 67 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 65 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 58 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 188811 | | | |

### sv.table.zero tmemory K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 6979 | 4.00 | 5.88 | 3.00 |
| lp.authority | 3832 | 1.00 | 1.50 | 1.00 |
| tm.epilogue | 1788 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1328 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1184 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 932 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 313 | 0.00 | 0.00 | 0.00 |
| tm.remove_staged | 246 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 119 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 59 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 16736 | | | |

### sv.table.zero tmemory K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 16064 | 4.00 | 5.88 | 3.00 |
| lp.authority | 8582 | 1.00 | 1.50 | 1.00 |
| tm.epilogue | 4014 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 3102 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2825 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 2256 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 725 | 0.00 | 0.00 | 0.00 |
| tm.remove_staged | 473 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 199 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 119 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 38247 | | | |

