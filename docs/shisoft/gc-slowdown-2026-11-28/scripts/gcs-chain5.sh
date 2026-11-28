#!/bin/bash
# gcs-chain5.sh: after chain4, the 14-case Zero A/B: harness builds (base = f0ab1d38fb, fix), then 9 guarded batches.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
while pgrep -f gcs-chain4.sh >/dev/null; do sleep 10; done
ln -sfn $R/base $R/src-base; ln -sfn $R/wasmtime $R/src-fix
bash /mnt/nvme-scratch/shisoft/build-guard.sh bash $R/gcs-ab-build.sh base fix
echo "ab-build done"
bash $R/gcs-ab-all.sh final base aabase fix
echo "ab done"
