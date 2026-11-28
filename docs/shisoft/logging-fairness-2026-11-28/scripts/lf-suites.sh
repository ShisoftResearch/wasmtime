#!/bin/bash
# lf-suites.sh <tree> <rows...>: the final matrix's lib suite rows (fm27-job.sh suite), on node 1, nice, -j 24,
# --test-threads 24, one row at a time; results in evidence/suites-<tree>/summary, row target deleted after.
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; T=$1; shift; O=$R/evidence/suites-$T; mkdir -p $O
export CARGO_INCREMENTAL=0 PATH=$HOME/.cache/twasm-bin:$HOME/.cargo/bin:$PATH TRANSACTION_KOTLIN_REQUIRE_GRADLE=1
unset RUSTUP_TOOLCHAIN CARGO_TARGET_DIR
cd $R/$T
D=$(python3 - <<'PY'
import re
s=open('crates/wasmtime/Cargo.toml').read()
m=re.search(r'^default = \[(.*?)\]', s, re.S|re.M)
f=[x.strip().strip(chr(39)+chr(34)) for x in m.group(1).split(',') if x.strip()]
print(','.join(x for x in f if not x.startswith('transaction-cc-')))
PY
)
for n in "$@"; do
  start=$(date +%s); feats=''; nd=''
  for p in $(echo $n | tr + ' '); do case $p in
    none) ;; mvcc) feats="$feats,transaction-mvcc";; undo) feats="$feats,transaction-logging-undo";;
    redo) feats="$feats,transaction-logging-redo";; offset) feats="$feats,transaction-address-offset";;
    gcmoving) feats="$feats,transaction-gc-offset-moving";; parallel) feats="$feats,transaction-gc-parallel";;
    *) feats="$feats,transaction-cc-$p"; nd=1;; esac; done
  feats=${feats#,}
  if [ -n "$nd" ]; then args="--no-default-features --features $D,$feats"; else args="${feats:+--features $feats}"; fi
  export TMPDIR=$R/tmp/$n; rm -rf $TMPDIR; mkdir -p $TMPDIR
  numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test -p wasmtime --lib -j 24 $args --target-dir $R/t-suite-$n -- --test-threads 24 > $O/$n.log 2>&1; rc=$?
  echo "$n rc=$rc $(grep -E '^test result' $O/$n.log | tail -1) secs=$(( $(date +%s) - start ))" >> $O/summary
  grep -E '^    [a-z_0-9:]+$' $O/$n.log | sort -u | sed 's/^/  FAILED /' >> $O/summary
  rm -rf $R/t-suite-$n $TMPDIR
done
echo ALLDONE >> $O/summary
