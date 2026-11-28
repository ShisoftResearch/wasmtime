#!/bin/bash
# lf-diag16.sh: probe-on + wait-timer runs of MVCC Undo object commits at 16 workers, main vs tip (diagnostic).
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; O=$R/evidence/diag16; mkdir -p $O
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/logging-fairness-20261128-diag
for r in 1 2; do for t in main tip; do
  rm -rf $P; mkdir -p $P
  WASMTIME_TX_PMEM_TEST_DIR=$P WASMTIME_TX_COST_OBJECTS=1 WASMTIME_TX_COST_LOG_BLOCKS=32768 WASMTIME_TX_PROFILE_WORKERS=16   WASMTIME_TX_PROFILE_COMMITS=2000 WASMTIME_TX_COST_WARMUP=200 WASMTIME_TX_COST_PROBE=1 WASMTIME_TX_PROFILE_WAITS=1   timeout 900 numactl --cpunodebind=0 --membind=0 $R/bin/$t-mvcc.table.undo logging_cost_object_commit_profile --ignored --nocapture --test-threads=1 > $O/$t-r$r.log 2>&1
done; done
rm -rf $P
