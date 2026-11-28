#!/bin/bash
# rd-final1.sh: final evidence for the branch (crates tree = c1 = e56f80192d). Timing (timing-guard2, batches
# < 30 min): sustained harness runs mxc1 vs mxmain (4, 16 workers), 5 sweep reps r2..r6 base vs c1, the Zero A/B
# (two halves). Node 1 (build-guard): mxc1 harness build first; the remaining debug lib rows on c1 in two lanes;
# then PMEM rows (c1) after the timing.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R
G="bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain"
C="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
echo 2e632039ac > mxc1/MATRIX_REVISION
bash /mnt/nvme-scratch/shisoft/build-guard.sh python3 mxc1/scripts/transaction-matrix-bench.py build --builds mvcc-table-redo-lockbased,mvcc-offset-redo-lockbased \
  --tree $R/mxc1 --target-dir $R/target-mx --bin-dir $R/bin-mxc1 --jobs 24 > tmp/mx-build-mxc1.log 2>&1
echo "mx build mxc1 rc=$?" >> evidence/mx/summary; rm -rf $R/target-mx
( $G bash -c "for w in 4 16; do bash rd-mx.sh run mxc1 \$w 0; bash rd-mx.sh run mxmain \$w 6; bash rd-mx.sh run mxmain \$w 7; bash rd-mx.sh run mxc1 \$w 1; done"
  for r in 2 3 4 5 6; do $G bash rd-runs.sh sweep $r base c1 $C; done
  for half in 0 3; do ABDIR=ab ROUND0=$half $G bash rd-ab.sh run 3 base c1; done
  echo "timing done $(date +%T)" >> evidence/runs.index ) > tmp/timing-final1.out 2>&1 &
( bash rd-libsuite.sh c1 8 gcmoving+redo+mvcc parallel+undo+mvcc parallel+mvcc redo > tmp/lane8.out 2>&1 &
  p8=$!
  bash rd-libsuite.sh c1 9 timestamp-ordering+mvcc+offset+redo undo redo+mvcc undo+mvcc > tmp/lane9.out 2>&1 &
  p9=$!
  wait $p8 $p9
  sed -i 's#cd \$R/c2#cd \$R/c1#' rd-pmem.sh
  bash rd-pmem.sh build
  until grep -q "timing done" evidence/runs.index; do sleep 60; done
  bash rd-pmem.sh run
  echo "final1 suites done $(date +%T)" >> evidence/suite/summary ) > tmp/suites-final1.out 2>&1 &
wait
