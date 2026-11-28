| cell | workers | tag | reps | median us | min..max | mean +- 95% CI |
|---|---|---|---|---|---|---|
| mvcc.table.redo | 1 | main2 | 5 | 45.4 | 45.0..46.2 | 45.61 +- 0.69 |
| mvcc.table.redo | 1 | tip2 | 5 | 46.2 | 45.5..46.6 | 46.11 +- 0.57 |
| mvcc.table.redo | 8 | main2 | 5 | 82.3 | 75.5..84.4 | 81.09 +- 4.52 |
| mvcc.table.redo | 8 | tip2 | 5 | 80.0 | 79.5..86.7 | 81.66 +- 3.78 |
| mvcc.table.redo | 16 | main2 | 5 | 153.7 | 144.0..156.1 | 152.26 +- 5.86 |
| mvcc.table.redo | 16 | tip2 | 5 | 156.6 | 150.4..158.1 | 155.53 +- 3.88 |
| mvcc.table.undo | 1 | main2 | 5 | 43.6 | 42.9..44.9 | 43.81 +- 1.03 |
| mvcc.table.undo | 1 | tip2 | 5 | 29.5 | 29.0..32.3 | 29.88 +- 1.74 |
| mvcc.table.undo | 8 | main2 | 5 | 59.4 | 58.1..64.0 | 60.45 +- 3.26 |
| mvcc.table.undo | 8 | tip2 | 5 | 47.6 | 44.2..52.9 | 47.60 +- 4.50 |
| mvcc.table.undo | 16 | main2 | 5 | 86.7 | 85.2..92.0 | 87.55 +- 3.33 |
| mvcc.table.undo | 16 | tip2 | 5 | 74.3 | 72.1..79.1 | 74.69 +- 3.52 |
| mvcc.table.zero | 1 | main2 | 5 | 26.1 | 26.0..42.3 | 29.34 +- 8.98 |
| mvcc.table.zero | 1 | tip2 | 5 | 27.1 | 25.7..31.8 | 27.78 +- 3.03 |
| mvcc.table.zero | 8 | main2 | 5 | 38.0 | 37.3..38.1 | 37.87 +- 0.41 |
| mvcc.table.zero | 8 | tip2 | 5 | 38.0 | 37.4..39.8 | 38.16 +- 1.17 |
| mvcc.table.zero | 16 | main2 | 5 | 69.4 | 68.3..71.2 | 69.57 +- 1.31 |
| mvcc.table.zero | 16 | tip2 | 5 | 67.0 | 66.0..68.6 | 67.04 +- 1.29 |

| cell | workers | main | tip | tip vs main |
|---|---|---|---|---|
| mvcc.table.redo | 1 | 45.4 | 46.2 | +1.9% |
| mvcc.table.redo | 8 | 82.3 | 80.0 | -2.8% |
| mvcc.table.redo | 16 | 153.7 | 156.6 | +1.9% |
| mvcc.table.undo | 1 | 43.6 | 29.5 | -32.3% |
| mvcc.table.undo | 8 | 59.4 | 47.6 | -19.8% |
| mvcc.table.undo | 16 | 86.7 | 74.3 | -14.3% |
| mvcc.table.zero | 1 | 26.1 | 27.1 | +3.7% |
| mvcc.table.zero | 8 | 38.0 | 38.0 | +0.0% |
| mvcc.table.zero | 16 | 69.4 | 67.0 | -3.5% |
SWEEPDONE
