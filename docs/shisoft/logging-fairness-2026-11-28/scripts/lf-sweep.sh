#!/bin/bash
# lf-sweep.sh <label> <rep> <tags> <cells>: one rep of the object-commit worker sweep (1, 8, 16 workers, K=1,
# 2000 commits + 200 warmup, probe off) for every tag x cell, order rotated by rep. Binaries bin/<tag>-<cell>.
# Logs evidence/sweep-<label>/W-<tag>-<cell>-w<W>-r<rep>.log, index evidence/sweep-<label>.index. Run under timing-guard.
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; E=$R/evidence; L=$1; r=$2; TAGS=($3); CELLS=($4)
O=$E/sweep-$L; mkdir -p $O; P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/logging-fairness-20261128-sweep
jobs=(); for t in ${TAGS[@]}; do for c in ${CELLS[@]}; do for w in 1 8 16; do jobs+=("$t $c $w"); done; done; done
n=${#jobs[@]}
for i in $(seq 0 $((n-1))); do set -- ${jobs[$(( (i + r * 7) % n ))]}; t=$1; c=$2; w=$3
  rm -rf $P; mkdir -p $P; out=$O/W-$t-$c-w$w-r$r.log
  WASMTIME_TX_PMEM_TEST_DIR=$P WASMTIME_TX_COST_OBJECTS=1 WASMTIME_TX_COST_LOG_BLOCKS=32768 WASMTIME_TX_PROFILE_WORKERS=$w   WASMTIME_TX_PROFILE_COMMITS=2000 WASMTIME_TX_COST_WARMUP=200 timeout 900 numactl --cpunodebind=0 --membind=0     $R/bin/$t-$c logging_cost_object_commit_profile --ignored --nocapture --test-threads=1 > $out 2>&1
  echo "W-$t-$c-w$w-r$r rc=$? lines=$(grep -c COSTJSON $out)" >> $E/sweep-$L.index
done
rm -rf $P
