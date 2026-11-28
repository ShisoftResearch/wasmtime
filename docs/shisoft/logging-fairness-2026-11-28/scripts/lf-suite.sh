#!/bin/bash
# lf-suite.sh <tag> <cells...>: full lib test suite of each binary, node 1, nice, 24 threads; logs evidence/suite-<tag>-<cell>.log
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; E=$R/evidence; TAG=$1; shift
for c in "$@"; do
  cd $R/wt
  numactl --cpunodebind=1 --membind=1 nice -n 10 $R/bin/$TAG-$c --test-threads 24 > $E/suite-$TAG-$c.log 2>&1
  echo "$TAG $c rc=$? $(grep -E '^test result' $E/suite-$TAG-$c.log | tail -1)" >> $E/suite-summary
done
