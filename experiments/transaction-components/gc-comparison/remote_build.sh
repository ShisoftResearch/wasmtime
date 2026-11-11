#!/usr/bin/env bash
set -euo pipefail
gc_workspace="$HOME/.cache/wasmtime-gc-comparison"
gc_src="$gc_workspace/src"
mkdir -p "$gc_workspace/wasm-tools-transaction" "$gc_workspace/bin" "$gc_workspace/build-logs"
tar -xzf "$gc_workspace/wasm-tools-048b5f89b4.tar.gz" -C "$gc_workspace/wasm-tools-transaction"
tar -xzf "$gc_workspace/gc-comparison-driver.tar.gz" -C "$gc_src"
export RUSTFLAGS='-C target-cpu=native'
cd "$gc_src/experiments/transaction-components/gc-comparison"
for gc_profile in table offset table-mvcc offset-mvcc; do
  gc_flags=()
  case "$gc_profile" in
    offset) gc_flags=(--features offsets);;
    table-mvcc) gc_flags=(--features mvcc);;
    offset-mvcc) gc_flags=(--features offsets,mvcc);;
  esac
  echo "Building $gc_profile"
  cargo build --release --locked -j16 --target-dir "$gc_workspace/target" "${gc_flags[@]}" > "$gc_workspace/build-logs/$gc_profile.log" 2>&1
  cp "$gc_workspace/target/release/wasmtime-gc-compare" "$gc_workspace/bin/$gc_profile"
  sha256sum "$gc_workspace/bin/$gc_profile"
done
rustc -vV > "$gc_workspace/build-logs/rustc.txt"
cargo -V > "$gc_workspace/build-logs/cargo.txt"
