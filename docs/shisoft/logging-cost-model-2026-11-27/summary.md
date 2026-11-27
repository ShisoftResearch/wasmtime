# Logging cost model runs: summary

## Commit latency, probe off (phase T)

| cell | kind | workers | reps | median of mean (µs) | min..max | median p50 | median p99 (worst worker) |
|---|---|---|---|---|---|---|---|
| mvcc.offset.redo | object | 1 | 5 | 83.3 | 83.0..83.8 | 80.6 | 101.8 |
| mvcc.offset.redo | object | 8 | 5 | 2729.3 | 2399.7..2987.4 | 2389.6 | 10631.0 |
| mvcc.offset.redo | tmemory | 1 | 5 | 30.2 | 29.9..30.6 | 30.0 | 33.1 |
| mvcc.offset.redo | tmemory | 8 | 5 | 567.4 | 501.9..578.2 | 562.0 | 1323.1 |
| mvcc.offset.undo | object | 1 | 5 | 81.0 | 79.8..82.9 | 77.9 | 100.6 |
| mvcc.offset.undo | object | 8 | 5 | 2485.6 | 2428.3..2520.5 | 2561.7 | 5100.4 |
| mvcc.offset.undo | tmemory | 1 | 5 | 30.6 | 30.4..30.7 | 30.3 | 33.6 |
| mvcc.offset.undo | tmemory | 8 | 5 | 463.8 | 460.6..469.1 | 436.2 | 1189.6 |
| mvcc.offset.zero | object | 1 | 5 | 4003.3 | 3964.2..4062.9 | 3925.6 | 6359.3 |
| mvcc.offset.zero | object | 8 | 5 | 274391.8 | 258956.7..289662.8 | 174543.2 | 3123803.6 |
| mvcc.offset.zero | tmemory | 1 | 5 | 30.1 | 30.0..30.3 | 29.9 | 33.5 |
| mvcc.offset.zero | tmemory | 8 | 5 | 463.4 | 452.1..468.7 | 431.2 | 1199.1 |
| mvcc.table.redo | object | 1 | 5 | 44.5 | 43.6..45.3 | 41.7 | 60.6 |
| mvcc.table.redo | object | 8 | 5 | 133.7 | 124.8..137.9 | 126.8 | 245.7 |
| mvcc.table.redo | tmemory | 1 | 5 | 29.1 | 28.8..29.3 | 28.9 | 31.9 |
| mvcc.table.redo | tmemory | 8 | 5 | 538.2 | 525.6..542.7 | 524.6 | 1259.8 |
| mvcc.table.undo | object | 1 | 5 | 42.4 | 42.2..44.2 | 40.0 | 57.6 |
| mvcc.table.undo | object | 8 | 5 | 67.1 | 66.4..69.6 | 62.7 | 101.7 |
| mvcc.table.undo | tmemory | 1 | 5 | 28.6 | 28.5..28.9 | 28.4 | 31.5 |
| mvcc.table.undo | tmemory | 8 | 5 | 394.8 | 381.5..401.1 | 365.3 | 1122.9 |
| mvcc.table.zero | object | 1 | 5 | 26.2 | 25.8..28.2 | 25.2 | 37.1 |
| mvcc.table.zero | object | 8 | 5 | 45.4 | 44.9..46.7 | 46.4 | 84.3 |
| mvcc.table.zero | tmemory | 1 | 5 | 29.1 | 28.7..29.6 | 28.9 | 32.3 |
| mvcc.table.zero | tmemory | 8 | 5 | 403.9 | 387.7..427.6 | 380.6 | 1108.8 |
| sv.offset.redo | object | 1 | 5 | 86.3 | 86.1..87.2 | 83.8 | 105.4 |
| sv.offset.redo | object | 8 | 5 | 2400.0 | 2126.2..2706.9 | 2113.5 | 5588.1 |
| sv.offset.redo | tmemory | 1 | 5 | 27.8 | 27.6..28.1 | 27.6 | 30.9 |
| sv.offset.redo | tmemory | 8 | 5 | 319.5 | 311.5..328.6 | 332.8 | 523.3 |
| sv.offset.undo | object | 1 | 5 | 86.3 | 85.5..87.1 | 83.8 | 104.8 |
| sv.offset.undo | object | 8 | 5 | 2525.8 | 2188.9..2707.2 | 2431.3 | 5546.9 |
| sv.offset.undo | tmemory | 1 | 5 | 28.4 | 28.4..28.5 | 28.2 | 31.2 |
| sv.offset.undo | tmemory | 8 | 5 | 323.2 | 301.6..333.8 | 340.5 | 531.3 |
| sv.offset.zero | object | 1 | 5 | 3998.2 | 3986.7..4045.6 | 3958.6 | 6399.5 |
| sv.offset.zero | object | 8 | 5 | 272570.4 | 230052.3..288076.7 | 172611.7 | 2920744.2 |
| sv.offset.zero | tmemory | 1 | 5 | 28.3 | 28.1..28.7 | 28.1 | 31.1 |
| sv.offset.zero | tmemory | 8 | 5 | 317.8 | 302.4..338.7 | 337.4 | 524.2 |
| sv.table.redo | object | 1 | 5 | 48.9 | 48.5..51.9 | 46.4 | 65.8 |
| sv.table.redo | object | 8 | 5 | 186.7 | 184.4..189.2 | 191.7 | 272.1 |
| sv.table.redo | tmemory | 1 | 5 | 27.0 | 26.7..27.1 | 26.8 | 29.7 |
| sv.table.redo | tmemory | 8 | 5 | 51.4 | 46.9..55.1 | 57.5 | 104.4 |
| sv.table.undo | object | 1 | 5 | 47.6 | 47.4..48.0 | 45.0 | 63.7 |
| sv.table.undo | object | 8 | 5 | 179.7 | 166.0..192.9 | 183.4 | 249.8 |
| sv.table.undo | tmemory | 1 | 5 | 26.8 | 26.5..27.1 | 26.7 | 29.5 |
| sv.table.undo | tmemory | 8 | 5 | 50.0 | 46.0..55.2 | 57.0 | 98.8 |
| sv.table.zero | object | 1 | 5 | 33.2 | 32.9..33.7 | 31.8 | 43.8 |
| sv.table.zero | object | 8 | 5 | 192.7 | 189.2..198.1 | 195.1 | 265.1 |
| sv.table.zero | tmemory | 1 | 5 | 26.9 | 26.8..27.5 | 26.8 | 29.7 |
| sv.table.zero | tmemory | 8 | 5 | 51.4 | 48.0..57.8 | 54.7 | 92.7 |

