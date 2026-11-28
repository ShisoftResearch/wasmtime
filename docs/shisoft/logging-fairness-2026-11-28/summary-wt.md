# Logging cost model runs: summary

## Commit latency, probe off (phase T)

| phase | cell | kind | K | workers | reps | median of mean (µs) | mean ± 95% CI | min..max | median p50 | median p99 (worst worker) |
|---|---|---|---|---|---|---|---|---|---|---|
| K | sv.table.redo | object | 4 | 1 | 5 | 68.8 | 68.53 ± 1.46 | 67.3..70.2 | 66.0 | 87.5 |
| K | sv.table.redo | tmemory | 4 | 1 | 5 | 40.5 | 45.01 ± 13.43 | 39.5..64.3 | 39.7 | 55.2 |
| K | sv.table.undo | object | 4 | 1 | 5 | 65.7 | 65.76 ± 0.80 | 65.1..66.6 | 63.5 | 84.4 |
| K | sv.table.undo | tmemory | 4 | 1 | 5 | 39.5 | 40.16 ± 1.68 | 38.7..41.9 | 38.5 | 53.5 |
| K | sv.table.zero | object | 4 | 1 | 5 | 50.8 | 52.72 ± 5.16 | 50.1..60.0 | 49.2 | 66.0 |
| K | sv.table.zero | tmemory | 4 | 1 | 5 | 40.3 | 49.76 ± 16.79 | 39.2..64.7 | 39.0 | 55.4 |
| T | sv.table.redo | object | 1 | 1 | 5 | 37.1 | 37.79 ± 2.57 | 36.2..41.4 | 35.0 | 52.5 |
| T | sv.table.redo | object | 1 | 8 | 5 | 187.6 | 186.27 ± 7.90 | 176.0..192.0 | 193.6 | 289.1 |
| T | sv.table.redo | tmemory | 1 | 1 | 5 | 15.7 | 15.68 ± 0.27 | 15.3..15.9 | 15.4 | 22.3 |
| T | sv.table.redo | tmemory | 1 | 8 | 5 | 36.2 | 36.50 ± 2.57 | 33.5..39.1 | 42.3 | 76.4 |
| T | sv.table.undo | object | 1 | 1 | 5 | 36.0 | 37.10 ± 3.09 | 35.1..41.4 | 33.9 | 57.4 |
| T | sv.table.undo | object | 1 | 8 | 5 | 187.2 | 186.36 ± 5.05 | 180.0..190.9 | 188.9 | 260.6 |
| T | sv.table.undo | tmemory | 1 | 1 | 5 | 15.7 | 15.51 ± 0.52 | 14.8..15.8 | 15.3 | 22.3 |
| T | sv.table.undo | tmemory | 1 | 8 | 5 | 36.1 | 37.36 ± 4.25 | 33.7..41.0 | 41.8 | 87.6 |
| T | sv.table.zero | object | 1 | 1 | 5 | 33.5 | 38.58 ± 11.84 | 33.0..55.3 | 32.4 | 45.4 |
| T | sv.table.zero | object | 1 | 8 | 5 | 188.7 | 189.45 ± 4.20 | 185.0..193.4 | 192.7 | 264.5 |
| T | sv.table.zero | tmemory | 1 | 1 | 5 | 15.5 | 15.49 ± 0.12 | 15.4..15.6 | 15.2 | 21.5 |
| T | sv.table.zero | tmemory | 1 | 8 | 5 | 37.4 | 38.32 ± 3.67 | 34.6..42.5 | 49.2 | 89.9 |

## Persistence operations per commit, 1 worker (phase S, probe on)

| cell | kind | K | writes | write B | atomic | flush ranges | flush lines | fences | events per commit |
|---|---|---|---|---|---|---|---|---|---|
| sv.table.redo | object | 1 | 6.00 | 280 | 0.00 | 6.00 | 9.50 | 5.00 | stream.held 1.00 |
| sv.table.redo | object | 4 | 21.00 | 1024 | 0.00 | 21.00 | 34.00 | 17.00 | stream.held 1.00 |
| sv.table.redo | tmemory | 1 | 6.00 | 264 | 0.00 | 6.00 | 8.37 | 5.00 | stream.held 1.00 |
| sv.table.redo | tmemory | 4 | 21.00 | 960 | 0.00 | 21.00 | 29.50 | 17.00 | stream.held 1.00 |
| sv.table.undo | object | 1 | 6.00 | 280 | 0.00 | 6.00 | 9.50 | 5.00 | stream.held 1.00 |
| sv.table.undo | object | 4 | 21.00 | 1024 | 0.00 | 21.00 | 34.00 | 17.00 | stream.held 1.00 |
| sv.table.undo | tmemory | 1 | 6.00 | 264 | 0.00 | 6.00 | 8.37 | 5.00 | stream.held 1.00 |
| sv.table.undo | tmemory | 4 | 21.00 | 960 | 0.00 | 21.00 | 29.50 | 17.00 | stream.held 1.00 |
| sv.table.zero | object | 1 | 5.00 | 208 | 0.00 | 5.00 | 7.50 | 4.00 | stream.held 1.00 |
| sv.table.zero | object | 4 | 17.00 | 736 | 0.00 | 8.00 | 17.00 | 7.00 | stream.held 1.00 |
| sv.table.zero | tmemory | 1 | 6.00 | 264 | 0.00 | 6.00 | 8.37 | 5.00 | stream.held 1.00 |
| sv.table.zero | tmemory | 4 | 21.00 | 960 | 0.00 | 21.00 | 29.50 | 17.00 | stream.held 1.00 |

## Step breakdown, probe on (phase P, median of 3 reps; ns and ops per commit)

