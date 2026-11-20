#!/bin/bash
# usage: pso-int.sh <label> : offset integration tests under moving, with/without parallel (and +mvcc)
export RUSTUP_TOOLCHAIN=nightly-2026-07-03 CARGO_INCREMENTAL=0
B=~/.cache/wasmtime-pso-genoa-20261120
export CARGO_TARGET_DIR=$B/wasmtime/target-int
L=$B/logs/int-$1; mkdir -p $L; : > $L/results
cd $B/wasmtime
for row in transaction-gc-offset-moving transaction-gc-offset-moving,transaction-gc-parallel transaction-gc-offset-moving,transaction-gc-parallel,transaction-mvcc; do
  n=$(echo "$row" | tr , +)
  export TMPDIR=/dev/shm/pso-int-$n; mkdir -p $TMPDIR
  nice cargo test -j 48 --features $row --test transaction_offset_forward_chain --test transaction_offset_mutator > $L/$n.root.log 2>&1
  echo "$n root rc=$? $(grep -E '^test result' $L/$n.root.log | tr '\n' ' ')" >> $L/results
  nice cargo test -j 48 -p wasmtime --features $row --test transaction_offset_refs > $L/$n.refs.log 2>&1
  echo "$n refs rc=$? $(grep -E '^test result' $L/$n.refs.log | tr '\n' ' ')" >> $L/results
  rm -rf $TMPDIR
done
echo done >> $L/results
