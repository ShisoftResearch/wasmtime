#!/bin/bash
# gcs-pmem.sh: the real-PMEM lib rows (os-pmem.sh / fm27-selene.sh pmem-zero/undo/redo) on the fix tree, node 1.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; E=$R/evidence/pmem; mkdir -p $E
export CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$R/t-pmem PATH=$HOME/.cache/twasm-bin:$HOME/.cargo/bin:$PATH
unset RUSTUP_TOOLCHAIN
cd $R/wasmtime
G="bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10"
P=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/gcs-pmem; mkdir -p $P
export WASMTIME_TX_PMEM_TEST_DIR=$P WASMTIME_TEST_REAL_PMEM=1 WASMTIME_TEST_DAX_PMEM_DIR=$P WASMTIME_DAX_STRESS_BYTES=67108864 RUST_TEST_THREADS=24
for r in zero:transaction-storage-optane undo:transaction-storage-optane,transaction-logging-undo redo:transaction-storage-optane,transaction-logging-redo; do
  n=${r%%:*}; f=${r#*:}
  $G cargo test -j 24 -p wasmtime --lib --features $f -- --ignored optane_home dax_pmem_fsdax --skip optane_home_recovery_child > $E/pmem-$n.log 2>&1
  echo "pmem-$n rc=$? $(grep -E "^test result" $E/pmem-$n.log | awk "{p+=\$4; f+=\$6; i+=\$8} END {print \"passed=\"p\" failed=\"f\" ignored=\"i}") skips=$(grep -c skipping $E/pmem-$n.log)" >> $E/summary
done
rm -rf $P $CARGO_TARGET_DIR
