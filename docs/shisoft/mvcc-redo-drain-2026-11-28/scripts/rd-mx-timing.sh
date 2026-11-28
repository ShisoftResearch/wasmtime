#!/bin/bash
# rd-mx-timing.sh: after rd-mx.sh build: sustained MVCC Redo object runs (matrix harness), 4 and 16 workers,
# main vs this branch, two reps in alternating order, one guarded batch.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R
until [ "$(grep -c 'mx build' evidence/mx/summary 2>/dev/null)" = 2 ]; do sleep 30; done
bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain bash -c "
  for w in 4 16; do bash rd-mx.sh run mxmain \$w 0; bash rd-mx.sh run mxc2 \$w 0; bash rd-mx.sh run mxc2 \$w 1; bash rd-mx.sh run mxmain \$w 1; done"
echo "mx timing done $(date +%T)" >> evidence/mx/summary
