#!/bin/bash
# rd-mx.sh build | run <tree> <workers> <rep>: the comparison-matrix harness (scripts/transaction-matrix-bench.py of
# main f0ab1d38fb) on the MVCC Redo object cells: mxmain = f0ab1d38fb, mxc2 = this branch merged with it
# (e2c2e7ec75). Sustained disjoint writes, default 4096-block log, 1 s warmup + 10 s measure.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R
B="mvcc-table-redo-lockbased,mvcc-offset-redo-lockbased"
if [ $1 = build ]; then
  for t in mxmain mxc2; do
    bash /mnt/nvme-scratch/shisoft/build-guard.sh python3 $t/scripts/transaction-matrix-bench.py build --builds $B \
      --tree $R/$t --target-dir $R/target-mx --bin-dir $R/bin-$t --jobs 24 > tmp/mx-build-$t.log 2>&1
    echo "mx build $t rc=$?" >> evidence/mx/summary
  done
  rm -rf $R/target-mx; exit 0
fi
t=$2; w=$3; rep=$4; mkdir -p evidence/mx
python3 $t/scripts/transaction-matrix-bench.py run --builds $B --data-kinds object --workloads disjoint-writes \
  --read-ratios 0 --gc off --workers $w --repetitions 1 --rep-offset $rep --warmup-ms 1000 --measure-ms 10000 \
  --bin-dir $R/bin-$t --results evidence/mx/$t.jsonl \
  --pmem-dir /mnt/wasmtime-optane-gc/wasmtime-dcpmm/redo-drain-mx --remove-pmem-dir > tmp/mx-run-$t-w$w-r$rep.log 2>&1
echo "mx run $t w=$w rep=$rep rc=$? $(date +%T)" >> evidence/mx/summary