## Persistence operations per commit, 1 worker (phase S, probe on)

| cell | kind | K | writes | write B | atomic | flush ranges | flush lines | fences | events per commit |
|---|---|---|---|---|---|---|---|---|---|
| mvcc.offset.redo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.redo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.redo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.redo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.undo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.undo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.undo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.undo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.zero | object | 1 | 8.00 | 368 | 1.00 | 9.00 | 13.00 | 11.00 | alloc.data_chunk 1.00, stream.held 1.00 |
| mvcc.offset.zero | object | 4 | 17.00 | 1052 | 1.00 | 12.00 | 26.00 | 14.00 | alloc.data_chunk 1.00, stream.held 1.00 |
| mvcc.offset.zero | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.offset.zero | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.redo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.redo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.redo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.redo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.undo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.undo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.undo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.undo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.zero | object | 1 | 5.00 | 208 | 0.00 | 5.00 | 7.50 | 4.00 | stream.held 1.00 |
| mvcc.table.zero | object | 4 | 17.00 | 736 | 0.00 | 17.00 | 26.00 | 13.00 | stream.held 1.00 |
| mvcc.table.zero | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| mvcc.table.zero | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.redo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.redo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.redo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.redo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.undo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.undo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.undo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.undo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.zero | object | 1 | 8.00 | 368 | 1.00 | 9.00 | 13.00 | 11.00 | alloc.data_chunk 1.00, stream.held 1.00 |
| sv.offset.zero | object | 4 | 17.00 | 1052 | 1.00 | 12.00 | 26.00 | 14.00 | alloc.data_chunk 1.00, stream.held 1.00 |
| sv.offset.zero | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.offset.zero | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.redo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.redo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.redo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.redo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.undo | object | 1 | 10.00 | 376 | 6.00 | 15.00 | 17.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.undo | object | 4 | 25.00 | 1120 | 6.00 | 29.00 | 43.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.undo | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.undo | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.zero | object | 1 | 5.00 | 208 | 0.00 | 5.00 | 7.50 | 4.00 | stream.held 1.00 |
| sv.table.zero | object | 4 | 17.00 | 736 | 0.00 | 8.00 | 17.00 | 7.00 | stream.held 1.00 |
| sv.table.zero | tmemory | 1 | 10.00 | 360 | 6.00 | 15.00 | 16.00 | 15.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |
| sv.table.zero | tmemory | 4 | 25.00 | 1056 | 6.00 | 29.00 | 38.00 | 27.00 | alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00 |

## Step breakdown, probe on (phase P, median of 3 reps; ns and ops per commit)

### mvcc.offset.redo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.admission_prepare | 35746 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 16585 | 8.00 | 12.00 | 11.00 |
| lp.image_chunk_cleanup | 11241 | 1.00 | 3.00 | 2.00 |
| lp.authority | 5124 | 1.00 | 1.00 | 1.00 |
| mv.prepare | 3102 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2623 | 0.00 | 1.00 | 1.00 |
| mv.validate | 1582 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 1369 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1367 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 1344 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 1197 | 0.00 | 0.00 | 0.00 |
| mv.certification | 947 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 783 | 0.00 | 0.00 | 0.00 |
| mv.cleanup | 749 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 575 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 352 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 295 | 0.00 | 0.00 | 0.00 |
| mv.admission | 277 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 228 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 213 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 70 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 44 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 86786 | | | |

