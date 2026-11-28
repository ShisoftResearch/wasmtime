#!/bin/bash
# rd-final.sh (protocol of 2026-11-28): after the c2 cell builds: the c2 A/B harness builds, then the timing
# (timing-guard2, every batch well under 30 min): profiles at 8 and 16 workers (base, c1, c2), 5 alternating
# sweep reps base vs c2, the 14-case Zero A/B in two halves. In parallel (build-guard, node 1): the debug lib
# suites of c2 in two lanes, then the PMEM rows once the timing is done.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R
G="bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain"
until [ "$(grep -c '^c2 done' evidence/build-summary)" = 2 ]; do sleep 20; done
bash rd-ab.sh build c2
C="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
C16="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.undo mvcc.offset.redo"
( $G bash -c "bash rd-runs.sh profile c2 8 $C; bash rd-runs.sh profile c2 16 $C16; bash rd-runs.sh profile c1 16 mvcc.table.redo mvcc.offset.redo; bash rd-runs.sh profile base 16 mvcc.table.redo mvcc.offset.redo"
  for r in 1 2 3 4 5; do $G bash rd-runs.sh sweep $r base c2 $C; done
  for half in 0 3; do ABDIR=ab ROUND0=$half $G bash rd-ab.sh run 3 base c2; done
  echo "timing done $(date +%T)" >> evidence/runs.index ) > tmp/timing3.out 2>&1 &
( bash rd-libsuite.sh c2 6 mvcc offset+mvcc offset+undo+mvcc offset+redo+mvcc gcmoving+redo+mvcc parallel+undo+mvcc parallel+mvcc > tmp/lane6.out 2>&1 &
  p6=$!
  bash rd-libsuite.sh c2 7 nowait-abort+mvcc wound-wait+mvcc timestamp-ordering+mvcc+offset+redo redo undo redo+mvcc undo+mvcc > tmp/lane7.out 2>&1 &
  p7=$!
  wait $p6 $p7
  sed -i 's#cd \$R/c1#cd $R/c2#' rd-pmem.sh
  bash rd-pmem.sh build
  until grep -q "timing done" evidence/runs.index; do sleep 60; done
  bash rd-pmem.sh run
  echo "final suites done $(date +%T)" >> evidence/suite/summary ) > tmp/suites-final.out 2>&1 &
wait
