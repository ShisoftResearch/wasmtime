#!/bin/bash
# os-sweep-all.sh <tagA> <tagB> <reps>: one timing-guard batch per rep (60 runs, ~10 min each).
cd /mnt/nvme-scratch/shisoft/obj-scaling-20261128
for r in $(seq 1 $3); do
  bash /mnt/nvme-scratch/shisoft/timing-guard.sh obj-scaling bash os-runs.sh sweep $r $1 $2 sv.table.zero sv.table.undo sv.table.redo mvcc.table.zero mvcc.table.undo mvcc.table.redo
done
echo "sweep-all done $(date +%T)" >> evidence/runs.index
