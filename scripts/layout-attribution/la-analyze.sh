#!/bin/bash
# la-analyze.sh <label> <base> <tip> "<variant>:<case>,<case> ..." [renames-file]
# (Selene; run under build-guard2.sh + numactl node 1; no timing.) Steps 1-3 for one base/tip pair whose binaries
# la-build.sh made, into $LA_ROOT/ev/<label>/:
#   dis-<variant>.json.gz   la-discmp.py of <base>-<variant>-s0 vs <tip>-<variant>-s0 (step 1)
#   cov/<tree>-<variant>-<case>.hot.json   la-cov.sh + la-hot.py for base and tip (step 2; a tree without a
#                           coverage binary, e.g. a control built with LA_STEPS=rel, is skipped)
#   jit-<variant>.json      la-jitcmp.py of the serialized modules (step 3)
# Skips outputs that exist. Then run la-run.py (timing, under timing-guard3.sh), la-stats.py and la-verdict.py.
set -u
R=${LA_ROOT:-/mnt/nvme-scratch/shisoft/layout-attr-20261128}; S=$(cd "$(dirname "$0")" && pwd)
lab=$1; base=$2; tip=$3; VC=$4; ren=${5:-}; E=$R/ev/$lab; mkdir -p $E/cov
RA=(); [ -n "$ren" ] && RA=(--renames $ren)
for item in $VC; do
  v=${item%%:*}; cs=${item#*:}; cs=${cs//,/ }
  [ -s $E/dis-$v.json.gz ] || python3 $S/la-discmp.py $R/bin/$base-$v-s0 $R/bin/$tip-$v-s0 $E/dis-$v.json.gz "${RA[@]}" > $E/dis-$v.txt 2>&1 &
  for t in $base $tip; do
    [ -x $R/bin/$t-$v-cov ] || { echo "no coverage binary $t-$v" >> $E/analyze.log; continue; }
    need=""; hot=""
    for c in $cs; do
      [ -s $E/cov/$t-$v-$c.hot.json ] && continue; hot="$hot $c"
      [ -s $R/ev/cov/$t-$v-$c.c${CALLS2:-21}.profdata ] || need="$need $c"
    done
    [ -n "$need" ] && LA_ROOT=$R bash $S/la-cov.sh $t $v $need
    for c in $hot; do
      python3 $S/la-hot.py $R/ev/cov/$t-$v-$c.c${CALLS1:-1}.profdata $R/ev/cov/$t-$v-$c.c${CALLS2:-21}.profdata \
        $E/cov/$t-$v-$c.hot.json "${RA[@]}" >> $E/cov/hot.txt 2>&1
    done
  done
  [ -s $E/jit-$v.json ] || [ ! -s $R/jit/$base-$v.cwasm ] || [ ! -s $R/jit/$tip-$v.cwasm ] || python3 $S/la-jitcmp.py $R/jit/$base-$v.cwasm $R/jit/$tip-$v.cwasm \
    $R/t/$tip/experiments/transaction-components/offset-read-cost/fixtures/read.wat $E/jit-$v.json > $E/jit-$v.txt 2>&1
  wait
done
echo "$(date +%T) analyzed" >> $E/analyze.log
