#!/bin/bash
# os-attr.sh: attribute the MVCC differences of the sweep: base, inst (timers only), s1, g5, fin, interleaved per rep.
cd /mnt/nvme-scratch/shisoft/obj-scaling-20261128
run1() { bash os-runs.sh one $1 $2 $3 T-$1-$2-w$3-r$4; }
for r in 101 102 103 104 105; do
  for t in base inst s1 g5 fin; do run1 $t mvcc.table.undo 4 $r; run1 $t mvcc.table.zero 1 $r; run1 $t mvcc.table.redo 1 $r; done
done
