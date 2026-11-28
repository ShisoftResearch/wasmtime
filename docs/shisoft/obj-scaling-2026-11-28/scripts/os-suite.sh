#!/bin/bash
# os-suite.sh: functional checks on NUMA node 1 (no timing). (1) full lib suite of the six release
# profile binaries (g4 = tip) and the base binaries` test lists; (2) debug lib suites of the final-matrix
# rows the changes touch, tip run + base --list.
R=/mnt/nvme-scratch/shisoft/obj-scaling-20261128; E=$R/evidence/suite; mkdir -p $E
export CARGO_INCREMENTAL=0
N="numactl --cpunodebind=1 --membind=1 nice -n 10"
for c in sv.table.zero sv.table.undo sv.table.redo mvcc.table.zero mvcc.table.undo mvcc.table.redo; do
  mkdir -p $R/tmp/rel-$c; export TMPDIR=$R/tmp/rel-$c
  $N $R/bin/base-$c --list 2>/dev/null | grep -c ": test$" > $E/rel-base-$c.count
  $N $R/bin/base-$c --list --ignored 2>/dev/null | grep -c ": test$" > $E/rel-base-$c.ignored
  $N $R/bin/g4-$c --test-threads 24 > $E/rel-g4-$c.log 2>&1
  echo "rel $c rc=$? base_tests=$(cat $E/rel-base-$c.count) base_ignored=$(cat $E/rel-base-$c.ignored) $(grep -E "^test result" $E/rel-g4-$c.log | tail -1)" >> $E/summary
  grep -E "^    [a-z_0-9:]+$" $E/rel-g4-$c.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
  rm -rf $R/tmp/rel-$c
done
for row in none mvcc undo redo offset+redo+mvcc offset+undo+mvcc gcmoving+redo+mvcc parallel+undo+mvcc; do
  feats=""
  for p in $(echo $row | tr + " "); do case $p in
    none) ;; mvcc) feats="$feats,transaction-mvcc";; undo) feats="$feats,transaction-logging-undo";;
    redo) feats="$feats,transaction-logging-redo";; offset) feats="$feats,transaction-address-offset";;
    gcmoving) feats="$feats,transaction-gc-offset-moving";; parallel) feats="$feats,transaction-gc-parallel";; esac; done
  feats=${feats#,}; args="${feats:+--features $feats}"
  mkdir -p $R/tmp/s-$row; export TMPDIR=$R/tmp/s-$row
  (cd $R/base && $N cargo test -p wasmtime --lib -j 24 $args --target-dir $R/t-suite-base -- --list > $E/base-$row.list 2> $E/base-$row.list.err)
  echo "list base $row tests=$(grep -c ": test$" $E/base-$row.list)" >> $E/summary
  (cd $R/base && $N cargo test -p wasmtime --lib -j 24 $args --target-dir $R/t-suite-base -- --list --ignored 2>/dev/null | grep -c ": test$" > $E/base-$row.ignored)
  start=$(date +%s)
  (cd $R/wt && $N cargo test -p wasmtime --lib -j 24 $args --target-dir $R/t-suite-tip -- --test-threads 24 > $E/tip-$row.log 2>&1)
  echo "suite $row rc=$? base_tests=$(grep -c ": test$" $E/base-$row.list) base_ignored=$(cat $E/base-$row.ignored) $(grep -E "^test result" $E/tip-$row.log | tail -1) secs=$(( $(date +%s) - start ))" >> $E/summary
  grep -E "^    [a-z_0-9:]+$" $E/tip-$row.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
  rm -rf $R/tmp/s-$row
done
rm -rf $R/t-suite-base $R/t-suite-tip
echo "suite done $(date +%T)" >> $E/summary
