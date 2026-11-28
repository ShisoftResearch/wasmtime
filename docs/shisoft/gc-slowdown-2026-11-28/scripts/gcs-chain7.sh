#!/bin/bash
# gcs-chain7.sh: chain6 restarted at row mvcc on the 2026-11-28 v2 guards (build-guard2.sh): the remaining 17 lib suites, then the real-PMEM rows.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
rm -f $R/evidence/suite/mvcc.log
bash $R/gcs-suite.sh mvcc offset offset+mvcc undo redo offset+undo+mvcc offset+redo+mvcc gcmoving gcmoving+redo+mvcc \
  parallel+undo+mvcc parallel+mvcc nowait-abort+mvcc strict-2pl wound-wait+mvcc wait-die optimistic-validation+offset+undo \
  timestamp-ordering+mvcc+offset+redo
echo "suites done"
bash $R/gcs-pmem.sh
echo "pmem done"
rm -rf $R/t-suite $R/suite
