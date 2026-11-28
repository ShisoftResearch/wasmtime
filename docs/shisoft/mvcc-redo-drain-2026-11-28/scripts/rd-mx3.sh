#!/bin/bash
# rd-mx3.sh: harness build of mxc3 (this branch at ec4d69ba49 merged with f0ab1d38fb = 237725025e), then sustained
# runs at 4 and 16 workers against mxmain, two reps alternating, one guarded batch.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R; echo 237725025e > mxc3/MATRIX_REVISION
bash /mnt/nvme-scratch/shisoft/build-guard.sh python3 mxc3/scripts/transaction-matrix-bench.py build --builds mvcc-table-redo-lockbased,mvcc-offset-redo-lockbased \
  --tree $R/mxc3 --target-dir $R/target-mx --bin-dir $R/bin-mxc3 --jobs 24 > tmp/mx-build-mxc3.log 2>&1
echo "mx build mxc3 rc=$?" >> evidence/mx/summary; rm -rf $R/target-mx
bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain bash -c "
  for w in 4 16; do bash rd-mx.sh run mxc3 \$w 0; bash rd-mx.sh run mxmain \$w 2; bash rd-mx.sh run mxmain \$w 3; bash rd-mx.sh run mxc3 \$w 1; done"
echo "mx3 timing done $(date +%T)" >> evidence/mx/summary
