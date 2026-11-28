#!/bin/bash
# lf-patch-sync.sh <tree>: Selene tree <tree> = copy of base (${BASE_REV:-159d469c32}) + the worktree's diff
# against it (tracked and new files, docs excluded). Faster than rsync -c over the Dropbox tree.
set -e
W=/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/logging-fairness-2026-11-28
R=/mnt/nvme-scratch/shisoft/logging-fairness-20261128
T=${1:?tree}
S=$(dirname "$(readlink -f "$0")")
git -C $W add -N . >/dev/null
git -C $W diff --binary ${BASE_REV:-159d469c32} -- . ':!docs' > $S/$T.patch
ssh 192.168.89.253 "cd $R && rm -rf $T.new && cp -a ${BASE_TREE:-base} $T.new && rm -rf $T && mv $T.new $T"
scp -q $S/$T.patch 192.168.89.253:$R/$T.patch
ssh 192.168.89.253 "cd $R/$T && git apply --whitespace=nowarn ../$T.patch && echo applied \$(wc -l < ../$T.patch) patch lines"
rsync -rlc $S/lf-* 192.168.89.253:$R/scripts/