### mvcc.offset.redo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.admission_prepare | 2474513 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 194668 | 8.00 | 11.00 | 10.00 |
| lp.image_chunk_cleanup | 47397 | 0.93 | 2.85 | 1.93 |
| mv.publication_ids | 29257 | 0.00 | 0.00 | 0.00 |
| lp.authority | 22639 | 1.00 | 1.00 | 1.00 |
| mv.prepare | 16379 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 14025 | 0.00 | 0.00 | 0.00 |
| mv.cleanup | 13176 | 0.00 | 0.00 | 0.00 |
| mv.validate | 10732 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 6544 | 0.00 | 0.00 | 0.00 |
| mv.promote | 6437 | 0.00 | 0.00 | 0.00 |
| mv.certification | 5644 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 4819 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 3390 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 1814 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 1646 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 1459 | 0.00 | 0.00 | 0.00 |
| mv.admission | 1392 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 1055 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 1035 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 324 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 217 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 2855328 | | | |

### mvcc.offset.redo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 22687 | 9.00 | 13.00 | 12.00 |
| lp.image_chunk_cleanup | 3687 | 1.00 | 2.00 | 2.00 |
| tm.epilogue | 2529 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2226 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 31236 | | | |

### mvcc.offset.redo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 383503 | 9.00 | 13.00 | 12.00 |
| lp.image_chunk_cleanup | 162252 | 1.00 | 2.00 | 2.00 |
| tm.epilogue | 18407 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 12789 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 575742 | | | |

### mvcc.offset.undo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.admission_prepare | 34863 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 18642 | 9.00 | 14.00 | 12.00 |
| mv.cleanup | 5318 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5140 | 1.00 | 1.00 | 1.00 |
| mv.prepare | 2896 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 2783 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2585 | 0.00 | 1.00 | 1.00 |
| mv.validate | 1565 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 1379 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1345 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 1325 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 1095 | 0.00 | 0.00 | 0.00 |
| mv.certification | 959 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 714 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 350 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 286 | 0.00 | 0.00 | 0.00 |
| mv.admission | 274 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 269 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 194 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 186 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 72 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 42 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 82936 | | | |

### mvcc.offset.undo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.admission_prepare | 2227054 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 188276 | 9.00 | 14.00 | 12.00 |
| mv.cleanup | 27235 | 0.00 | 0.00 | 0.00 |
| lp.authority | 20053 | 1.00 | 1.00 | 1.00 |
| mv.prepare | 13898 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 13258 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 11279 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 10654 | 0.00 | 1.00 | 1.00 |
| mv.publication_ids | 9872 | 0.00 | 0.00 | 0.00 |
| mv.validate | 9340 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 6202 | 0.00 | 0.00 | 0.00 |
| mv.promote | 5889 | 0.00 | 0.00 | 0.00 |
| mv.certification | 5218 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 4001 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 1513 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 1370 | 0.00 | 0.00 | 0.00 |
| mv.admission | 1345 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 1233 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 950 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 868 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 346 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 197 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 2562428 | | | |

### mvcc.offset.undo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 23565 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 2711 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 2382 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2241 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 31067 | | | |

### mvcc.offset.undo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 421282 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 18801 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 13548 | 0.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 12320 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 466372 | | | |

### mvcc.offset.zero object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.publish_records | 3831307 | 7.00 | 11.50 | 10.00 |
| mv.admission_prepare | 34531 | 0.00 | 0.00 | 0.00 |
| lp.authority | 6762 | 1.00 | 1.50 | 1.00 |
| mv.cleanup | 6308 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 6100 | 0.00 | 0.00 | 0.00 |
| mv.prepare | 4323 | 0.00 | 0.00 | 0.00 |
| mv.validate | 2807 | 0.00 | 0.00 | 0.00 |
| mv.promote | 2686 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 2087 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 2081 | 0.00 | 0.00 | 0.00 |
| mv.certification | 1515 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 1334 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 1147 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 1058 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 1050 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 702 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 587 | 0.00 | 0.00 | 0.00 |
| mv.admission | 396 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 382 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 362 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 111 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 109 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 3910032 | | | |

### mvcc.offset.zero object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.admission_prepare | 251853187 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 40383959 | 7.00 | 11.50 | 10.00 |
| mv.validate | 77871 | 0.00 | 0.00 | 0.00 |
| lp.authority | 21227 | 1.00 | 1.50 | 1.00 |
| mv.cleanup | 20989 | 0.00 | 0.00 | 0.00 |
| mv.prepare | 19100 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 18883 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 15208 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 13586 | 0.00 | 0.00 | 0.00 |
| mv.promote | 8728 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 8296 | 0.00 | 0.00 | 0.00 |
| mv.certification | 7708 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 4442 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 3182 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 3034 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2093 | 0.00 | 0.00 | 0.00 |
| mv.admission | 1920 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 1799 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 1452 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 1039 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 434 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 427 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 292658759 | | | |

