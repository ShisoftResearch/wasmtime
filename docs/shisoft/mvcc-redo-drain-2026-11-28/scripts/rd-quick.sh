#!/bin/bash
# rd-quick.sh <tree> <features> <filter>: debug lib tests with a filter (node 1); log in tmp/quick-<tree>-<features>.log
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; t=$1; f=$2; filt=$3
mkdir -p $R/tmp/q-$f; cd $R/$t
TMPDIR=$R/tmp/q-$f CARGO_TARGET_DIR=$R/target-dbg-$f bash /mnt/nvme-scratch/shisoft/build-guard.sh numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test -j 24 -p wasmtime --lib --features $f -- $filt --test-threads 24 > $R/tmp/quick-$t-$f.log 2>&1
echo "rc=$?"
grep -E "^error" -A12 $R/tmp/quick-$t-$f.log | head -80
grep -E "^warning" -A6 $R/tmp/quick-$t-$f.log | grep -B3 -A3 "home_versions" | head -40
grep -E "^test .*FAILED|^test result|^failures:|panicked" $R/tmp/quick-$t-$f.log | head -40
