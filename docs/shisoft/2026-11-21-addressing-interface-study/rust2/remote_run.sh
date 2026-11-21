#!/usr/bin/env bash
# Run on the build server inside the scratch dir holding rust/ and rust2/.
source ~/.cargo/env; out=$(mktemp -d)
c() { tc=$1; f=$2; shift 2; rustc +$tc --edition 2024 -O "$@" -o $out/bin $f >$out/log 2>&1; rc=$?; printf "%-20s %-34s %-28s rc=%d %s\n" "$tc" "$f" "$*" $rc "$([ $rc = 0 ] && $out/bin 2>&1 | tr '\n' ' ' || grep -m1 -E '^error' $out/log)"; }
echo "## v1 examples on the project nightly and on stable"
for f in rust/*.rs; do c nightly-2026-07-03 $f; c 1.100 $f; done
for f in rust/03b_where_not_implied_fail.rs; do c nightly-2026-07-03 $f --cfg not_implied; done
for f in rust/07a_assoc_const_bound.rs rust/07c_inline_const_rule.rs rust/09_negative_impls.rs rust/10_diagnostics.rs; do c nightly-2026-07-03 $f --cfg reject; done
echo "## rust2"
for tc in nightly-2026-07-03 1.95 1.100; do
  c $tc rust2/20_cfg_select.rs; c $tc rust2/20_cfg_select.rs --cfg offset --cfg cc_occ; c $tc rust2/20_cfg_select.rs --cfg cc_nowait --cfg cc_occ
  c $tc rust2/21_never.rs; c $tc rust2/21_never.rs --cfg gate
  c $tc rust2/22_selected_only_diag.rs; c $tc rust2/22_selected_only_diag.rs --cfg reject
  c $tc rust2/23_bundle_bound.rs; c $tc rust2/24_const_rule.rs; c $tc rust2/24_const_rule.rs --cfg reject
  c $tc rust2/26_ref_newtype.rs; c $tc rust2/27_target_shape.rs; c $tc rust2/27_target_shape.rs --cfg offset
done
echo "## diagnostics text (1.100)"; rustc +1.100 --edition 2024 --cfg reject -o $out/bin rust2/22_selected_only_diag.rs 2>&1 | grep -E "^error|= note|\^" | head -12
echo "## const move: identical code?"
for tc in nightly-2026-07-03 1.100; do
  rustc +$tc --edition 2024 -O -C codegen-units=1 --emit=obj -o $out/a.o rust2/25_const_move.rs; rustc +$tc --edition 2024 -O -C codegen-units=1 --cfg moved --emit=obj -o $out/b.o rust2/25_const_move.rs
  objdump -d --no-show-raw-insn $out/a.o | sed 's/_R[A-Za-z0-9_]*//g' | grep -v "file format" | md5sum; objdump -d --no-show-raw-insn $out/b.o | sed 's/_R[A-Za-z0-9_]*//g' | grep -v "file format" | md5sum
  objdump -d $out/a.o | awk '/<encode_seal>:/,/^$/' | md5sum;  objdump -d $out/b.o | awk '/<encode_seal>:/,/^$/' | md5sum
done
rm -rf $out
