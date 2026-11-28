#!/bin/bash
# gcs-b1.sh <tag> <vis> <addr> <log>: build one lib test binary of the gc-slowdown tree into bin/gcs-<tag>-<vis>-<addr>-<log>
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
. $R/gcs-feats.sh
bash $R/gcs-build.sh $R/wasmtime $R/target $R/bin/gcs-$1-$2-$3-$4 $(feats $2 $3 $4)
