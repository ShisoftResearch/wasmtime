#!/bin/bash
# gcs-prof-inner.sh <head|fix> <build>: GC-after-commit profile of bin/gcs-<side>-<build> (call inside timing-guard2).
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; D=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/gcs-prof-$1-$2; mkdir -p $D
WASMTIME_TX_PMEM_TEST_DIR=$D WASMTIME_TX_COST_PROBE=1 WASMTIME_TX_PROFILE_WAITS=1 WASMTIME_TX_PROFILE_COMMITS=1000 \
  numactl --cpunodebind=0 --membind=0 $R/bin/gcs-$1-$2 gc_after_commit_profile --ignored --nocapture --test-threads=1 \
  > $R/evidence/prof-$1-$2.txt 2>&1
echo "rc=$?" >> $R/evidence/prof-$1-$2.txt
rm -rf $D
