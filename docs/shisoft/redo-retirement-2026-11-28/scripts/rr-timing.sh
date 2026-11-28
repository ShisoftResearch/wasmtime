#!/bin/bash
# rr-timing.sh <batch>: one guarded timing batch (timing-guard3, the whole machine idle, runs on node 0), < 30 min.
#   f2      matrix harness F2 repro: c1 and c2, MVCC table and offset Redo, 4 and 16 workers, 5 reps (order alternates)
#   prof    wait-timer + probe profiles at 16 workers (and 4 for Redo): main, c1, c2
#   sweep <r1> <r2>  sweep reps r1..r2 of the 6 MVCC cells, TAGS main c1 c2
#   ab <rounds> <round0>   the 14-case Zero A/B: main, c2, aamain (A/A)
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128; cd $R
G="bash /mnt/nvme-scratch/shisoft/timing-guard3.sh redo-retire"
C="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
case $1 in
  f2) $G bash -c 'for rep in 0 1 2 3 4; do for w in 4 16; do
        if [ $(( (rep + w) % 2 )) = 0 ]; then o="c1 c2"; else o="c2 c1"; fi
        for t in $o; do bash rr-mx.sh run $t $w $rep; done; done; done' ;;
  prof) $G bash -c 'for t in main c1 c2; do
        bash rr-runs.sh profile $t 16 mvcc.table.redo mvcc.offset.redo mvcc.table.undo mvcc.offset.undo
        bash rr-runs.sh profile $t 4 mvcc.table.redo mvcc.offset.redo; done' ;;
  sweep) $G bash -c "for r in \$(seq $2 $3); do TAGS='main c1 c2' bash rr-runs.sh sweep \$r $C; done" ;;
  ab) $G bash -c "ABDIR=ab ROUND0=$3 bash rr-ab.sh run $2 main c2 aamain" ;;
esac
echo "timing $* done $(date +%T)" >> evidence/runs.index
