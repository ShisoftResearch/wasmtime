#!/bin/bash
# rd-pmem.sh build | run: the real-PMEM lib rows of the final matrix (fm27-selene.sh pmem-zero/undo/redo) on the tip tree.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; E=$R/evidence/pmem; mkdir -p $E
export CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$R/t-pmem
cd $R/c1
rows="zero:transaction-storage-optane undo:transaction-storage-optane,transaction-logging-undo redo:transaction-storage-optane,transaction-logging-redo"
if [ $1 = build ]; then
  for r in $rows; do n=${r%%:*}; f=${r#*:}
    bash /mnt/nvme-scratch/shisoft/build-guard.sh numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test -j 24 -p wasmtime --lib --features $f --no-run > $E/build-$n.log 2>&1
    echo "build $n rc=$?" >> $E/summary
  done; exit 0
fi
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/redo-drain-pmem; mkdir -p $P
export WASMTIME_TX_PMEM_TEST_DIR=$P WASMTIME_TEST_REAL_PMEM=1 WASMTIME_TEST_DAX_PMEM_DIR=$P WASMTIME_DAX_STRESS_BYTES=67108864 RUST_TEST_THREADS=24
for r in $rows; do n=${r%%:*}; f=${r#*:}
  bash /mnt/nvme-scratch/shisoft/build-guard.sh numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test -j 24 -p wasmtime --lib --features $f -- --ignored optane_home dax_pmem_fsdax --skip optane_home_recovery_child > $E/pmem-$n.log 2>&1
  echo "pmem-$n rc=$? $(grep -E "^test result" $E/pmem-$n.log | awk "{p+=\$4; f+=\$6; i+=\$8} END {print \"passed=\"p\" failed=\"f\" ignored=\"i}") skips=$(grep -c skipping $E/pmem-$n.log)" >> $E/summary
done
rm -rf $P $CARGO_TARGET_DIR
