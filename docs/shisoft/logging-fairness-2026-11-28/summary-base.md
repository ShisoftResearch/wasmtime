# Logging cost model runs: summary

## Commit latency, probe off (phase T)

| phase | cell | kind | K | workers | reps | median of mean (µs) | mean ± 95% CI | min..max | median p50 | median p99 (worst worker) |
|---|---|---|---|---|---|---|---|---|---|---|
| K | sv.table.redo | object | 4 | 1 | 5 | 79.4 | 81.26 ± 3.95 | 78.5..86.0 | 78.2 | 97.3 |
| K | sv.table.redo | tmemory | 4 | 1 | 5 | 51.2 | 51.18 ± 0.44 | 50.8..51.7 | 50.4 | 66.3 |
| K | sv.table.undo | object | 4 | 1 | 5 | 80.6 | 80.44 ± 1.03 | 79.4..81.3 | 79.2 | 99.0 |
| K | sv.table.undo | tmemory | 4 | 1 | 5 | 51.4 | 51.51 ± 0.86 | 50.8..52.6 | 51.1 | 66.0 |
| K | sv.table.zero | object | 4 | 1 | 5 | 51.1 | 51.37 ± 1.49 | 50.3..53.3 | 49.7 | 66.2 |
| K | sv.table.zero | tmemory | 4 | 1 | 5 | 51.1 | 51.22 ± 0.57 | 50.7..51.9 | 51.0 | 66.3 |
| T | sv.table.redo | object | 1 | 1 | 5 | 51.6 | 62.73 ± 21.15 | 49.2..81.5 | 47.7 | 88.8 |
| T | sv.table.redo | object | 1 | 8 | 5 | 185.0 | 184.22 ± 9.76 | 172.7..194.6 | 189.6 | 248.6 |
| T | sv.table.redo | tmemory | 1 | 1 | 5 | 27.8 | 27.76 ± 0.18 | 27.5..27.9 | 27.3 | 37.8 |
| T | sv.table.redo | tmemory | 1 | 8 | 5 | 54.3 | 54.67 ± 5.05 | 50.5..59.5 | 59.1 | 109.5 |
| T | sv.table.undo | object | 1 | 1 | 5 | 49.7 | 55.77 ± 16.61 | 48.3..79.6 | 47.2 | 86.1 |
| T | sv.table.undo | object | 1 | 8 | 5 | 187.5 | 185.45 ± 6.38 | 176.6..189.7 | 190.5 | 290.1 |
| T | sv.table.undo | tmemory | 1 | 1 | 5 | 27.8 | 27.70 ± 0.47 | 27.1..28.0 | 27.3 | 38.1 |
| T | sv.table.undo | tmemory | 1 | 8 | 5 | 53.3 | 53.51 ± 4.36 | 50.2..59.1 | 60.4 | 109.7 |
| T | sv.table.zero | object | 1 | 1 | 5 | 33.4 | 37.72 ± 12.14 | 33.2..55.2 | 32.4 | 45.9 |
| T | sv.table.zero | object | 1 | 8 | 5 | 193.7 | 193.66 ± 2.38 | 191.7..196.6 | 198.2 | 270.9 |
| T | sv.table.zero | tmemory | 1 | 1 | 5 | 27.1 | 27.43 ± 0.77 | 26.9..28.4 | 26.8 | 33.0 |
| T | sv.table.zero | tmemory | 1 | 8 | 5 | 53.1 | 52.83 ± 0.76 | 52.0..53.4 | 58.3 | 104.1 |

## Persistence operations per commit, 1 worker (phase S, probe on)

| cell | kind | K | writes | write B | atomic | flush ranges | flush lines | fences | events per commit |
|---|---|---|---|---|---|---|---|---|---|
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

