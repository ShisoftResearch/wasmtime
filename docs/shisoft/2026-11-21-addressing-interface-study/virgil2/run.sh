#!/usr/bin/env bash
# Rebuilds the Virgil examples with the stable Aeneas of the local checkout and prints the evidence.
V=${V3C:-/home/shisoft/Dropbox/Code/Research/virgil/bin/stable/x86-64-linux/Aeneas}
cd "$(dirname "$0")"; O=$(mktemp -d); strip() { sed 's/\x1b\[[0-9;]*m//g'; }
SHARED="Sig.v3 a/State.v3 a/Pipeline.v3 a/Conformance.v3 a/Main.v3"
TABLE="$SHARED a/ModeTable.v3 a/NoCommitStaging.v3"; OFFSET="$SHARED a/ModeOffset.v3"
calls() { $V -target=x86-64-linux -output=$O "$@" 2>&1 | strip | awk '/^Mach Optimized SSA/{p=1} p' | grep CallAddress | grep -o "(@[0-9]*[^,[]*" | sed 's/(@[0-9]*//; s/=#&/direct /; s/^$/INDIRECT/' | sort | uniq -c | awk '{printf "   %s %s;", $2, $3} END{print ""}'; }
echo "# A: run"; $V -run $TABLE 5; echo "table exit=$?"; $V -run $OFFSET 5; echo "offset exit=$?"
for m in "$TABLE" "$OFFSET"; do for opt in "-O2" "-O3" "-O2 -inline=Addr*.*"; do echo "# A [$opt] $(echo $m | grep -o 'Mode[A-Za-z]*')"; calls $opt -print-ssa=CommitPipeline.commit $m; done; done
echo "# A: folded facts"; $V -target=x86-64-linux -O2 -output=$O -print-ssa='GcControl.*' $OFFSET 2>&1 | strip | grep "^Mach Optimized\|ret "
echo "# A: dead code (table)"; $V -target=x86-64-linux -O2 -output=$O -print-dead-code $TABLE 2>&1 | strip | grep "^dead"
echo "# B: both modes in one program"; $V -run Sig.v3 b/StateG.v3 b/Modes.v3 b/Main.v3 5; echo "exit=$?"
for opt in "-O2" "-O2 -inline=*Mode.*,NoCommitStaging.*"; do echo "# B [$opt]"; calls $opt -print-ssa='CommitPipelineG.*' Sig.v3 b/StateG.v3 b/Modes.v3 b/Main.v3; done
echo "# B: offset only, dead"; $V -target=x86-64-linux -O2 -output=$O -print-dead-code Sig.v3 b/StateG.v3 b/Modes.v3 b/MainOffsetOnly.v3 2>&1 | strip | grep -i "^dead.*\(table\|NoCommit\)"
echo "# layout"; $V -target=x86-64-linux -O2 -output=$O -print-mach-fields Layout.v3 2>&1 | strip | grep -A4 "^class Holder"
rm -rf $O
