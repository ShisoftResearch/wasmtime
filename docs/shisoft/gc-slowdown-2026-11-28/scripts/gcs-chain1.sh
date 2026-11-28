#!/bin/bash
# gcs-chain1.sh: after the head build, the bisect builds (one build at a time).
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
while pgrep -f "gcs-b1.sh head" >/dev/null; do sleep 10; done
bash $R/gcs-bisect-build.sh f0ab1d38fb e5541a4fb6 45cc58acab 783d4572e9 96fa85d3ad 9dbf63673c
