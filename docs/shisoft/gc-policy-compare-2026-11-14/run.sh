#!/bin/bash
# gccmp.sh build|run  -- release builds of retained_collector_baseline for 4 variants
set -e
C=/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113
R=/home/shisoft/.cache/wasmtime-gc-policy-compare-20261114
D=/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/gc-policy-compare-20261114
export PATH=$C/toolchain/bin:$PATH CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=48
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS RUSTC_WRAPPER
declare -A FEAT=(
  [table-single]=""
  [table-mvcc]="transaction-mvcc"
  [offset-single]="transaction-address-offset"
  [offset-mvcc]="transaction-address-offset transaction-mvcc"
)
VARIANTS="table-single table-mvcc offset-single offset-mvcc"
cd $R/src
case $1 in
build)
  mkdir -p $R/bin
  for v in $VARIANTS; do
    echo "### build $v"
    out=$(cargo test --release -p wasmtime --features "${FEAT[$v]}" --lib --target-dir $R/target-$v --no-run --message-format=json 2>$R/results/build-$v.log \
      | python3 -c 'import sys,json
for l in sys.stdin:
    try: m=json.loads(l)
    except: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]=="wasmtime" and m["profile"]["test"]: print(m["executable"])' | tail -1)
    [ -n "$out" ] || { tail -30 $R/results/build-$v.log; exit 1; }
    cp "$out" $R/bin/$v
    echo "$v -> $out"
  done ;;
run)
  mkdir -p $D
  # invocation-major order so drift spreads across variants
  for inv in ${INVS:-1 2 3}; do
    for v in $VARIANTS; do
      echo "### inv=$inv variant=$v" >> $R/results/run.log
      TMPDIR=$D numactl --physcpubind=14 --membind=0 $R/bin/$v retained_collector_baseline --ignored --nocapture --test-threads=1 2>&1 \
        | grep -o 'retained_collector_baseline {.*' | sed "s/^retained_collector_baseline /$v $inv /" >> $R/results/raw.txt
    done
  done
  ls $D ;;
pause)
  mkdir -p $D
  for v in $VARIANTS; do
    echo "### pause variant=$v" >> $R/results/run.log
    TMPDIR=$D numactl --physcpubind=14 --membind=0 $R/bin/$v gc_pause_audit --ignored --nocapture --test-threads=1 2>&1 \
      | grep -o 'gc_pause_audit {.*' | sed "s/^gc_pause_audit /$v /" >> $R/results/pause.txt
  done
  ls $D ;;
esac
