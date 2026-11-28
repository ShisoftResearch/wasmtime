#!/bin/bash
# gcs-ab-all.sh (n1s-ab-all.sh; each batch under timing-guard2.sh) <label> <base> <base2> <work>...: cold 3 batches x 20
# rounds (offset mvcc table); warm 3 x 6 rounds (offset mvcc: scalar_precast scalar_cast alias round_robin array_scalar;
# table: scalar_cast), pooled. <base2> is the byte copy of <base> (A/A control).
R0=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128; S=$R0; L=$1; B0=$2; B2=$3; shift 3; WS=("$@")
A=$R0/evidence/ab-$L; mkdir -p $A; T=("$B0" "$B2" "${WS[@]}"); G=/mnt/nvme-scratch/shisoft/timing-guard3.sh
grep -q BUILT $R0/evidence/ab-build/summary || { echo "harness build missing" >> $A/idle.log; exit 1; }
batch() { echo "$(date +%T) batch $1 queued" >> $A/idle.log; shift; bash $G gc-slowdown bash $S/gcs-ab.sh "$@" 2>> $A/idle.log; }
for b in 1 2 3; do
  batch cold$b $L/cold$b 20 "offset mvcc table" "cold_transactions" "${T[@]}"
  batch warm$b $L/warm$b 6 "offset mvcc" "scalar_precast scalar_cast alias round_robin array_scalar" "${T[@]}"
  batch warmt$b $L/warmt$b 6 "table" "scalar_cast" "${T[@]}"
done
python3 $S/gcs-ab-mat.py $(IFS=,; echo "${T[*]}") $A/cold* $A/warm* > $A/matrix.txt
python3 $S/gcs-ab-table.py $A/matrix.txt > $A/table.txt
echo ALLDONE >> $A/matrix.txt
