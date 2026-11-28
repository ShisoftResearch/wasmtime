#!/bin/bash
# gcs-prof.sh <binary> <out> <test-filter> [env...]: one profile run on Optane, node 0, under the timing guard.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
bin=$1; out=$2; filter=$3; shift 3
D=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/gcs-prof-$$
mkdir -p $D
bash /mnt/nvme-scratch/shisoft/timing-guard3.sh gc-slowdown env WASMTIME_TX_PMEM_TEST_DIR=$D "$@" \
  numactl --cpunodebind=0 --membind=0 $bin $filter --ignored --nocapture --test-threads=1 > $out 2>&1
rc=$?
rm -rf $D
echo "rc=$rc" >> $out
