#!/bin/bash
# rd-c3-prof.sh: once the c3 Redo binaries exist: wait-timer profiles at 16 and 8 workers, c3 against c1 and base.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; cd $R
until [ -x bin/c3-mvcc.table.redo ] && [ -x bin/c3-mvcc.offset.redo ]; do sleep 20; done
bash /mnt/nvme-scratch/shisoft/timing-guard2.sh redo-drain bash -c "
  bash rd-runs.sh profile c3 16 mvcc.table.redo mvcc.offset.redo; bash rd-runs.sh profile c1 16 mvcc.table.redo mvcc.offset.redo
  bash rd-runs.sh profile base 16 mvcc.table.redo mvcc.offset.redo; bash rd-runs.sh profile c3 8 mvcc.table.redo mvcc.offset.redo"
echo "c3 prof done $(date +%T)" >> evidence/runs.index
