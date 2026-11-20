#!/bin/bash
# usage: pso-bench-run.sh <label> <trials> <nodes> <scheduling> <mode> <cell>...
#   cell = <binary>:<collector>, e.g. new-moving-offsets:parallel
# Runs trials round-robin over cells (order rotated per trial); real disk data dir.
B=~/.cache/wasmtime-pso-genoa-20261120/bench
L=$1; N=$3; S=$4; M=$5; T=$2; shift 5
O=$B/results/$L; mkdir -p $O; D=$B/data/$L; mkdir -p $D
cells=("$@")
for t in $(seq 1 $T); do
  k=${#cells[@]}
  for i in $(seq 0 $((k-1))); do
    c=${cells[$(( (i + t) % k ))]}
    bin=${c%%:*}; col=${c##*:}
    taskset -c 0-31 $B/bin/$bin --collector $col --shape distinct --nodes $N --scheduling $S --mode $M --commits 64 --trial $t --data-dir $D --log-blocks 4096 >> $O/$bin.$col.jsonl 2>> $O/$bin.$col.err
    echo "$t $bin $col rc=$?" >> $O/progress
  done
done
echo done >> $O/progress
