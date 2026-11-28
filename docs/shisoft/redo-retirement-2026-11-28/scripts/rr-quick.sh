#!/bin/bash
# rr-quick.sh <tree> <row> <filters...>: debug lib tests of a feature row, filtered; evidence/quick/<tree>-<row>.log.
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128; E=$R/evidence/quick; mkdir -p $E
tree=$1; row=$2; shift 2
f=""; for p in $(echo $row | tr + " "); do case $p in
  mvcc) f="$f,transaction-mvcc";; undo) f="$f,transaction-logging-undo";; redo) f="$f,transaction-logging-redo";;
  offset) f="$f,transaction-address-offset";; esac; done; f=${f#,}
export CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$R/target-quick-$row
cd $R/$tree
bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test -p wasmtime --lib -j 24 --features $f -- --test-threads 24 "$@" > $E/$tree-$row.log 2>&1
echo "quick $tree $row rc=$? $(grep -E '^test result' $E/$tree-$row.log | tail -1) $(date +%T)" >> $E/summary
grep -E "^    [a-z_0-9:]+$" $E/$tree-$row.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
