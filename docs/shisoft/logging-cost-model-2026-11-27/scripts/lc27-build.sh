#!/bin/bash
# lc27-build.sh [cells...]: release lib test binaries for the logging cost model, one per cell
# (<sv|mvcc>.<table|offset>.<zero|undo|redo>), sequential, -j 16, nice; binaries -> bin/lc-<cell>, md5 in evidence/binaries.md5.
R=/mnt/nvme-scratch/shisoft/logging-cost-20261127; E=$R/evidence; mkdir -p $E $R/bin
export CARGO_TARGET_DIR=$R/target
cd $R/wasmtime
cells="$*"; [ -z "$cells" ] && cells="sv.table.zero sv.table.undo sv.table.redo sv.offset.zero sv.offset.undo sv.offset.redo mvcc.table.zero mvcc.table.undo mvcc.table.redo mvcc.offset.zero mvcc.offset.undo mvcc.offset.redo"
for c in $cells; do
  IFS=. read v a l <<< "$c"; f=transaction-storage-optane
  [ $v = mvcc ] && f="$f,transaction-mvcc"; [ $a = offset ] && f="$f,transaction-address-offset"; [ $l != zero ] && f="$f,transaction-logging-$l"
  echo "$c features=$f start $(date +%T)" >> $E/build-summary
  nice -n 10 cargo test --release -j ${JOBS:-16} -p wasmtime --lib --features $f --no-run --message-format json > $E/build-$c.json 2> $E/build-$c.log
  rc=$?
  exe=$(python3 -c "
import json
for l in open('$E/build-$c.json'):
    try: j=json.loads(l)
    except Exception: continue
    if j.get('reason')=='compiler-artifact' and j.get('executable') and j['target']['name']=='wasmtime': print(j['executable'])" | tail -1)
  echo "$c rc=$rc exe=$exe end $(date +%T)" >> $E/build-summary
  [ $rc = 0 ] && cp "$exe" $R/bin/lc-$c && (cd $R/bin && md5sum lc-$c >> $E/binaries.md5)
  rm -f $E/build-$c.json
done
echo "done $(date +%T)" >> $E/build-summary
