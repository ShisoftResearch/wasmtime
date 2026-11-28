#!/bin/bash
# rr-build.sh <tree-name> <tag> [cells...]: release lib test binaries (profile tests), one per cell; bin/<tag>-<cell>.
# Cell = <sv|mvcc>.<table|offset>.<zero|undo|redo>. Target dir per tree+cell, removed after the copy.
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128; E=$R/evidence; mkdir -p $E $R/bin
tree=$1; tag=$2; shift 2
cd $R/$tree
cells="$*"; [ -z "$cells" ] && cells="mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
for c in $cells; do
  IFS=. read v a l <<< "$c"; f=transaction-storage-optane
  [ $v = mvcc ] && f="$f,transaction-mvcc"; [ $a = offset ] && f="$f,transaction-address-offset"; [ $l != zero ] && f="$f,transaction-logging-$l"
  T=$R/target-$tree
  echo "$tag $c features=$f start $(date +%T)" >> $E/build-summary
  CARGO_TARGET_DIR=$T bash /mnt/nvme-scratch/shisoft/build-guard2.sh numactl --cpunodebind=1 --membind=1 nice -n 10 cargo test --release -j 24 -p wasmtime --lib --features $f --no-run --message-format json > $E/build-$tag-$c.json 2> $E/build-$tag-$c.log
  rc=$?
  exe=$(python3 -c "
import json
for l in open('$E/build-$tag-$c.json'):
    try: j=json.loads(l)
    except Exception: continue
    if j.get('reason')=='compiler-artifact' and j.get('executable') and j['target']['name']=='wasmtime': print(j['executable'])" | tail -1)
  echo "$tag $c rc=$rc exe=$exe end $(date +%T)" >> $E/build-summary
  [ $rc = 0 ] && cp "$exe" $R/bin/$tag-$c && (cd $R/bin && md5sum $tag-$c >> $E/binaries.md5)
  rm -f $E/build-$tag-$c.json
  :
done
rm -rf $R/target-$tree
echo "$tag done $(date +%T)" >> $E/build-summary
