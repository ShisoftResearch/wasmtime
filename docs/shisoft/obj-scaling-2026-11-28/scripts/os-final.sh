#!/bin/bash
# os-final.sh: after the fin build, the before/after wait-timer profiles (inst = main line + timers, fin = tip) at
# 8 workers and the tip at 16, then the 5-rep base vs fin sweep, one timing-guard batch each.
cd /mnt/nvme-scratch/shisoft/obj-scaling-20261128
until grep -q "^fin done" <(tail -1 evidence/build-summary); do sleep 20; done
C="sv.table.zero sv.table.undo sv.table.redo mvcc.table.zero mvcc.table.undo mvcc.table.redo"
G=/mnt/nvme-scratch/shisoft/timing-guard.sh
bash $G obj-scaling bash -c "bash os-runs.sh profile inst 8 $C; bash os-runs.sh profile fin 8 $C; bash os-runs.sh profile fin 16 $C"
for r in 1 2 3 4 5; do bash $G obj-scaling bash os-runs.sh sweep $r base fin $C; done
echo "final done $(date +%T)" >> evidence/runs.index
