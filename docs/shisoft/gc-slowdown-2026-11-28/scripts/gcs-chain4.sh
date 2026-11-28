#!/bin/bash
# gcs-chain4.sh: after chain3: plan D after-builds (fix tree), sv-offset-undo profile binaries (head, fix), the reverted
# regression-test binary and its run, then the timing batches (profiles, plan D before, plan D after).
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; . $R/gcs-feats.sh
M="python3 $R/base/scripts/transaction-matrix-bench.py"
while pgrep -f gcs-chain3.sh >/dev/null; do sleep 10; done
bash /mnt/nvme-scratch/shisoft/build-guard.sh $M build --plan D --tree $R/wasmtime --target-dir $R/target --bin-dir $R/bin-after --jobs 24
echo "after-build rc=$?"
# head (f0ab1d38fb + the profile aid only)
rsync -rlc --delete --exclude target $R/base/ $R/bisect/
cp $R/wasmtime/crates/wasmtime/src/runtime/transaction/logging_cost_profile_tests.rs $R/bisect/crates/wasmtime/src/runtime/transaction/
bash $R/gcs-build.sh $R/bisect $R/target-bisect $R/bin/gcs-head-sv-offset-undo $(feats sv offset undo)
bash $R/gcs-b1.sh fix sv offset undo
# reverted skip condition with the fix's test and counter
rsync -rlc --delete --exclude target --exclude MATRIX_REVISION $R/wasmtime/ $R/bisect/
python3 $R/gcs-revert.py $R/bisect/crates/wasmtime/src/runtime/transaction/persist/publication_binding.rs
bash $R/gcs-build.sh $R/bisect $R/target-bisect $R/bin/gcs-revert-sv-table-zero $(feats sv table zero)
bash /mnt/nvme-scratch/shisoft/build-guard.sh numactl --cpunodebind=1 --membind=1 nice -n 10 \
  $R/bin/gcs-revert-sv-table-zero gc_after_commit_tests --test-threads=1 > $R/evidence/regress-revert-sv-table-zero.txt 2>&1
echo "revert regress rc=$? (expected nonzero)"
G="bash /mnt/nvme-scratch/shisoft/timing-guard2.sh gc-slowdown"
$G bash -c "for b in head fix; do bash $R/gcs-prof-inner.sh \$b sv-offset-undo; done"
echo "prof rc=$?"
for side in before after; do
  $G $M run --plan D --bin-dir $R/bin-$side --results $R/evidence/planD-$side.jsonl \
    --pmem-dir /mnt/wasmtime-optane-gc/wasmtime-dcpmm/gcs-D-$side --remove-pmem-dir --repetitions 5 > $R/evidence/planD-$side.log 2>&1
  echo "planD-$side rc=$?"
done
