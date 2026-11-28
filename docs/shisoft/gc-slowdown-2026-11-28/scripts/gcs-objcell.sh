#!/bin/bash
# gcs-objcell.sh: debug lib-test binaries of the mvcc suite row for base and fix, then the object-cell test 5x each
# in isolation (node 1, build-guard2), to see whether its failure in the MVCC suite rows predates the fix.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; E=$R/evidence/objcell; mkdir -p $E
export CARGO_INCREMENTAL=0 PATH=$HOME/.cache/twasm-bin:$HOME/.cargo/bin:$PATH; unset RUSTUP_TOOLCHAIN CARGO_TARGET_DIR
G="bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10"
for side in base wasmtime; do
  exe=$(cd $R/$side && $G cargo test -p wasmtime --lib -j 24 --features transaction-mvcc --target-dir $R/t-objcell --no-run --message-format json 2>$E/build-$side.log \
    | python3 -c 'import sys,json
e=None
for l in sys.stdin:
    try: m=json.loads(l)
    except Exception: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]=="wasmtime": e=m["executable"]
print(e or "")')
  cp "$exe" $R/bin/gcs-objcell-$side && rm -f "$exe"
done
for i in 1 2 3 4 5; do for side in base wasmtime; do
  $G $R/bin/gcs-objcell-$side object_cells_run_and_check_their_invariants --test-threads=1 > $E/$side-$i.txt 2>&1
  echo "$side $i rc=$? $(grep -E '^test result' $E/$side-$i.txt)" >> $E/summary
done; done
echo done >> $E/summary
