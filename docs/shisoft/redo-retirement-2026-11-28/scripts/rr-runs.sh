#!/bin/bash
# rr-runs.sh <mode> ...: object-commit scaling runs (table addressing), one at a time on NUMA node 0, data on Optane fsdax.
# Meant to run under timing-guard.sh. Modes:
#   profile <tag> <workers> <cells...>       wait timers + probe, 2000 commits, evidence/runs/P-<tag>-<cell>-w<W>.log
#   sweep <rep> <cells...>                   probe off, workers 1 2 4 8 16, TAGS rotated per rep and point
#   one <tag> <cell> <workers> <name>        a single probe-off run
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128; E=$R/evidence; O=$E/runs; mkdir -p $O
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/rr-runs
COMMITS=${COMMITS:-2000}
WORKERS=${WORKERS:-"1 2 4 8 16"}
run() { # run <tag> <cell> <workers> <name> <extra env...>
  local tag=$1 c=$2 w=$3 name=$4; shift 4
  local out=$O/$name.log
  rm -rf $P/run; mkdir -p $P/run
  local t0=$(date +%s.%N)
  env WASMTIME_TX_PMEM_TEST_DIR=$P/run WASMTIME_TX_COST_OBJECTS=1 WASMTIME_TX_COST_LOG_BLOCKS=32768 \
    WASMTIME_TX_PROFILE_WORKERS=$w WASMTIME_TX_PROFILE_COMMITS=$COMMITS WASMTIME_TX_COST_WARMUP=200 "$@" \
    timeout 900 numactl --cpunodebind=0 --membind=0 $R/bin/$tag-$c logging_cost_object_commit_profile \
    --ignored --nocapture --test-threads=1 > $out 2>&1
  local rc=$?
  echo "$name rc=$rc lines=$(grep -c COSTJSON $out) secs=$(awk -v a=$t0 -v b=$(date +%s.%N) 'BEGIN{printf "%.1f", b-a}') load=$(cut -d' ' -f1 /proc/loadavg) $(date +%T)" >> $E/runs.index
  rm -rf $P/run
}
mode=$1; shift
case $mode in
  profile)
    tag=$1 w=$2; shift 2
    for c in "$@"; do run $tag $c $w P-$tag-$c-w$w WASMTIME_TX_PROFILE_WAITS=1 WASMTIME_TX_COST_PROBE=1; done ;;
  sweep)
    # sweep <rep> <cells...>, TAGS="a b c": every tag that has the cell's binary, order rotated per rep and point.
    rep=$1; shift; i=0; tags=($TAGS); nt=${#tags[@]}
    for c in "$@"; do for w in $WORKERS; do
      i=$((i+1))
      [ $c = mvcc.offset.zero ] && [ $w = 16 ] && continue  # fails on the main line (direct-chain gate, other agent)
      for k in $(seq 0 $((nt-1))); do t=${tags[$(( (k + rep + i) % nt ))]}
        [ -x $R/bin/$t-$c ] && run $t $c $w T-$t-$c-w$w-r$rep
      done
    done; done ;;
  one) run $1 $2 $3 $4 ;;
esac
rmdir $P 2>/dev/null
echo "$mode done $(date +%T)" >> $E/runs.index
