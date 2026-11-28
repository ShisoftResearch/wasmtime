# Logging cost model runs: summary

## Commit latency, probe off (phase T)

| phase | cell | kind | K | workers | reps | median of mean (µs) | mean ± 95% CI | min..max | median p50 | median p99 (worst worker) |
|---|---|---|---|---|---|---|---|---|---|---|
| T | sv.table.redo | object | 1 | 1 | 5 | 36.6 | 40.46 ± 11.50 | 34.9..56.9 | 33.2 | 64.3 |
| T | sv.table.redo | object | 1 | 8 | 5 | 189.0 | 187.37 ± 8.23 | 178.6..194.8 | 201.2 | 308.3 |
| T | sv.table.redo | tmemory | 1 | 1 | 5 | 16.1 | 15.98 ± 0.50 | 15.5..16.5 | 15.8 | 22.5 |
| T | sv.table.redo | tmemory | 1 | 8 | 5 | 36.2 | 35.59 ± 3.92 | 31.9..39.2 | 43.7 | 84.5 |
| T | sv.table.undo | object | 1 | 1 | 5 | 35.9 | 35.65 ± 0.70 | 34.7..36.2 | 33.7 | 51.2 |
| T | sv.table.undo | object | 1 | 8 | 5 | 191.8 | 195.97 ± 11.07 | 189.3..210.6 | 195.4 | 263.5 |
| T | sv.table.undo | tmemory | 1 | 1 | 5 | 16.6 | 16.59 ± 1.04 | 15.8..17.8 | 16.1 | 25.4 |
| T | sv.table.undo | tmemory | 1 | 8 | 5 | 35.9 | 36.09 ± 0.79 | 35.3..36.8 | 42.8 | 79.8 |
| T | sv.table.zero | object | 1 | 1 | 5 | 33.7 | 34.07 ± 1.75 | 32.8..36.3 | 32.0 | 54.1 |
| T | sv.table.zero | object | 1 | 8 | 5 | 188.7 | 189.53 ± 5.55 | 183.9..196.2 | 191.6 | 260.7 |
| T | sv.table.zero | tmemory | 1 | 1 | 5 | 15.8 | 15.81 ± 0.34 | 15.5..16.2 | 15.6 | 22.3 |
| T | sv.table.zero | tmemory | 1 | 8 | 5 | 35.3 | 36.36 ± 3.33 | 34.3..40.9 | 41.7 | 77.9 |

## Persistence operations per commit, 1 worker (phase S, probe on)

| cell | kind | K | writes | write B | atomic | flush ranges | flush lines | fences | events per commit |
|---|---|---|---|---|---|---|---|---|---|

## Step breakdown, probe on (phase P, median of 3 reps; ns and ops per commit)

