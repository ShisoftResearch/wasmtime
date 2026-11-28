#!/bin/bash
# rd-libsuite.sh <tip-tree> <lane> <rows...>: debug lib suites on NUMA node 1 (no timing):
# base (783d4572e9) --list and --list --ignored, then the tip tree's full run. Summary in evidence/suite/summary.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; E=$R/evidence/suite; mkdir -p $E
tip=$1; lane=$2; shift 2
export CARGO_INCREMENTAL=0
N="bash /mnt/nvme-scratch/shisoft/build-guard.sh numactl --cpunodebind=1 --membind=1 nice -n 10"
for row in "$@"; do
  feats=""
  for p in $(echo $row | tr + " "); do case $p in
    mvcc) feats="$feats,transaction-mvcc";; undo) feats="$feats,transaction-logging-undo";;
    redo) feats="$feats,transaction-logging-redo";; offset) feats="$feats,transaction-address-offset";;
    gcmoving) feats="$feats,transaction-gc-offset-moving";; parallel) feats="$feats,transaction-gc-parallel";;
    nowait-abort) feats="$feats,transaction-cc-nowait-abort";; wound-wait) feats="$feats,transaction-cc-wound-wait";;
    timestamp-ordering) feats="$feats,transaction-cc-timestamp-ordering";; esac; done
  feats=${feats#,}; nd=""; case $row in *nowait-abort*|*wound-wait*|*timestamp-ordering*) nd=--no-default-features; feats="anyhow,async,backtrace,cache,gc,gc-copying,gc-drc,gc-null,wat,profiling,parallel-compilation,cranelift,pooling-allocator,demangle,addr2line,coredump,debug-builtins,runtime,component-model,component-model-async,threads,stack-switching,std,debug,compile-time-builtins,wit-parser,transaction-gc-retained,$feats";; esac
  T=$R/t-$row; mkdir -p $R/tmp/s-$row; export TMPDIR=$R/tmp/s-$row
  (cd $R/base && $N cargo test -p wasmtime --lib -j 24 $nd --features $feats --target-dir $T -- --list > $E/base-$row.list 2> $E/base-$row.list.err)
  (cd $R/base && $N cargo test -p wasmtime --lib -j 24 $nd --features $feats --target-dir $T -- --list --ignored 2>/dev/null | grep -c ": test$" > $E/base-$row.ignored)
  (cd $R/$tip && $N cargo test -p wasmtime --lib -j 24 $nd --features $feats --target-dir $T -- --list > $E/$tip-$row.list 2>/dev/null)
  start=$(date +%s)
  (cd $R/$tip && $N cargo test -p wasmtime --lib -j 24 $nd --features $feats --target-dir $T -- --test-threads 24 > $E/$tip-$row.log 2>&1)
  echo "suite $tip $row rc=$? base_tests=$(grep -c ": test$" $E/base-$row.list) base_ignored=$(cat $E/base-$row.ignored) tip_tests=$(grep -c ": test$" $E/$tip-$row.list) $(grep -E "^test result" $E/$tip-$row.log | tail -1) secs=$(( $(date +%s) - start ))" >> $E/summary
  diff <(grep ": test$" $E/base-$row.list | sort) <(grep ": test$" $E/$tip-$row.list | sort) | grep "^[<>]" | sed "s/^/  LISTDIFF $row /" >> $E/summary
  grep -E "^    [a-z_0-9:]+$" $E/$tip-$row.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
  grep -c "^warning" $E/$tip-$row.log | sed "s/^/  warnings-tip $row /" >> $E/summary
  rm -rf $R/tmp/s-$row $T
done
echo "lane $lane done $(date +%T)" >> $E/summary
