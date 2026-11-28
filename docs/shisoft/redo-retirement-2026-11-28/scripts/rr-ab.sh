#!/bin/bash
# rr-ab.sh build <tree> | run <rounds> <base-tree> <work-tree>: the 14-case Zero A/B (offset-read-cost harness,
# release), variants offset (Zero offset), mvcc (Zero offset + MVCC), table (Zero object table); protocol of
# cfg-shared2/r2-ab.sh: CPU 14 (NUMA node 0), Optane fsdax data, tree order alternating per round.
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128; BIN=$R/ab-bin; mkdir -p $BIN
export CARGO_INCREMENTAL=0
if [ $1 = build ]; then
  for v in ${VARIANTS:-offset mvcc table}; do
    case $v in offset) f="";; mvcc) f="--features mvcc";; table) f="--no-default-features --features table";; esac
    export CARGO_TARGET_DIR=$R/target-ab-$2-$v
    (cd $R/$2 && bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10 cargo build --release --locked -j 24 $f \
      --manifest-path experiments/transaction-components/offset-read-cost/Cargo.toml) > $BIN/build-$2-$v.log 2>&1
    echo "build $2 $v rc=$?" >> $BIN/build.summary
    cp $CARGO_TARGET_DIR/release/wasmtime-offset-read-cost $BIN/$2-$v && md5sum $BIN/$2-$v >> $BIN/md5
    rm -rf $CARGO_TARGET_DIR
  done
  exit 0
fi
L=$R/evidence/${ABDIR:-ab}; mkdir -p $L
D=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/rr-ab; rm -rf $D; mkdir -p $D
run() { # tree variant case iterations calls round
  local dir=$D/$1-$2-$3-$6; rm -rf $dir
  local temp="--temperature warm --warmup-calls 8"
  [ $3 = cold_transactions ] && temp="--temperature first"
  numactl --membind=0 taskset -c 14 $BIN/$1-$2 --data-dir $dir --case $3 --history 8 --parents 16 \
    --iterations $4 --calls $5 $temp --label $1-$2-$3 > $L/$1-$2-$3-$6.json 2> $L/$1-$2-$3-$6.err
  echo "$1 $2 $3 $6 rc=$?" >> $L/summary
  rm -rf $dir
}
# run <rounds> <tree...>: tree order rotates by one per round (two trees: alternates). L names the log dir.
rounds=$2; shift 2; trees=("$@"); nt=${#trees[@]}
for r in $(seq 1 $rounds); do
  order=""; for i in $(seq 0 $((nt-1))); do order="$order ${trees[$(( (i + r) % nt ))]}"; done
  for v in ${VARIANTS:-offset mvcc table}; do
    if [ $v = table ]; then cases="scalar_cast cold_transactions"; else cases="scalar_precast scalar_cast alias round_robin array_scalar cold_transactions"; fi
    [ -n "$CASES" ] && cases=$CASES
    for c in $cases; do for t in $order; do
      rr=$(( r + ${ROUND0:-0} ))
      if [ $c = cold_transactions ]; then run $t $v $c 1 4000 $rr; else run $t $v $c 1000 400 $rr; fi
    done; done
  done
done
rm -rf $D
echo "done $(date +%T)" >> $L/summary