### mvcc.offset.zero tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 23594 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 2703 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 2408 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2224 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 31027 | | | |

### mvcc.offset.zero tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 420856 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 17871 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 13285 | 0.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 12035 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 464114 | | | |

### mvcc.table.redo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.home_images_and_writes | 15776 | 8.00 | 12.00 | 11.00 |
| lp.image_chunk_cleanup | 10060 | 1.00 | 3.00 | 2.00 |
| lp.authority | 4512 | 1.00 | 1.00 | 1.00 |
| mv.prepare | 2663 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2637 | 0.00 | 1.00 | 1.00 |
| mv.validate | 1561 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 1330 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 1223 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1103 | 0.00 | 0.00 | 0.00 |
| mv.certification | 888 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 816 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 789 | 0.00 | 0.00 | 0.00 |
| mv.cleanup | 682 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 523 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 357 | 0.00 | 0.00 | 0.00 |
| mv.admission | 267 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 214 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 192 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 183 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 70 | 0.00 | 0.00 | 0.00 |
| mv.admission_prepare | 69 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 48 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 46639 | | | |

### mvcc.table.redo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 0.85, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.image_chunk_cleanup | 44078 | 0.86 | 2.73 | 1.86 |
| mv.home_images_and_writes | 28696 | 8.00 | 11.70 | 10.70 |
| mv.prepare | 11927 | 0.00 | 0.00 | 0.00 |
| mv.certification | 9954 | 0.00 | 0.00 | 0.00 |
| lp.authority | 7168 | 1.00 | 1.00 | 1.00 |
| mv.cleanup | 7025 | 0.07 | 0.13 | 0.07 |
| lp.image_log_retire | 3919 | 0.00 | 0.85 | 0.85 |
| mv.validate | 2608 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 2507 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 2256 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 2070 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 1858 | 0.06 | 0.12 | 0.06 |
| mv.promote | 1815 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 1248 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 599 | 0.00 | 0.00 | 0.00 |
| mv.admission | 591 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 575 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 385 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 312 | 0.00 | 0.00 | 0.00 |
| mv.admission_prepare | 119 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 110 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 78 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 131132 | | | |

### mvcc.table.redo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 21633 | 9.00 | 13.00 | 12.00 |
| lp.image_chunk_cleanup | 3594 | 1.00 | 2.00 | 2.00 |
| tm.epilogue | 2579 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2126 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 30011 | | | |

### mvcc.table.redo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 347384 | 9.00 | 13.00 | 12.00 |
| lp.image_chunk_cleanup | 160893 | 1.00 | 2.00 | 2.00 |
| tm.epilogue | 18170 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 9831 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 543159 | | | |

### mvcc.table.undo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.home_images_and_writes | 17867 | 9.00 | 14.00 | 12.00 |
| mv.cleanup | 4482 | 0.00 | 0.00 | 0.00 |
| lp.authority | 4403 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2866 | 0.00 | 1.00 | 1.00 |
| mv.prepare | 2778 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2743 | 0.00 | 1.00 | 1.00 |
| mv.validate | 1543 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 1375 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 1324 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1166 | 0.00 | 0.00 | 0.00 |
| mv.certification | 898 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 726 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 720 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 366 | 0.00 | 0.00 | 0.00 |
| mv.admission | 254 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 242 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 215 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 204 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 183 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 74 | 0.00 | 0.00 | 0.00 |
| mv.admission_prepare | 69 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 52 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 45295 | | | |

### mvcc.table.undo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.home_images_and_writes | 22168 | 9.00 | 14.00 | 12.00 |
| mv.cleanup | 9581 | 0.00 | 0.00 | 0.00 |
| mv.prepare | 6170 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5502 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 3295 | 0.00 | 1.00 | 1.00 |
| mv.certification | 3181 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2999 | 0.00 | 1.00 | 1.00 |
| mv.validate | 2117 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 2056 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 1748 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 1720 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1286 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 842 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 536 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 520 | 0.00 | 0.00 | 0.00 |
| mv.admission | 462 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 416 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 313 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 215 | 0.00 | 0.00 | 0.00 |
| mv.admission_prepare | 90 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 89 | 0.00 | 0.00 | 0.00 |
| mv.publish_records | 51 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 65661 | | | |

### mvcc.table.undo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 22099 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 2653 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 2234 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2051 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 29137 | | | |

### mvcc.table.undo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 372434 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 18028 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 9617 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 9439 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 410307 | | | |

