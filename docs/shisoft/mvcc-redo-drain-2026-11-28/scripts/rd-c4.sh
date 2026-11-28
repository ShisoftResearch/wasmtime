#!/bin/bash
# rd-c4.sh: c4 Redo cell builds and the mxc4 harness build, then one guarded batch: c4 wait profiles (16 and 8
# workers, Redo) and the sustained harness runs (4 and 16 workers, mxc4 vs mxmain, alternating), then the other cells.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R
bash rd-build.sh c4 c4 mvcc.table.redo mvcc.offset.redo
echo be557422ff > mxc4/MATRIX_REVISION
bash /mnt/nvme-scratch/shisoft/build-guard.sh python3 mxc4/scripts/transaction-matrix-bench.py build --builds mvcc-table-redo-lockbased,mvcc-offset-redo-lockbased \
  --tree $R/mxc4 --target-dir $R/target-mx --bin-dir $R/bin-mxc4 --jobs 24 > tmp/mx-build-mxc4.log 2>&1
echo "mx build mxc4 rc=$?" >> evidence/mx/summary; rm -rf $R/target-mx
bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain bash -c "
  bash rd-runs.sh profile c4 16 mvcc.table.redo mvcc.offset.redo; bash rd-runs.sh profile c4 8 mvcc.table.redo mvcc.offset.redo
  for w in 4 16; do bash rd-mx.sh run mxc4 \$w 0; bash rd-mx.sh run mxmain \$w 4; bash rd-mx.sh run mxmain \$w 5; bash rd-mx.sh run mxc4 \$w 1; done"
echo "c4 batch done $(date +%T)" >> evidence/runs.index
bash rd-build.sh c4 c4 mvcc.table.zero mvcc.table.undo mvcc.offset.zero mvcc.offset.undo
