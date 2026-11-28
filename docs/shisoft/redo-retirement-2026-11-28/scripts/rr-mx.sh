#!/bin/bash
# rr-mx.sh build <tree> | run <tree> <workers> <rep>: the comparison-matrix harness (scripts/transaction-matrix-bench.py,
# each tree's own copy) on the MVCC Redo object cells. Sustained disjoint writes, default 4096-block log, 1 s + 10 s.
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128; cd $R; mkdir -p evidence/mx tmp
B="mvcc-table-redo-lockbased,mvcc-offset-redo-lockbased"
if [ $1 = build ]; then
  t=$2
  bash /mnt/nvme-scratch/shisoft/build-guard2.sh python3 $t/scripts/transaction-matrix-bench.py build --builds $B \
    --tree $R/$t --target-dir $R/target-mx-$t --bin-dir $R/bin-mx-$t --jobs 24 > tmp/mx-build-$t.log 2>&1
  echo "mx build $t rc=$? $(date +%T)" >> evidence/mx/summary
  rm -rf $R/target-mx-$t; exit 0
fi
t=$2; w=$3; rep=$4
python3 $t/scripts/transaction-matrix-bench.py run --builds $B --data-kinds object --workloads disjoint-writes \
  --read-ratios 0 --gc off --workers $w --repetitions 1 --rep-offset $rep --warmup-ms 1000 --measure-ms 10000 \
  --bin-dir $R/bin-mx-$t --results evidence/mx/$t.jsonl \
  --pmem-dir /mnt/wasmtime-optane-gc/wasmtime-dcpmm/rr-mx --remove-pmem-dir > tmp/mx-run-$t-w$w-r$rep.log 2>&1
echo "mx run $t w=$w rep=$rep rc=$? $(date +%T)" >> evidence/mx/summary