### mvcc.table.zero object K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.publish_records | 7666 | 4.00 | 6.00 | 3.00 |
| lp.authority | 4183 | 1.00 | 1.50 | 1.00 |
| mv.cleanup | 2893 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 2553 | 0.00 | 0.00 | 0.00 |
| mv.prepare | 1951 | 0.00 | 0.00 | 0.00 |
| mv.validate | 1310 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 1131 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1005 | 0.00 | 0.00 | 0.00 |
| mv.certification | 773 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 732 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 706 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 322 | 0.00 | 0.00 | 0.00 |
| mv.admission | 238 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 235 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 218 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 202 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 176 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 168 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 101 | 0.00 | 0.00 | 0.00 |
| mv.admission_prepare | 75 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 66 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 65 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 27578 | | | |

### mvcc.table.zero object K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| mv.publish_records | 11022 | 4.00 | 6.00 | 3.00 |
| mv.cleanup | 6465 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5563 | 1.00 | 1.50 | 1.00 |
| mv.prepare | 4956 | 0.00 | 0.00 | 0.00 |
| mv.force_install | 3620 | 0.00 | 0.00 | 0.00 |
| mv.certification | 3192 | 0.00 | 0.00 | 0.00 |
| mv.validate | 1911 | 0.00 | 0.00 | 0.00 |
| mv.publication_ids | 1796 | 0.00 | 0.00 | 0.00 |
| mv.stage_values | 1639 | 0.00 | 0.00 | 0.00 |
| mv.promote | 1156 | 0.00 | 0.00 | 0.00 |
| mv.epilogue | 880 | 0.00 | 0.00 | 0.00 |
| mv.record_stamp | 545 | 0.00 | 0.00 | 0.00 |
| mv.before_lp | 450 | 0.00 | 0.00 | 0.00 |
| mv.admission | 436 | 0.00 | 0.00 | 0.00 |
| mv.gc_observe | 349 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 296 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 263 | 0.00 | 0.00 | 0.00 |
| mv.install_abortable | 201 | 0.00 | 0.00 | 0.00 |
| mv.home_images_and_writes | 100 | 0.00 | 0.00 | 0.00 |
| mv.admission_prepare | 80 | 0.00 | 0.00 | 0.00 |
| mv.commit_point_rest | 75 | 0.00 | 0.00 | 0.00 |
| mv.publish_homes | 73 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 45964 | | | |

### mvcc.table.zero tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 22273 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 2539 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 2396 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2130 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 29441 | | | |

### mvcc.table.zero tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| lp.authority | 395105 | 10.00 | 14.00 | 13.00 |
| tm.epilogue | 17635 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 9856 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 9454 | 0.00 | 1.00 | 1.00 |
| (whole commit, timed outside) | 434034 | | | |

### sv.offset.redo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.admission | 34912 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 15624 | 8.00 | 12.00 | 11.00 |
| sv.gc_observe | 11982 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5034 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 3043 | 0.00 | 1.00 | 1.00 |
| redo.install_object_homes | 2893 | 1.00 | 2.00 | 1.00 |
| lp.image_log_retire | 2603 | 0.00 | 1.00 | 1.00 |
| sv.complete | 2221 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 2116 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1428 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1313 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1216 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 766 | 0.00 | 0.00 | 0.00 |
| sv.validate | 647 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 507 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 336 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 323 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 257 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 192 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 176 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 159 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 132 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 112 | 0.00 | 0.00 | 0.00 |
| redo.service_home_installs | 108 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 100 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 82 | 0.00 | 0.00 | 0.00 |
| redo.install_tmemory_homes | 66 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 62 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 62 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 88929 | | | |

### sv.offset.redo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.admission | 2214690 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 166708 | 8.00 | 12.00 | 11.00 |
| sv.gc_observe | 50609 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 21426 | 0.00 | 0.00 | 0.00 |
| lp.authority | 19445 | 1.00 | 1.00 | 1.00 |
| redo.install_object_homes | 12911 | 1.00 | 2.00 | 1.00 |
| lp.image_chunk_cleanup | 12091 | 0.00 | 1.00 | 1.00 |
| sv.epilogue | 11682 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 10704 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 10685 | 0.00 | 1.00 | 1.00 |
| sv.complete | 10044 | 0.00 | 0.00 | 0.00 |
| sv.permits | 8207 | 0.00 | 0.00 | 0.00 |
| sv.promote | 5331 | 0.00 | 0.00 | 0.00 |
| sv.validate | 3175 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 2723 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 1703 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 1550 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 1249 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 1085 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 856 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 734 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 708 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 505 | 0.00 | 0.00 | 0.00 |
| redo.service_home_installs | 498 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 491 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 402 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 383 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 307 | 0.00 | 0.00 | 0.00 |
| redo.install_tmemory_homes | 302 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 2572006 | | | |

