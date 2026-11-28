#!/bin/bash
# md-quick.sh <features> <filter>: debug lib tests of tip with a filter; log in tmp/quick-<features>.log
R=/mnt/nvme-scratch/shisoft/mvcc-domains-20261128; f=$1; filt=$2
mkdir -p $R/tmp/q-$f; cd $R/tip
TMPDIR=$R/tmp/q-$f CARGO_TARGET_DIR=$R/target-dbg-$f numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test -j 24 -p wasmtime --lib --features $f -- $filt --test-threads 24 > $R/tmp/quick-$f.log 2>&1
echo "rc=$?"
grep -E "^error" -A12 $R/tmp/quick-$f.log | head -80
grep -E "^warning" -A6 $R/tmp/quick-$f.log | grep -B3 -A3 "mvcc/\|mvcc_in_place\|mvcc_commit\|benchmark_mvcc" | head -40
grep -E "^test .*FAILED|^test result|^failures:|panicked" $R/tmp/quick-$f.log | head -40
