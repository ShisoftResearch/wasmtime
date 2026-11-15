#!/bin/bash
# ubuild.sh [variants...] -> $N/bin/<variant>-bare  (offset-read-cost bench, release)
set -e
C=/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113; N=/home/shisoft/.cache/wasmtime-unchecked-direct-20261114
export PATH=$C/toolchain/bin:$PATH CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=48 CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS RUSTC_WRAPPER
vs="$@"; [ -z "$vs" ] && vs="offset-single offset-single-adm offset-single-auth offset-single-both offset-mvcc offset-mvcc-both table-single table-mvcc"
cd $N/src
for v in $vs; do
  case $v in
    offset-single) f=offset;; offset-mvcc) f=offset,mvcc;;
    offset-single-adm) f=offset,unchecked-admission;; offset-single-auth) f=offset,unchecked-auth;;
    offset-single-both) f=offset,unchecked-admission,unchecked-auth;; offset-mvcc-both) f=offset,mvcc,unchecked-admission,unchecked-auth;;
    table-single) f=table;; table-mvcc) f=table,mvcc;;
  esac
  cargo build --release --locked --no-default-features --manifest-path experiments/transaction-components/offset-read-cost/Cargo.toml --target-dir $N/target --features $f > $N/results/build-$v.log 2>&1 || { grep -E "^(error|warning: unused)" -A8 $N/results/build-$v.log | head -60; echo "BUILD FAILED $v"; exit 1; }
  cp $N/target/release/wasmtime-offset-read-cost $N/bin/$v-bare; echo built $v
done
