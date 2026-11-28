#!/bin/bash
# md-after.sh: after the release cell builds: timing (profiles + sweeps), Zero A/B builds and runs,
# debug lib suites of the MVCC final-matrix rows (two lanes), release cell lib suites.
R=/mnt/nvme-scratch/shisoft/mvcc-domains-20261128; cd $R
G="bash /mnt/nvme-scratch/shisoft/timing-guard.sh mvcc-domains"
nohup bash md-timing.sh > tmp/timing.out 2>&1 &
( bash md-ab.sh build base; bash md-ab.sh build c1
  for half in 0 3; do ABDIR=ab ROUND0=$half $G bash md-ab.sh run 3 base c1; done
  echo "ab done $(date +%T)" >> evidence/runs.index ) > tmp/ab.out 2>&1 &
( sleep 600; bash md-libsuite.sh c1 1 mvcc offset+mvcc offset+undo+mvcc offset+redo+mvcc gcmoving+redo+mvcc ) > tmp/lane1.out 2>&1 &
( bash md-libsuite.sh c1 2 parallel+undo+mvcc parallel+mvcc nowait-abort+mvcc wound-wait+mvcc timestamp-ordering+mvcc+offset+redo
  E=$R/evidence/suite
  for c in mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo; do
    mkdir -p $R/tmp/rel-$c; export TMPDIR=$R/tmp/rel-$c
    N="numactl --cpunodebind=1 --membind=1 nice -n 10"
    $N $R/bin/base-$c --list 2>/dev/null | grep -c ": test$" > $E/rel-base-$c.count
    $N $R/bin/base-$c --list --ignored 2>/dev/null | grep -c ": test$" > $E/rel-base-$c.ignored
    $N $R/bin/c1-$c --test-threads 24 > $E/rel-c1-$c.log 2>&1
    echo "rel $c rc=$? base_tests=$(cat $E/rel-base-$c.count) base_ignored=$(cat $E/rel-base-$c.ignored) $(grep -E "^test result" $E/rel-c1-$c.log | tail -1)" >> $E/summary
    grep -E "^    [a-z_0-9:]+$" $E/rel-c1-$c.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
    rm -rf $R/tmp/rel-$c
  done
  echo "rel done $(date +%T)" >> $E/summary ) > tmp/lane2.out 2>&1 &
