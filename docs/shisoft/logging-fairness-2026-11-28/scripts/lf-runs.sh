#!/bin/bash
# lf-runs.sh <tag> <phases> [cells...]: logging-fairness measurements, run under timing-guard (node 0).
# phases: any of S (probe on, counts: object/tmemory K=1,4, 1 worker, 300 commits), T (probe off, 2000 commits,
# object+tmemory, 1 and 8 workers, REPS reps, rotated cell order), P (probe on, as T, 3 reps), K (probe off,
# object K=4, 1 worker, REPS reps).
# Binaries bin/<tag>-<cell>; logs evidence/runs-<tag>/<phase>-<cell>-<kind>-k<K>-w<W>-r<R>.log; index evidence/runs-<tag>.index.
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; E=$R/evidence
TAG=$1; PH=$2; shift 2
O=$E/runs-$TAG; mkdir -p $O
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/logging-fairness-20261128-$TAG
REPS=${REPS:-5}
CELLS=${*:-"sv.table.zero sv.table.undo sv.table.redo"}
run() {
  local ph=$1 c=$2 kind=$3 k=$4 w=$5 r=$6 n=$7 pr=$8
  local name=$ph-$c-$kind-k$k-w$w-r$r out=$O/$ph-$c-$kind-k$k-w$w-r$r.log
  rm -rf $P/run; mkdir -p $P/run
  local test env
  if [ $kind = object ]; then
    test=logging_cost_object_commit_profile
    env="WASMTIME_TX_PMEM_TEST_DIR=$P/run WASMTIME_TX_COST_OBJECTS=$k WASMTIME_TX_COST_LOG_BLOCKS=32768"
  else
    test=logging_cost_tmemory_commit_profile
    env="WASMTIME_TRANSACTION_BENCH_PMEM_DIR=$P/run WASMTIME_TX_COST_GRANULES=$k WASMTIME_TRANSACTION_BENCH_PMEM_LOG_BLOCKS=32768"
  fi
  [ $pr = 1 ] && env="$env WASMTIME_TX_COST_PROBE=1"
  local t0=$(date +%s.%N)
  env $env WASMTIME_TX_PROFILE_WORKERS=$w WASMTIME_TX_PROFILE_COMMITS=$n WASMTIME_TX_COST_WARMUP=200 \
    timeout 900 numactl --cpunodebind=0 --membind=0 $R/bin/$TAG-$c $test --ignored --nocapture --test-threads=1 > $out 2>&1
  local rc=$?
  echo "$name rc=$rc lines=$(grep -c 'COSTJSON' $out) secs=$(awk -v a=$t0 -v b=$(date +%s.%N) "BEGIN{printf \"%.1f\", b-a}")" >> $E/runs-$TAG.index
  rm -rf $P/run
}
echo "$(date '+%F %T') $TAG start phases=$PH cells=$CELLS" >> $E/runs.log
case $PH in *S*)
  for c in $CELLS; do
    run S $c object 1 1 1 300 1; run S $c object 4 1 1 300 1
    run S $c tmemory 1 1 1 300 1; run S $c tmemory 4 1 1 300 1
  done;; esac
set -- $CELLS; n=$#; cells=("$@")
case $PH in *T*)
  for r in $(seq 1 $REPS); do
    for i in $(seq 0 $((n-1))); do c=${cells[$(( (i + r) % n ))]}
      for kind in object tmemory; do for w in 1 8; do run T $c $kind 1 $w $r 2000 0; done; done
    done
  done;; esac
case $PH in *K*)
  for r in $(seq 1 $REPS); do
    for i in $(seq 0 $((n-1))); do c=${cells[$(( (i + r) % n ))]}
      run K $c object 4 1 $r 2000 0; run K $c tmemory 4 1 $r 2000 0
    done
  done;; esac
case $PH in *P*)
  for r in 1 2 3; do for c in $CELLS; do for kind in object tmemory; do for w in 1 8; do
    run P $c $kind 1 $w $r 2000 1
  done; done; done; done;; esac
rm -rf $P
echo "$(date '+%F %T') $TAG done" >> $E/runs.log
