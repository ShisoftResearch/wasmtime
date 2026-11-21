#!/usr/bin/env bash
# Recompiles every example with the two locally installed nightlies.
# Usage: ./run.sh   (files with a `reject` cfg are also compiled with --cfg reject and must fail)
cd "$(dirname "$0")"; out=$(mktemp -d)
for tc in nightly-2026-04-03 nightly-2026-09-02; do
  for f in *.rs; do
    rustup run $tc rustc --edition 2024 -O -o $out/bin $f >/dev/null 2>&1; echo "$tc $f rc=$?"
    if grep -q 'cfg(reject)\|cfg(not_implied)' $f; then
      c=$(grep -o 'cfg(\(reject\|not_implied\))' $f | head -1 | sed 's/cfg(\(.*\))/\1/')
      rustup run $tc rustc --edition 2024 -O --cfg $c -o $out/bin $f >/dev/null 2>&1; echo "$tc $f --cfg $c rc=$? (expected 1)"
    fi
  done
done
