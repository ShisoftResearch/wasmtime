#!/bin/bash
# lf-ab-build.sh <name>...: (rh-zseq.sh protocol) for each tree $D/<name> in turn, copy it to the ONE build path $D/zt
# (rsync -rlc --delete: paths, package ids and target dirs identical for every tree), build the release (CGU 16, as shipped)
# offset-read-cost harness (offset, mvcc, table; all Zero) and keep the binaries as $D/ab-bin/<name>-<variant>.
# Toolchain from rust-toolchain.toml. Three builds at once, -j 8 each, node 1.
set -u
export CARGO_INCREMENTAL=0; unset RUSTUP_TOOLCHAIN
D=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; O=$D/evidence/ab-build; mkdir -p $O $D/ab-bin $D/zt
hb() { v=$1; case $v in table) f="--no-default-features --features table";; mvcc) f="--features mvcc";; *) f="";; esac
  export CARGO_TARGET_DIR=$D/zt.zero-$v
  (cd $D/zt && numactl --cpunodebind=1 --membind=1 nice -n 10 cargo build --release --locked -j 8 $f \
    --manifest-path experiments/transaction-components/offset-read-cost/Cargo.toml) > $O/build-$t-$v.log 2>&1
  echo "$t harness-$v rc=$?" >> $O/summary
  cp $CARGO_TARGET_DIR/release/wasmtime-offset-read-cost $D/ab-bin/$t-$v; }
for t in "$@"; do
  rsync -rlc --delete $D/$t/ $D/zt/
  echo "$t start $(date +%T)" >> $O/summary
  hb offset & hb table & hb mvcc & wait
  echo "$t done $(date +%T)" >> $O/summary
done
for v in offset mvcc table; do cp $D/ab-bin/base-$v $D/ab-bin/aabase-$v; done
(cd $D/ab-bin && md5sum *-offset *-mvcc *-table) > $D/evidence/ab-md5.txt
echo BUILT >> $O/summary
