#!/bin/bash
# selfprof.sh BIN variant case iterations calls -> loop-gated self-time instruction share by symbol
R=/home/shisoft/.cache/wasmtime-unchecked-direct-20261114; D=/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/unchecked-direct-20261114
bin=$1; v=$2; c=$3; it=$4; calls=$5; F=$R/results/prof-$v-$$; mkdir -p $F; rm -rf $D/sp-$v; mkfifo $F/ctl $F/ack
numactl --all --physcpubind=14 --membind=0 perf record -q -e instructions:u -c 10007 --delay=-1 --control=fifo:$F/ctl,$F/ack -o $F/sp.data -- $bin --data-dir $D/sp-$v --case $c --iterations $it --calls $calls --history 64 --perf-control $F/ctl --perf-ack $F/ack > $F/out.json 2>$F/err.txt
rm -rf $D/sp-$v
perf report -i $F/sp.data --no-children --stdio --sort symbol --percent-limit 0.05 2>/dev/null | c++filt | grep -v "^#" | grep -v "^$" | sed -E 's/\[[0-9a-f]{16}\]//g; s/wasmtime::runtime::transaction:://g; s/wasmtime::runtime:://g' | cut -c1-170 | head -400
python3 -c "import json;j=json.load(open('$F/out.json'));r=j['read'];print('ns/iter',r['read_elapsed_ns']/r['total_iterations'])"
