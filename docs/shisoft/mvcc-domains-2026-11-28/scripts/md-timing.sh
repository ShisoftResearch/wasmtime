#!/bin/bash
# md-timing.sh: wait-timer profiles (8, 16 workers) then 5 alternating sweep reps, base vs c1, six MVCC cells;
# each batch under timing-guard (node 0), each well under 30 min.
cd /mnt/nvme-scratch/shisoft/mvcc-domains-20261128
G="bash /mnt/nvme-scratch/shisoft/timing-guard.sh mvcc-domains"
C="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
$G bash -c "bash md-runs.sh profile base 8 $C; bash md-runs.sh profile c1 8 $C; bash md-runs.sh profile base 16 $C; bash md-runs.sh profile c1 16 $C"
for r in 1 2 3 4 5; do $G bash md-runs.sh sweep $r base c1 $C; done
echo "timing done $(date +%T)" >> evidence/runs.index
