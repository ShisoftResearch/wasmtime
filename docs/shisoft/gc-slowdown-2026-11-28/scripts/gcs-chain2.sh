#!/bin/bash
# gcs-chain2.sh: after chain1, build the fixed sv-table-zero binary, run its regression test (node 1), then the timing batch 1.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
while pgrep -f gcs-chain1.sh >/dev/null; do sleep 10; done
bash $R/gcs-b1.sh fix sv table zero
bash /mnt/nvme-scratch/shisoft/build-guard.sh numactl --cpunodebind=1 --membind=1 nice -n 10 \
  $R/bin/gcs-fix-sv-table-zero gc_after_commit_tests --test-threads=1 > $R/evidence/regress-fix-sv-table-zero.txt 2>&1
echo "regress rc=$?"
bash /mnt/nvme-scratch/shisoft/timing-guard2.sh gc-slowdown bash $R/gcs-time1.sh
echo "time1 rc=$?"
