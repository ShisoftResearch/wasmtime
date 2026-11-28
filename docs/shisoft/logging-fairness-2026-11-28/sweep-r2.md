| cell | workers | tag | reps | median us | min..max | mean +- 95% CI |
|---|---|---|---|---|---|---|
| mvcc.table.redo | 1 | main | 5 | 45.5 | 44.8..74.2 | 52.06 +- 15.60 |
| mvcc.table.redo | 1 | tip | 5 | 47.3 | 46.3..50.7 | 47.63 +- 2.23 |
| mvcc.table.redo | 8 | main | 5 | 86.1 | 84.1..90.6 | 86.42 +- 3.27 |
| mvcc.table.redo | 8 | tip | 5 | 89.2 | 83.6..91.4 | 88.26 +- 3.98 |
| mvcc.table.redo | 16 | main | 5 | 208.3 | 207.6..214.6 | 209.80 +- 3.57 |
| mvcc.table.redo | 16 | tip | 5 | 194.8 | 183.2..218.8 | 199.05 +- 17.74 |
| mvcc.table.undo | 1 | main | 5 | 43.3 | 42.8..43.6 | 43.30 +- 0.36 |
| mvcc.table.undo | 1 | tip | 5 | 29.9 | 29.4..48.3 | 33.91 +- 10.09 |
| mvcc.table.undo | 8 | main | 5 | 66.0 | 64.7..72.3 | 67.72 +- 4.07 |
| mvcc.table.undo | 8 | tip | 5 | 57.0 | 54.6..61.1 | 57.38 +- 3.03 |
| mvcc.table.undo | 16 | main | 5 | 164.0 | 155.6..177.8 | 164.73 +- 10.17 |
| mvcc.table.undo | 16 | tip | 5 | 243.8 | 240.6..251.6 | 245.79 +- 5.72 |
| mvcc.table.zero | 1 | main | 5 | 26.7 | 26.1..28.2 | 26.83 +- 1.02 |
| mvcc.table.zero | 1 | tip | 5 | 26.9 | 26.2..29.3 | 27.23 +- 1.49 |
| mvcc.table.zero | 8 | main | 5 | 47.9 | 46.0..53.2 | 48.85 +- 3.45 |
| mvcc.table.zero | 8 | tip | 5 | 44.9 | 43.7..46.8 | 45.03 +- 1.43 |
| mvcc.table.zero | 16 | main | 5 | 147.2 | 128.8..153.9 | 142.94 +- 12.85 |
| mvcc.table.zero | 16 | tip | 5 | 145.1 | 108.0..156.9 | 139.22 +- 23.18 |
| sv.table.redo | 1 | main | 5 | 37.7 | 37.5..43.0 | 39.41 +- 3.11 |
| sv.table.redo | 1 | tip | 5 | 25.8 | 25.0..28.3 | 26.52 +- 2.04 |
| sv.table.redo | 8 | main | 5 | 48.3 | 47.1..51.0 | 48.73 +- 1.76 |
| sv.table.redo | 8 | tip | 5 | 31.9 | 31.1..33.3 | 32.10 +- 1.14 |
| sv.table.redo | 16 | main | 5 | 65.5 | 61.4..65.9 | 64.15 +- 2.82 |
| sv.table.redo | 16 | tip | 5 | 39.5 | 38.6..41.9 | 39.77 +- 1.57 |
| sv.table.undo | 1 | main | 5 | 37.1 | 36.7..39.5 | 37.78 +- 1.62 |
| sv.table.undo | 1 | tip | 5 | 24.7 | 23.4..36.4 | 27.05 +- 6.74 |
| sv.table.undo | 8 | main | 5 | 47.1 | 46.7..51.0 | 48.25 +- 2.45 |
| sv.table.undo | 8 | tip | 5 | 34.0 | 30.6..34.9 | 33.24 +- 2.34 |
| sv.table.undo | 16 | main | 5 | 61.4 | 58.0..62.2 | 60.52 +- 2.40 |
| sv.table.undo | 16 | tip | 5 | 40.9 | 39.4..42.1 | 40.71 +- 1.25 |
| sv.table.zero | 1 | main | 5 | 22.1 | 21.7..26.0 | 23.17 +- 2.28 |
| sv.table.zero | 1 | tip | 5 | 21.6 | 21.5..24.0 | 22.06 +- 1.35 |
| sv.table.zero | 8 | main | 5 | 28.4 | 27.9..29.0 | 28.40 +- 0.58 |
| sv.table.zero | 8 | tip | 5 | 26.4 | 26.2..28.5 | 27.03 +- 1.35 |
| sv.table.zero | 16 | main | 5 | 40.6 | 39.8..40.8 | 40.45 +- 0.47 |
| sv.table.zero | 16 | tip | 5 | 40.9 | 39.7..41.1 | 40.73 +- 0.71 |

| cell | workers | main | tip | tip vs main |
|---|---|---|---|---|
| mvcc.table.redo | 1 | 45.5 | 47.3 | +4.0% |
| mvcc.table.redo | 8 | 86.1 | 89.2 | +3.6% |
| mvcc.table.redo | 16 | 208.3 | 194.8 | -6.5% |
| mvcc.table.undo | 1 | 43.3 | 29.9 | -30.9% |
| mvcc.table.undo | 8 | 66.0 | 57.0 | -13.6% |
| mvcc.table.undo | 16 | 164.0 | 243.8 | +48.7% |
| mvcc.table.zero | 1 | 26.7 | 26.9 | +0.7% |
| mvcc.table.zero | 8 | 47.9 | 44.9 | -6.2% |
| mvcc.table.zero | 16 | 147.2 | 145.1 | -1.4% |
| sv.table.redo | 1 | 37.7 | 25.8 | -31.6% |
| sv.table.redo | 8 | 48.3 | 31.9 | -34.0% |
| sv.table.redo | 16 | 65.5 | 39.5 | -39.7% |
| sv.table.undo | 1 | 37.1 | 24.7 | -33.3% |
| sv.table.undo | 8 | 47.1 | 34.0 | -27.8% |
| sv.table.undo | 16 | 61.4 | 40.9 | -33.4% |
| sv.table.zero | 1 | 22.1 | 21.6 | -2.5% |
| sv.table.zero | 8 | 28.4 | 26.4 | -7.2% |
| sv.table.zero | 16 | 40.6 | 40.9 | +0.8% |
SWEEPDONE
