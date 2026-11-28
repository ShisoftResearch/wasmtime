#!/bin/bash
# la-report.sh <label> <base> <tip> <runs-dir> <variants> [aa-tree]
# (Selene, under build-guard2.sh; after la-analyze.sh and la-run.py.) Statistics and the per-case verdict table of
# one pair into $LA_ROOT/ev/<label>/: stats.json, stats.md, verdict.json, verdict.md (the table plus the executed
# changed functions), and fndiff-hot.txt (la-fndiff.py of every executed changed function that is not imm-only).
set -u
R=${LA_ROOT:-/mnt/nvme-scratch/shisoft/layout-attr-20261128}; S=$(cd "$(dirname "$0")" && pwd)
lab=$1; base=$2; tip=$3; runs=$4; VS=$5; aa=${6:-}; E=$R/ev/$lab
AA=(); [ -n "$aa" ] && AA=(--aa $aa)
python3 $S/la-stats.py --base $base --tip $tip "${AA[@]}" --out $E/stats.json $runs > $E/stats.md
dis=""; jit=""
for v in $VS; do
  dis="$dis${dis:+,}$v=$E/dis-$v.json.gz"
  [ -s $E/jit-$v.json ] && jit="$jit${jit:+,}$v=$E/jit-$v.json"
done
# only cases with a coverage hot set of base or tip (the runs dir may hold more cases than this pair analyzed)
cases=$(python3 -c "
import json, os
ks = [k for k in json.load(open('$E/stats.json'))['cases'] if k.split()[0] in '$VS'.split()]
print(','.join(k for k in ks if any(os.path.exists('$E/cov/%s-%s-%s.hot.json' % (t, *k.split())) for t in ('$base', '$tip'))))")
python3 $S/la-verdict.py --dis "$dis" --stats $E/stats.json --covdir $E/cov --base $base --tip $tip --jit "$jit" \
  --cases "$cases" --json $E/verdict.json --show 60 > $E/verdict.md
: > $E/fndiff-hot.txt
for v in $VS; do
  python3 - "$E/verdict.json" "$v" > $E/fndiff-names-$v.txt <<'EOF'
import json, re, sys
rows = json.load(open(sys.argv[1])); names = set()
for r in rows:
    if r['case'].split()[0] == sys.argv[2]:
        names |= set(r['changed_hot']) - set(r['changed_hot_imm_only'])
        names |= set(r['changed_maybe'])
for n in sorted(names): print('^' + re.escape(n) + '$')
EOF
  if [ -s $E/fndiff-names-$v.txt ]; then
    echo "##### $v" >> $E/fndiff-hot.txt
    python3 $S/la-fndiff.py $E/dis-$v.json.gz "$(paste -sd'|' $E/fndiff-names-$v.txt)" --diff --max 200 >> $E/fndiff-hot.txt
  fi
done
echo "$(date +%T) reported" >> $E/analyze.log
