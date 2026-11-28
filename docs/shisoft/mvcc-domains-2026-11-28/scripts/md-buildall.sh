#!/bin/bash
# md-buildall.sh <cells...>: base and c1 release binaries per cell (shared target dir per cell).
R=/mnt/nvme-scratch/shisoft/mvcc-domains-20261128
for c in "$@"; do bash $R/md-build.sh base base $c; bash $R/md-build.sh c1 c1 $c; done
