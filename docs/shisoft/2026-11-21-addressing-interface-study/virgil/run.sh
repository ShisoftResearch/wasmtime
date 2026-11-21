#!/usr/bin/env bash
# Runs the Virgil examples with the stable Aeneas binary of the local checkout.
V=${V3C:-/home/shisoft/Dropbox/Code/Research/virgil/bin/stable/x86-64-linux/Aeneas}
cd "$(dirname "$0")"; out=$(mktemp -d); strip() { sed 's/\x1b\[[0-9;]*m//g'; }
ssa() { pat=$1; shift; $V -target=x86-64-linux -O2 -output=$out -print-ssa="$pat" "$@" 2>&1 | strip | awk '/^Mach Optimized SSA/{p=1} p' | grep "^Mach Optimized SSA\|Call\|IntEq<int>\|#1000"; }
$V -run Shared.v3 ModeTable.v3 5; echo "file-set/table exit=$?"; $V -run Shared.v3 ModeOffset.v3 5; echo "file-set/offset exit=$?"
ssa Shared.countPersistent Shared.v3 ModeOffset.v3
ssa State.count,Selected.count Dict.v3
ssa State.count Same.v3
ssa Cfg.count Virt.v3
$V -target=x86-64-linux -O2 -output=$out -redef-field=Cfg.useOffset=false -print-dead-code Virt.v3 2>&1 | strip | head