### sv.offset.redo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 14257 | 8.00 | 12.00 | 11.00 |
| lp.authority | 4149 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2563 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2322 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 1893 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1412 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1214 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 870 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 218 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 59 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 29050 | | | |

### sv.offset.redo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 167249 | 8.00 | 12.00 | 11.00 |
| lp.authority | 89955 | 1.00 | 1.00 | 1.00 |
| lp.image_log_retire | 33074 | 0.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 24562 | 0.00 | 1.00 | 1.00 |
| tm.publication_ids | 12012 | 0.00 | 0.00 | 0.00 |
| tm.epilogue | 3385 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2214 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 1658 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 420 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 108 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 334932 | | | |

### sv.offset.undo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.admission | 34585 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 16186 | 8.00 | 12.00 | 11.00 |
| sv.gc_observe | 11884 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5077 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2816 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2650 | 0.00 | 1.00 | 1.00 |
| sv.complete | 2286 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 2146 | 0.00 | 0.00 | 0.00 |
| undo.write_homes | 1969 | 1.00 | 2.00 | 1.00 |
| sv.permits | 1463 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1282 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1161 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 787 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 752 | 0.00 | 0.00 | 0.00 |
| sv.validate | 660 | 0.00 | 0.00 | 0.00 |
| undo.register_pre_images | 444 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 312 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 300 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 255 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 206 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 155 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 149 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 92 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 91 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 87 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 79 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 59 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 59 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 88482 | | | |

### sv.offset.undo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.admission | 2386820 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 176217 | 8.00 | 12.00 | 11.00 |
| sv.gc_observe | 50226 | 0.00 | 0.00 | 0.00 |
| lp.authority | 19879 | 1.00 | 1.00 | 1.00 |
| sv.publication_ids | 13852 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 12229 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 11419 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 10602 | 0.00 | 1.00 | 1.00 |
| sv.complete | 10351 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 10210 | 0.00 | 0.00 | 0.00 |
| sv.permits | 8583 | 0.00 | 0.00 | 0.00 |
| undo.write_homes | 8581 | 1.00 | 2.00 | 1.00 |
| sv.promote | 5370 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 3416 | 0.00 | 0.00 | 0.00 |
| sv.validate | 3218 | 0.00 | 0.00 | 0.00 |
| undo.register_pre_images | 2432 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 1853 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 1399 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 1203 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 1148 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 794 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 707 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 533 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 396 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 392 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 387 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 334 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 297 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 2745451 | | | |

### sv.offset.undo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 14629 | 8.00 | 12.00 | 11.00 |
| lp.authority | 4292 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2413 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2242 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 1943 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1419 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1282 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 886 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 229 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 79 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 29406 | | | |

### sv.offset.undo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 157654 | 8.00 | 12.00 | 11.00 |
| lp.authority | 83693 | 1.00 | 1.00 | 1.00 |
| lp.image_log_retire | 30420 | 0.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 23434 | 0.00 | 1.00 | 1.00 |
| tm.publication_ids | 11631 | 0.00 | 0.00 | 0.00 |
| tm.epilogue | 3134 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2016 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 1584 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 324 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 130 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 313622 | | | |

### sv.offset.zero object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.publish_records | 4215675 | 7.00 | 11.50 | 10.00 |
| sv.admission | 34854 | 0.00 | 0.00 | 0.00 |
| sv.gc_observe | 18714 | 0.00 | 0.00 | 0.00 |
| lp.authority | 7594 | 1.00 | 1.50 | 1.00 |
| sv.complete | 4614 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 3618 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 3213 | 0.00 | 0.00 | 0.00 |
| sv.permits | 2719 | 0.00 | 0.00 | 0.00 |
| sv.promote | 2437 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1979 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 1767 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 1014 | 0.00 | 0.00 | 0.00 |
| sv.validate | 993 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 681 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 597 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 466 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 351 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 328 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 304 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 256 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 162 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 152 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 137 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 108 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 96 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 90 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 4303837 | | | |

### sv.offset.zero object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.admission | 245052833 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 39466068 | 7.00 | 11.50 | 10.00 |
| sv.permits | 73221 | 0.00 | 0.00 | 0.00 |
| sv.gc_observe | 67015 | 0.00 | 0.00 | 0.00 |
| lp.authority | 23388 | 1.00 | 1.50 | 1.00 |
| sv.stage_objects | 16418 | 0.00 | 0.00 | 0.00 |
| sv.complete | 14480 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 13725 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 12043 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 11608 | 0.00 | 0.00 | 0.00 |
| sv.promote | 7968 | 0.00 | 0.00 | 0.00 |
| sv.validate | 6062 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 3035 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 2928 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 2203 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 1979 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 1749 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 1199 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 1007 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 708 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 490 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 477 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 398 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 385 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 375 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 321 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 284487350 | | | |

