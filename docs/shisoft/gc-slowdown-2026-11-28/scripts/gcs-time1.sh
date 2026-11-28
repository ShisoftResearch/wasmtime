#!/bin/bash
# gcs-time1.sh: (inside timing-guard2) bisect probes of every built main-line binary, then the profile of the fixed head.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
D=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/gcs-time1
mkdir -p $D $R/evidence/bisect
for b in $R/bin/gcs-bis-*-sv-table-zero; do
  c=$(basename $b | cut -d- -f3)
  WASMTIME_TX_PMEM_TEST_DIR=$D WASMTIME_TX_PROFILE_COMMITS=1000 numactl --cpunodebind=0 --membind=0 \
    $b gcs_bisect_probe --ignored --nocapture --test-threads=1 > $R/evidence/bisect/$c.txt 2>&1
  echo "rc=$?" >> $R/evidence/bisect/$c.txt
done
for b in head fix; do
  WASMTIME_TX_PMEM_TEST_DIR=$D WASMTIME_TX_COST_PROBE=1 WASMTIME_TX_PROFILE_WAITS=1 WASMTIME_TX_PROFILE_COMMITS=1000 numactl --cpunodebind=0 --membind=0 \
    $R/bin/gcs-$b-sv-table-zero gc_after_commit_profile --ignored --nocapture --test-threads=1 > $R/evidence/prof-$b-sv-table-zero.txt 2>&1
  echo "rc=$?" >> $R/evidence/prof-$b-sv-table-zero.txt
done
rm -rf $D
