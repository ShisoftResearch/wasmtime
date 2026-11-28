#!/bin/bash
# gcs-chain3.sh: after chain2, build plan D's 12 binaries of the unfixed main line (base = f0ab1d38fb) into bin-before.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
while pgrep -f gcs-chain2.sh >/dev/null; do sleep 10; done
echo f0ab1d38fb > $R/base/MATRIX_REVISION
bash /mnt/nvme-scratch/shisoft/build-guard.sh python3 $R/base/scripts/transaction-matrix-bench.py build --plan D \
  --tree $R/base --target-dir $R/target-bisect --bin-dir $R/bin-before --jobs 24
echo "before-build rc=$?"