### sv.offset.zero tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 14498 | 8.00 | 12.00 | 11.00 |
| lp.authority | 4265 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2346 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2119 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 1904 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1459 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1237 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 909 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 225 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 78 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 29067 | | | |

### sv.offset.zero tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 158663 | 8.00 | 12.00 | 11.00 |
| lp.authority | 84550 | 1.00 | 1.00 | 1.00 |
| lp.image_log_retire | 30697 | 0.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 23560 | 0.00 | 1.00 | 1.00 |
| tm.publication_ids | 11644 | 0.00 | 0.00 | 0.00 |
| tm.epilogue | 3112 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2151 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 1611 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 335 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 133 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 316731 | | | |

### sv.table.redo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.object_images | 15076 | 8.00 | 12.00 | 11.00 |
| sv.gc_observe | 12095 | 0.00 | 0.00 | 0.00 |
| lp.authority | 4449 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 3758 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2542 | 0.00 | 1.00 | 1.00 |
| redo.install_object_homes | 2235 | 1.00 | 2.00 | 1.00 |
| sv.complete | 1969 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 1948 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1419 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1213 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1037 | 0.00 | 0.00 | 0.00 |
| sv.validate | 580 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 425 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 379 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 313 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 289 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 196 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 190 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 150 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 134 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 105 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 95 | 0.00 | 0.00 | 0.00 |
| redo.service_home_installs | 93 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 85 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 71 | 0.00 | 0.00 | 0.00 |
| redo.install_tmemory_homes | 64 | 0.00 | 0.00 | 0.00 |
| sv.admission | 63 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 61 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 60 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 51387 | | | |

### sv.table.redo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 133154 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 18226 | 8.00 | 12.00 | 11.00 |
| sv.stage_objects | 5770 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5179 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 3452 | 0.00 | 1.00 | 1.00 |
| redo.install_object_homes | 3165 | 1.00 | 2.00 | 1.00 |
| lp.image_log_retire | 2977 | 0.00 | 1.00 | 1.00 |
| sv.complete | 2506 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1816 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1745 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1285 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 712 | 0.00 | 0.00 | 0.00 |
| sv.validate | 639 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 530 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 391 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 349 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 346 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 278 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 190 | 0.00 | 0.00 | 0.00 |
| redo.service_home_installs | 179 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 154 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 120 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 99 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 90 | 0.00 | 0.00 | 0.00 |
| redo.install_tmemory_homes | 78 | 0.00 | 0.00 | 0.00 |
| sv.admission | 75 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 72 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 68 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 67 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 184391 | | | |

### sv.table.redo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 13875 | 8.00 | 12.00 | 11.00 |
| lp.authority | 3851 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2514 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2133 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 1829 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1435 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1206 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 850 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 230 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 59 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 28022 | | | |

### sv.table.redo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 24676 | 8.00 | 12.00 | 11.00 |
| lp.authority | 7016 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 4956 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 4134 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 3708 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 2719 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2663 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 1898 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 405 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 96 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 52404 | | | |

### sv.table.undo object K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.object_images | 15453 | 8.00 | 12.00 | 11.00 |
| sv.gc_observe | 11757 | 0.00 | 0.00 | 0.00 |
| lp.authority | 4376 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2812 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2716 | 0.00 | 1.00 | 1.00 |
| sv.complete | 2105 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 1840 | 0.00 | 0.00 | 0.00 |
| undo.write_homes | 1461 | 1.00 | 2.00 | 1.00 |
| sv.permits | 1390 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1185 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1024 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 650 | 0.00 | 0.00 | 0.00 |
| sv.validate | 542 | 0.00 | 0.00 | 0.00 |
| undo.register_pre_images | 379 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 329 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 324 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 305 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 188 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 151 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 115 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 94 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 82 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 75 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 72 | 0.00 | 0.00 | 0.00 |
| sv.admission | 69 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 63 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 63 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 61 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 50125 | | | |

### sv.table.undo object K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 118576 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 17938 | 8.00 | 12.00 | 11.00 |
| sv.stage_objects | 5301 | 0.00 | 0.00 | 0.00 |
| lp.authority | 5175 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 3114 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2843 | 0.00 | 1.00 | 1.00 |
| sv.complete | 2667 | 0.00 | 0.00 | 0.00 |
| undo.write_homes | 2268 | 1.00 | 2.00 | 1.00 |
| sv.publication_ids | 1768 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1764 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1353 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 918 | 0.00 | 0.00 | 0.00 |
| undo.register_pre_images | 668 | 0.00 | 0.00 | 0.00 |
| sv.validate | 627 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 549 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 403 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 359 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 284 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 182 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 132 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 108 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 92 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 86 | 0.00 | 0.00 | 0.00 |
| sv.admission | 80 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 75 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 75 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 69 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 62 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 168513 | | | |

