#!/bin/bash
# gcs-ab-build.sh <name>...: (n1s-ab-build.sh protocol) copy each tree $R/src-<name> (a symlink to a tree) in turn to the
# ONE build path $R/zt (rsync -rlc --delete), build the release (CGU 16) offset-read-cost harness (offset, mvcc, table;
# all Zero), keep binaries as $R/ab-bin/<name>-<variant>. The first name is the base; aabase-* is its byte copy (A/A).
set -u
export CARGO_INCREMENTAL=0; unset RUSTUP_TOOLCHAIN
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; O=$R/evidence/ab-build; mkdir -p $O $R/ab-bin $R/zt
hb() { v=$1; case $v in table) f="--no-default-features --features table";; mvcc) f="--features mvcc";; *) f="";; esac
  export CARGO_TARGET_DIR=$R/zt.zero-$v
  (cd $R/zt && numactl --cpunodebind=1 --membind=1 nice -n 10 cargo build --release --locked -j 8 $f \
    --manifest-path experiments/transaction-components/offset-read-cost/Cargo.toml) > $O/build-$t-$v.log 2>&1
  echo "$t harness-$v rc=$?" >> $O/summary
  cp $CARGO_TARGET_DIR/release/wasmtime-offset-read-cost $R/ab-bin/$t-$v; }
first=$1
for t in "$@"; do
  rsync -rlc --delete --exclude target --exclude MATRIX_REVISION $R/src-$t/ $R/zt/
  echo "$t start $(date +%T)" >> $O/summary
  hb offset & hb table & hb mvcc & wait
  echo "$t done $(date +%T)" >> $O/summary
done
for v in offset mvcc table; do cp $R/ab-bin/$first-$v $R/ab-bin/aabase-$v; done
(cd $R/ab-bin && md5sum *-offset *-mvcc *-table) > $R/evidence/ab-md5.txt
rm -rf $R/zt $R/zt.zero-*
echo BUILT >> $O/summary
