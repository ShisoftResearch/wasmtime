#!/bin/bash
# gcs-build.sh <tree> <target-dir> <out-bin> <feature-list...>: build the lib test binary for one feature set and copy it to <out-bin>.
set -euo pipefail
tree=$1; target=$2; out=$3; shift 3
feats=$(IFS=,; echo "$*")
cd "$tree"
exe=$(CARGO_TARGET_DIR=$target bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10 \
  cargo test --release -j 24 -p wasmtime --lib --no-default-features --features "$feats" --no-run --message-format json 2>$out.log \
  | python3 -c 'import sys,json
e=None
for l in sys.stdin:
    try: m=json.loads(l)
    except Exception: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]=="wasmtime": e=m["executable"]
print(e or "")')
[ -n "$exe" ] || { echo "BUILD FAILED, see $out.log"; tail -30 $out.log; exit 1; }
cp "$exe" "$out"; rm -f "$exe"; md5sum "$out"
