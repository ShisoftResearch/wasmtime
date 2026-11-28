#!/bin/bash
# gcs-suite.sh <row>...: lib suites of the final-matrix rows (fm27-job.sh suite, -j 24, --test-threads 24) on the fix
# tree, plus the test lists of the fix and of base (fix.patch reverted in the same tree), node 1, under build-guard.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; E=$R/evidence/suite; mkdir -p $E
export CARGO_INCREMENTAL=0 PATH=$HOME/.cache/twasm-bin:$HOME/.cargo/bin:$PATH
unset RUSTUP_TOOLCHAIN CARGO_TARGET_DIR
S=$R/suite; T=$R/t-suite
D=$(python3 - $R/wasmtime <<"PY"
import re, sys
s=open(sys.argv[1] + "/crates/wasmtime/Cargo.toml").read()
m=re.search(r"^default = \[(.*?)\]", s, re.S|re.M)
f=[x.strip().strip("\x27\"") for x in m.group(1).split(",") if x.strip()]
print(",".join(x for x in f if not x.startswith("transaction-cc-")))
PY
)
for n in "$@"; do
  feats=""; nd=""
  for p in $(echo $n | tr + ' '); do case $p in
    none) ;; mvcc) feats="$feats,transaction-mvcc";; undo) feats="$feats,transaction-logging-undo";;
    redo) feats="$feats,transaction-logging-redo";; offset) feats="$feats,transaction-address-offset";;
    gcmoving) feats="$feats,transaction-gc-offset-moving";; parallel) feats="$feats,transaction-gc-parallel";;
    *) feats="$feats,transaction-cc-$p"; nd=1;; esac; done
  feats=${feats#,}
  if [ -n "$nd" ]; then args="--no-default-features --features $D,$feats"; else args="${feats:+--features $feats}"; fi
  rsync -rlc --delete --exclude target --exclude MATRIX_REVISION $R/wasmtime/ $S/
  export TMPDIR=$R/tmp/suite-$n; rm -rf $TMPDIR; mkdir -p $TMPDIR
  G="bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10"
  start=$(date +%s)
  (cd $S && $G cargo test -p wasmtime --lib -j 24 $args --target-dir $T -- --test-threads 24) > $E/$n.log 2>&1; rc=$?
  (cd $S && $G cargo test -p wasmtime --lib -j 24 $args --target-dir $T -- --list) 2>/dev/null | grep ': test$' | sort > $E/$n.fix.list
  (cd $S && patch -s -R -p1 < $R/fix.patch && $G cargo test -p wasmtime --lib -j 24 $args --target-dir $T -- --list) 2>$E/$n.base.err | grep ': test$' | sort > $E/$n.base.list
  echo "$n rc=$rc $(grep -E '^test result' $E/$n.log | tail -1) fix_list=$(wc -l < $E/$n.fix.list) base_list=$(wc -l < $E/$n.base.list) added=$(comm -13 $E/$n.base.list $E/$n.fix.list | tr '\n' ' ') removed=$(comm -23 $E/$n.base.list $E/$n.fix.list | tr '\n' ' ') secs=$(( $(date +%s) - start ))" >> $E/summary
  grep -E '^    [a-z_0-9:]+$' $E/$n.log | sort -u | sed 's/^/  FAILED /' >> $E/summary
  rm -rf $TMPDIR
done
