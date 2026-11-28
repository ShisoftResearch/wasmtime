#!/bin/bash
# n2-ab.sh (copy of dax-flush df-ab.sh, paths renamed) <label> <rounds> "<variants>" "<cases>" tree... : Selene A/B of the
# offset-read-cost harness (release, CGU 16), binaries ab-bin/<tree>-<variant>. Pinned to CPU 14; tree order rotates per round.
R0=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; BIN=$R0/ab-bin
lab=$1; R=$2; VS=$3; CS=$4; shift 4; TREES=("$@")
L=$R0/evidence/ab-$lab; mkdir -p $L; : > $L/summary; date >> $L/summary
D=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/lf-ab-${lab//\//-}-$$; rm -rf $D; mkdir -p $D
run() { # tree variant case iterations calls round
  local dir=$D/$1-$2-$3-$6; rm -rf $dir
  local temp="--temperature warm --warmup-calls 8"
  [ $3 = cold_transactions ] && temp="--temperature first"
  taskset -c 14 $BIN/$1-$2 --data-dir $dir --case $3 --history 8 --parents 16 \
    --iterations $4 --calls $5 $temp --label $1-$2-$3 > $L/$1-$2-$3-$6.json 2> $L/$1-$2-$3-$6.err
  echo "$1 $2 $3 $6 rc=$?" >> $L/summary
  rm -rf $dir
}
n=${#TREES[@]}
for r in $(seq 1 $R); do
  order=(); for i in $(seq 0 $((n-1))); do order+=(${TREES[$(( (i + r) % n ))]}); done
  for v in $VS; do for c in $CS; do for t in "${order[@]}"; do
    if [ $c = cold_transactions ]; then run $t $v $c 1 4000 $r; else run $t $v $c 1000 400 $r; fi
  done; done; done
done
rm -rf $D
date >> $L/summary; echo done >> $L/summary
