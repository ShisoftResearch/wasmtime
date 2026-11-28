#!/bin/bash
# lf-ab-all.sh <label> <base> <base2> <work>...: Zero A/B of the offset-read-cost harness (from n2-ab-all.sh, full mode):
# cold 3 batches x 20 rounds (offset mvcc table); warm 3 x 6 rounds (offset mvcc: 5 cases; table: scalar_cast), pooled.
# <base2> is a byte copy of <base> (A/A control). Every batch runs under timing-guard.sh (TIMING.lock, node 0 idle).
R0=/mnt/nvme-scratch/shisoft/logging-fairness-20261128; S=$R0/scripts; L=$1; B0=$2; B2=$3; shift 3; WS=("$@")
A=$R0/evidence/ab-$L; mkdir -p $A; T=("$B0" "$B2" "${WS[@]}")
G="bash /mnt/nvme-scratch/shisoft/timing-guard.sh logging-fairness"
for b in 1 2 3; do
  $G bash $S/lf-ab.sh $L/cold$b 20 "offset mvcc table" "cold_transactions" "${T[@]}"
  $G bash $S/lf-ab.sh $L/warm$b 6 "offset mvcc" "scalar_precast scalar_cast alias round_robin array_scalar" "${T[@]}"
  $G bash $S/lf-ab.sh $L/warmt$b 6 "table" "scalar_cast" "${T[@]}"
done
python3 $S/lf-ab-mat.py $(IFS=,; echo "${T[*]}") $A/cold* $A/warm* > $A/matrix.txt
python3 $S/lf-ab-table.py $A/matrix.txt > $A/table.txt
echo ALLDONE >> $A/matrix.txt