### sv.table.undo tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 13733 | 8.00 | 12.00 | 11.00 |
| lp.authority | 3908 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2262 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2037 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 1906 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1363 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1224 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 879 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 217 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 72 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 27712 | | | |

### sv.table.undo tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 25615 | 8.00 | 12.00 | 11.00 |
| lp.authority | 7534 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 4588 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 4099 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 4025 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 2895 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2704 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 1959 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 393 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 132 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 54097 | | | |

### sv.table.zero object K=1 workers=1

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 11810 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 7249 | 4.00 | 6.00 | 3.00 |
| lp.authority | 4142 | 1.00 | 1.50 | 1.00 |
| sv.complete | 1818 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 1758 | 0.00 | 0.00 | 0.00 |
| sv.stage_objects | 1621 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1304 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1121 | 0.00 | 0.00 | 0.00 |
| sv.promote | 883 | 0.00 | 0.00 | 0.00 |
| sv.validate | 576 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 318 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 289 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 263 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 244 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 212 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 186 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 141 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 125 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 81 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 78 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 70 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 68 | 0.00 | 0.00 | 0.00 |
| sv.admission | 66 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 60 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 58 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 55 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 35135 | | | |

### sv.table.zero object K=1 workers=8

Events per commit: stream.held 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| sv.gc_observe | 151283 | 0.00 | 0.00 | 0.00 |
| sv.publish_records | 9343 | 4.00 | 6.00 | 3.00 |
| sv.stage_objects | 5756 | 0.00 | 0.00 | 0.00 |
| sv.object_install | 5528 | 0.00 | 0.00 | 0.00 |
| lp.authority | 4984 | 1.00 | 1.50 | 1.00 |
| sv.complete | 2364 | 0.00 | 0.00 | 0.00 |
| sv.permits | 1712 | 0.00 | 0.00 | 0.00 |
| sv.publication_ids | 1594 | 0.00 | 0.00 | 0.00 |
| sv.promote | 1191 | 0.00 | 0.00 | 0.00 |
| sv.validate | 666 | 0.00 | 0.00 | 0.00 |
| sv.epilogue | 548 | 0.00 | 0.00 | 0.00 |
| sv.before_lp | 388 | 0.00 | 0.00 | 0.00 |
| sv.rollback_capture | 329 | 0.00 | 0.00 | 0.00 |
| sv.begin_terminal | 323 | 0.00 | 0.00 | 0.00 |
| lp.image_log_retire | 283 | 0.00 | 0.00 | 0.00 |
| lp.image_chunk_cleanup | 248 | 0.00 | 0.00 | 0.00 |
| sv.at_commit_point | 228 | 0.00 | 0.00 | 0.00 |
| sv.tmemory_images_and_homes | 165 | 0.00 | 0.00 | 0.00 |
| sv.finish_after_commit | 90 | 0.00 | 0.00 | 0.00 |
| sv.install_homes_before_lp | 81 | 0.00 | 0.00 | 0.00 |
| sv.commit_point_rest | 79 | 0.00 | 0.00 | 0.00 |
| sv.object_images | 68 | 0.00 | 0.00 | 0.00 |
| sv.apply_records | 66 | 0.00 | 0.00 | 0.00 |
| sv.admission | 64 | 0.00 | 0.00 | 0.00 |
| sv.note_home_updated | 63 | 0.00 | 0.00 | 0.00 |
| sv.finalize_homes | 62 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 188862 | | | |

### sv.table.zero tmemory K=1 workers=1

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 13744 | 8.00 | 12.00 | 11.00 |
| lp.authority | 3852 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 2272 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 2107 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 1973 | 0.00 | 0.00 | 0.00 |
| tm.staged | 1354 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 1236 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 864 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 218 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 73 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 27728 | | | |

### sv.table.zero tmemory K=1 workers=8

Events per commit: alloc.data_chunk 1.00, alloc.log_block 1.00, retire.image_chunk 1.00, retire.image_log_block 1.00, stream.fresh 1.00

| step | ns | writes | flush lines | fences |
|---|---|---|---|---|
| tm.log_images | 25462 | 8.00 | 12.00 | 11.00 |
| lp.authority | 7252 | 1.00 | 1.00 | 1.00 |
| lp.image_chunk_cleanup | 4489 | 0.00 | 1.00 | 1.00 |
| lp.image_log_retire | 4159 | 0.00 | 1.00 | 1.00 |
| tm.epilogue | 3956 | 0.00 | 0.00 | 0.00 |
| tm.publication_ids | 2914 | 0.00 | 0.00 | 0.00 |
| tm.staged | 2625 | 0.00 | 0.00 | 0.00 |
| tm.write_homes | 1901 | 1.00 | 1.00 | 1.00 |
| tm.remove_staged | 403 | 0.00 | 0.00 | 0.00 |
| tm.commit_point_rest | 139 | 0.00 | 0.00 | 0.00 |
| (whole commit, timed outside) | 53428 | | | |

