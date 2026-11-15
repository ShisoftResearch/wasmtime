#!/bin/bash
# uinstr.sh case iterations calls variant... -> loop-gated user instructions per iteration
N=/home/shisoft/.cache/wasmtime-unchecked-direct-20261114; D=/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/unchecked-direct-20261114
c=$1; it=$2; calls=$3; shift 3
for v in "$@"; do
  F=$N/results/fifo-$$-$v; mkdir -p $F; rm -rf $D/in-$v; mkfifo $F/ctl $F/ack
  numactl --all --physcpubind=14 --membind=0 perf stat -x, -e instructions:u --delay=-1 --control=fifo:$F/ctl,$F/ack -o $F/stat.txt -- $N/bin/$v-bare --data-dir $D/in-$v --case $c --iterations $it --calls $calls --history 64 --perf-control $F/ctl --perf-ack $F/ack > $F/out.json 2>/dev/null
  rm -rf $D/in-$v
  python3 - $F/stat.txt $F/out.json $v <<'PY'
import sys,json
ins=[l.split(',')[0] for l in open(sys.argv[1]) if 'instructions' in l][0]
r=json.load(open(sys.argv[2]))['read']
print(f"{sys.argv[3]:20s} {int(ins)/r['total_iterations']:10.0f} instructions/iter  ({r['read_elapsed_ns']/r['total_iterations']:.0f} ns/iter)")
PY
  rm -rf $F
done
