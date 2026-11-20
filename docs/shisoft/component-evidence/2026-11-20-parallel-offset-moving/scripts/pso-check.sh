#!/bin/bash
# usage: pso-check.sh <label> <tree-dir>  -- cargo check rows, sorted warning sets (line:col stripped)
export RUSTUP_TOOLCHAIN=nightly-2026-07-03 CARGO_INCREMENTAL=0
B=~/.cache/wasmtime-pso-genoa-20261120
T=$2
L=$B/logs/check-$1; mkdir -p $L; : > $L/summary
cd $T
for row in "" transaction-mvcc transaction-address-offset transaction-address-offset,transaction-mvcc transaction-gc-parallel transaction-mvcc,transaction-gc-parallel transaction-gc-offset-moving transaction-gc-offset-moving,transaction-gc-parallel transaction-gc-offset-moving,transaction-mvcc transaction-gc-offset-moving,transaction-gc-parallel,transaction-mvcc transaction-logging-undo transaction-logging-redo; do
  n=$(echo "${row:-none}" | tr , +)
  nice cargo check -p wasmtime --lib --tests -j 48 ${row:+--features $row} > $L/$n.log 2>&1; echo "$n rc=$?" >> $L/summary
  grep -A1 -E "^(warning|error)" $L/$n.log | grep -vE "^--$" | sed -E "s/:[0-9]+:[0-9]+//" | paste - - | sort > $L/$n.warn
done
echo done >> $L/summary
