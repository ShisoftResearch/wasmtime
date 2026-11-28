#!/bin/bash
# os-suite2.sh: the functional checks again on the final tree wt2 (after os-suite.sh, whose base lists it reuses):
# full lib suite of the six fin release binaries, the debug lib rows whose code changed after the first run, and the
# real-PMEM rows.
R=/mnt/nvme-scratch/shisoft/obj-scaling-20261128; E=$R/evidence/suite; cd $R
until grep -q "^suite done" $E/summary; do sleep 30; done
until grep -q "^fin done" <(tail -1 $R/evidence/build-summary); do sleep 20; done
export CARGO_INCREMENTAL=0
N="numactl --cpunodebind=1 --membind=1 nice -n 10"
for c in sv.table.zero sv.table.undo sv.table.redo mvcc.table.zero mvcc.table.undo mvcc.table.redo; do
  mkdir -p $R/tmp/rel-$c; export TMPDIR=$R/tmp/rel-$c
  $N $R/bin/fin-$c --test-threads 24 > $E/rel-fin-$c.log 2>&1
  echo "rel-fin $c rc=$? base_tests=$(cat $E/rel-base-$c.count) base_ignored=$(cat $E/rel-base-$c.ignored) $(grep -E "^test result" $E/rel-fin-$c.log | tail -1)" >> $E/summary
  grep -E "^    [a-z_0-9:]+$" $E/rel-fin-$c.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
  rm -rf $R/tmp/rel-$c
done
for row in redo mvcc offset+redo+mvcc gcmoving+redo+mvcc; do
  feats=""
  for p in $(echo $row | tr + " "); do case $p in
    mvcc) feats="$feats,transaction-mvcc";; redo) feats="$feats,transaction-logging-redo";;
    offset) feats="$feats,transaction-address-offset";; gcmoving) feats="$feats,transaction-gc-offset-moving";; esac; done
  feats=${feats#,}
  mkdir -p $R/tmp/s2-$row; export TMPDIR=$R/tmp/s2-$row; start=$(date +%s)
  (cd $R/wt2 && $N cargo test -p wasmtime --lib -j 24 --features $feats --target-dir $R/t-suite-fin -- --test-threads 24 > $E/fin-$row.log 2>&1)
  echo "suite-fin $row rc=$? base_tests=$(grep -c ": test$" $E/base-$row.list) base_ignored=$(cat $E/base-$row.ignored) $(grep -E "^test result" $E/fin-$row.log | tail -1) secs=$(( $(date +%s) - start ))" >> $E/summary
  grep -E "^    [a-z_0-9:]+$" $E/fin-$row.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
  rm -rf $R/tmp/s2-$row
done
rm -rf $R/t-suite-fin
echo "suite2 done $(date +%T)" >> $E/summary
sed -i "s|cd \$R/wt$|cd \$R/wt2|" $R/os-pmem.sh
: > $R/evidence/pmem/summary-fin
bash $R/os-pmem.sh build && bash /mnt/nvme-scratch/shisoft/timing-guard.sh obj-scaling bash $R/os-pmem.sh run
