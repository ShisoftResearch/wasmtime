#!/bin/bash
# usage: pso-suites.sh <label> <tree> <rows...> : full lib suites, tmpfs
export RUSTUP_TOOLCHAIN=nightly-2026-07-03 CARGO_INCREMENTAL=0
B=~/.cache/wasmtime-pso-genoa-20261120
N=$1; T=$2; shift 2
export CARGO_TARGET_DIR=$T/target-test
L=$B/logs/suites-$N; mkdir -p $L; : > $L/results
cd $T
for row in "$@"; do
  n=$(echo "$row" | tr , +)
  export TMPDIR=/dev/shm/pso-$N-$n; mkdir -p $TMPDIR
  if [ "$row" = none ]; then f=(); else f=(--features $row); fi
  nice cargo test -p wasmtime --lib -j 48 "${f[@]}" > $L/$n.log 2>&1
  echo "$n rc=$? $(grep -E '^test result' $L/$n.log)" >> $L/results
  grep -E "^    [a-z_:]+$" $L/$n.log | sort -u > $L/$n.failed
  rm -rf $TMPDIR
done
echo done >> $L/results
