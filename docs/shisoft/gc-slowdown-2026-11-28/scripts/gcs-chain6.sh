#!/bin/bash
# gcs-chain6.sh: after chain5, the 18 lib suites, then the real-PMEM rows (Zero/Undo/Redo).
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
while pgrep -f gcs-chain5.sh >/dev/null; do sleep 10; done
bash $R/gcs-suite.sh none mvcc offset offset+mvcc undo redo offset+undo+mvcc offset+redo+mvcc gcmoving gcmoving+redo+mvcc \
  parallel+undo+mvcc parallel+mvcc nowait-abort+mvcc strict-2pl wound-wait+mvcc wait-die optimistic-validation+offset+undo \
  timestamp-ordering+mvcc+offset+redo
echo "suites done"
bash $R/gcs-pmem.sh
echo "pmem done"
rm -rf $R/t-suite $R/suite
