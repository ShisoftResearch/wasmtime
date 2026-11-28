#!/bin/bash
# os-ab4.sh: per-change-set Zero A/B: main line, instrumentation, S1, tip; 6 rounds in two guarded batches of 3.
cd /mnt/nvme-scratch/shisoft/obj-scaling-20261128
while pgrep -f "os-ab.sh build inst" > /dev/null; do sleep 10; done
[ -x ab-bin/inst-table ] || bash os-ab.sh build inst
bash os-ab.sh build s1t
ABDIR=ab4 ROUND0=0 bash /mnt/nvme-scratch/shisoft/timing-guard.sh obj-scaling bash os-ab.sh run 3 base inst s1t wt2
ABDIR=ab4 ROUND0=3 bash /mnt/nvme-scratch/shisoft/timing-guard.sh obj-scaling bash os-ab.sh run 3 base inst s1t wt2
