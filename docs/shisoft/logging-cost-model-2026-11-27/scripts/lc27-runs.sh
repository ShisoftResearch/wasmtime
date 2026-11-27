#!/bin/bash
# lc27-runs.sh: logging cost model measurement campaign (2026-11-27), run detached on Selene.
# Waits until no final-matrix-20261127 process runs and the 1-min load is < 1, then runs, one job at a time,
# NUMA node 0 (cpu+mem), Optane fsdax data under $P (removed at the end):
#   phase S  smoke + counts: every cell, probe on, object K=1 and K=4, tmemory g=1 and g=4, 1 worker, 300 commits
#   phase T  timing, probe off: every cell x {object, tmemory} x {1, 8} workers x REPS reps, 2000 commits (+200 warmup)
#   phase P  breakdown, probe on: every cell x {object, tmemory} x {1, 8} workers x 3 reps
#   phase X  strace -f -c of the 1-worker object commit, sv.table cells
# Each run: evidence/runs/<phase>-<cell>-<kind>-k<K>-w<W>-r<R>.log; one line per run in evidence/runs.index.
# Before each timing rep the load must be < 1 again (waits, logged in evidence/idle.log).
R=/mnt/nvme-scratch/shisoft/logging-cost-20261127; E=$R/evidence; O=$E/runs; mkdir -p $O
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/logging-cost-20261127
REPS=${REPS:-5}
CELLS=${CELLS:-"sv.table.zero sv.table.undo sv.table.redo sv.offset.zero sv.offset.undo sv.offset.redo mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"}
log() { echo "$(date '+%F %T') $*" >> $E/runs.log; }
# Timing lock shared with the lead's runs (2026-11-27): one timing batch on Selene at a time.
L=/mnt/nvme-scratch/shisoft/TIMING.lock
lock() { until ( set -o noclobber; echo logging-cost > $L ) 2>/dev/null; do sleep 15; done; log "lock taken: $1"; }
unlock() { [ "$(cat $L 2>/dev/null)" = logging-cost ] && rm -f $L; log "lock released"; }
trap unlock EXIT
idle() {
  while pgrep -f final-matrix-20261127 > /dev/null || pgrep -f lc27-build.sh > /dev/null || [ $(awk '{print ($1 < 1.0)}' /proc/loadavg) = 0 ]; do
    echo "$(date +%T) waiting: matrix=$(pgrep -f final-matrix-20261127 | wc -l) load=$(cut -d' ' -f1 /proc/loadavg)" >> $E/idle.log
    sleep 60
  done
}
# run <phase> <cell> <kind> <k> <workers> <rep> <commits> <probe 0|1> [wrapper...]
run() {
  local ph=$1 c=$2 kind=$3 k=$4 w=$5 r=$6 n=$7 pr=$8; shift 8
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
    timeout 900 "$@" numactl --cpunodebind=0 --membind=0 $R/bin/lc-$c $test --ignored --nocapture --test-threads=1 > $out 2>&1
  local rc=$?
  echo "$name rc=$rc lines=$(grep -c 'COSTJSON' $out) secs=$(awk -v a=$t0 -v b=$(date +%s.%N) "BEGIN{printf \"%.1f\", b-a}") load=$(cut -d' ' -f1 /proc/loadavg)" >> $E/runs.index
  rm -rf $P/run
}
log "start; waiting for an idle machine"
idle; lock "phase S"; idle; log "idle: phase S"
uptime >> $E/runs.log; numactl -H >> $E/runs.log; cat /proc/cpuinfo | grep -m1 "model name" >> $E/runs.log
for c in $CELLS; do
  run S $c object 1 1 1 300 1; run S $c object 4 1 1 300 1
  run S $c tmemory 1 1 1 300 1; run S $c tmemory 4 1 1 300 1
done
unlock
log "phase T"
for r in $(seq 1 $REPS); do
  idle; lock "phase T rep $r"; idle; echo "$(date +%T) rep $r load $(cut -d' ' -f1-3 /proc/loadavg)" >> $E/idle.log
  # rotate the cell order per rep
  set -- $CELLS; n=$#; cells=("$@"); order=()
  for i in $(seq 0 $((n-1))); do order+=(${cells[$(( (i + r) % n ))]}); done
  for c in "${order[@]}"; do for kind in object tmemory; do for w in 1 8; do
    run T $c $kind 1 $w $r 2000 0
  done; done; done
  unlock
done
log "phase P"
for r in 1 2 3; do idle; lock "phase P rep $r"; idle
  for c in $CELLS; do for kind in object tmemory; do for w in 1 8; do
    run P $c $kind 1 $w $r 2000 1
  done; done; done
  unlock
done
log "phase X"
idle; lock "phase X"; idle
for c in sv.table.zero sv.table.undo sv.table.redo; do
  run X $c object 1 1 1 2000 0 strace -f -c -o $O/X-$c-strace.txt
done
unlock
rm -rf $P
python3 $R/lc27-summarize.py $O $E/summary >> $E/runs.log 2>&1
log "DONE"
