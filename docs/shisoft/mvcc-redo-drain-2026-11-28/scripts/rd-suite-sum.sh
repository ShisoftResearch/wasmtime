#!/bin/bash
# rd-suite-sum.sh <tip> <row>: the summary lines of rd-libsuite.sh for a row whose run finished without its loop
# (the loop was stopped when the Selene protocol changed; the row's cargo run itself completed). secs unknown.
R=/mnt/nvme-scratch/shisoft/mvcc-redo-drain-20261128; E=$R/evidence/suite; tip=$1; row=$2
echo "suite $tip $row rc=? base_tests=$(grep -c ": test$" $E/base-$row.list) base_ignored=$(cat $E/base-$row.ignored) tip_tests=$(grep -c ": test$" $E/$tip-$row.list) $(grep -E "^test result" $E/$tip-$row.log | tail -1) secs=?" >> $E/summary
diff <(grep ": test$" $E/base-$row.list | sort) <(grep ": test$" $E/$tip-$row.list | sort) | grep "^[<>]" | sed "s/^/  LISTDIFF $row /" >> $E/summary
grep -E "^    [a-z_0-9:]+$" $E/$tip-$row.log | sort -u | sed "s/^/  FAILED /" >> $E/summary
grep -c "^warning" $E/$tip-$row.log | sed "s/^/  warnings-tip $row /" >> $E/summary
rm -rf $R/tmp/s-$row $R/t-$row
