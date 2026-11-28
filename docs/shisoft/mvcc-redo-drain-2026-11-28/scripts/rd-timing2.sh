#!/bin/bash
# rd-timing2.sh (protocol of 2026-11-28: timing-guard2, the whole machine idle): wait-timer profiles at 8 and 16
# workers (base, c1; the instrumentation-only build for MVCC table Zero), then 5 alternating sweep reps, then the
# 14-case Zero A/B in two halves; every batch under ~15 min.
cd /mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128
G="bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain"
C="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
C16="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.undo mvcc.offset.redo"
$G bash -c "bash rd-runs.sh profile base 8 $C; bash rd-runs.sh profile c1 8 $C; bash rd-runs.sh profile c1 16 $C16; bash rd-runs.sh profile base 16 $C16; bash rd-runs.sh profile c1 16 mvcc.offset.zero; bash rd-runs.sh profile inst 16 mvcc.table.zero"
for r in 1 2 3 4 5; do $G bash rd-runs.sh sweep $r base c1 $C; done
for half in 0 3; do ABDIR=ab ROUND0=$half $G bash rd-ab.sh run 3 base c1; done
echo "timing done $(date +%T)" >> evidence/runs.index
