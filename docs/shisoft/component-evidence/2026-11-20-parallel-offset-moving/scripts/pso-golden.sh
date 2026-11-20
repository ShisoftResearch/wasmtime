#!/bin/bash
# usage: pso-golden.sh <label> : print compatibility golden sections for the item-E builds
export RUSTUP_TOOLCHAIN=nightly-2026-07-03 CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$HOME/.cache/wasmtime-pso-genoa-20261120/wasmtime/target-golden
B=~/.cache/wasmtime-pso-genoa-20261120
L=$B/logs/golden-$1; mkdir -p $L; : > $L/summary
cd $B/wasmtime
for row in transaction-gc-offset-moving transaction-gc-offset-moving,transaction-mvcc transaction-gc-offset-moving,transaction-gc-parallel transaction-gc-offset-moving,transaction-gc-parallel,transaction-mvcc transaction-address-offset,transaction-gc-parallel transaction-address-offset,transaction-gc-parallel,transaction-mvcc; do
  n=$(echo "$row" | tr , +)
  nice cargo test -p wasmtime --lib -j 48 --features $row -- --ignored --nocapture --exact runtime::transaction::components::compatibility_golden::print_compatibility_golden > $L/$n.out 2> $L/$n.err
  echo "$n rc=$?" >> $L/summary
done
echo done >> $L/summary
