#!/bin/bash
# la-cov.sh <name> <variant> <case>...  (Selene; run under build-guard2.sh; not a timing run)
# Step 2 (executed code) and step 3 (guest code) inputs for one tree/variant, with the coverage binary
# $LA_ROOT/bin/<name>-<variant>-cov:
#  - the module that the harness compiles, serialized once -> $LA_ROOT/jit/<name>-<variant>.cwasm;
#  - per case, two runs with the timing runs' arguments but CALLS1 and CALLS2 measured calls (default 1, 21).
#    Setup, compile, warmup and validation are the same in both, so a function whose counters grow from the first
#    to the second run executes inside the measured transactions ("hot"); nonzero at all = "process".
#    -> $LA_ROOT/ev/cov/<name>-<variant>-<case>.c<N>.profdata (llvm-profdata merge -sparse).
set -u
R=${LA_ROOT:-/mnt/nvme-scratch/shisoft/layout-attr-20261128}; name=$1; v=$2; shift 2
TB=$HOME/.rustup/toolchains/1.100-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin
BIN=$R/bin/$name-$v-cov; O=$R/ev/cov; mkdir -p $O $R/jit
D=/mnt/wasmtime-optane-gc/wasmtime-dcpmm/la-cov-$$; rm -rf $D; mkdir -p $D
P=$D/prof; mkdir -p $P; first=1
for c in "$@"; do
  for n in ${CALLS1:-1} ${CALLS2:-21}; do
    temp="--temperature warm --warmup-calls 8 --iterations 1000"
    [ $c = cold_transactions ] && temp="--temperature first --iterations 1"
    rm -rf $P/*.profraw $D/data
    ser=""; [ $first = 1 ] && ser=$R/jit/$name-$v.cwasm; first=0
    if [ -n "$ser" ]; then export LA_SERIALIZE=$ser; else unset LA_SERIALIZE; fi
    LLVM_PROFILE_FILE=$P/%p.profraw $BIN --data-dir $D/data --case $c --history 8 --parents 16 \
      --calls $n $temp --label cov-$name-$v-$c > $O/$name-$v-$c.c$n.json 2> $O/$name-$v-$c.c$n.err
    echo "$name $v $c c$n rc=$?" >> $O/summary
    [ -z "$ser" ] || [ -s "$ser" ] || echo "$name $v serialize failed" >> $O/summary
    $TB/llvm-profdata merge -sparse $P/*.profraw -o $O/$name-$v-$c.c$n.profdata 2>> $O/$name-$v-$c.c$n.err
  done
done
rm -rf $D
