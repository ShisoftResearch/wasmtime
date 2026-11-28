#!/bin/bash
# lf-pmem.sh <tag>: the final matrix's real-fsdax PMEM rows (fm27-selene.sh pmem-zero/undo/redo) with the release
# binaries bin/<tag>-sv.table.<scheme>; PMEM dir own subdir, removed after. Run under timing-guard (node 0 device).
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; E=$R/evidence; TAG=$1
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/logging-fairness-20261128-pmem; rm -rf $P; mkdir -p $P
export WASMTIME_TX_PMEM_TEST_DIR=$P WASMTIME_TEST_REAL_PMEM=1 WASMTIME_TEST_DAX_PMEM_DIR=$P WASMTIME_DAX_STRESS_BYTES=67108864
cd $R/final
for s in zero undo redo; do
  $R/bin/$TAG-sv.table.$s --ignored optane_home dax_pmem_fsdax --skip optane_home_recovery_child > $E/pmem-$TAG-$s.log 2>&1
  echo "pmem-$s rc=$? $(grep -E '^test result' $E/pmem-$TAG-$s.log | tail -1) skips=$(grep -ci skipping $E/pmem-$TAG-$s.log)" >> $E/pmem-summary
done
rm -rf $P
