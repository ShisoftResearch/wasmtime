#!/bin/bash
# usage: pso-bench-build.sh <tree-label: new|base>  -- release gc-compare driver binaries
set -u
export RUSTUP_TOOLCHAIN=nightly-2026-07-03 CARGO_INCREMENTAL=0 RUSTFLAGS='-C target-cpu=native'
B=~/.cache/wasmtime-pso-genoa-20261120
case $1 in new) T=$B/wasmtime;; base) T=$B/base/wasmtime;; esac
O=$B/bench/bin; L=$B/bench/build-logs; mkdir -p $O $L
cd $T/experiments/transaction-components/gc-comparison
for p in table offsets moving-offsets; do
  f=(); [ $p != table ] && f=(--features $p)
  nice cargo build --release --locked -j 48 --target-dir $B/bench/target-$1 "${f[@]}" > $L/$1-$p.log 2>&1
  echo "$1-$p rc=$?" >> $L/summary
  cp $B/bench/target-$1/release/wasmtime-gc-compare $O/$1-$p
done
echo done-$1 >> $L/summary
