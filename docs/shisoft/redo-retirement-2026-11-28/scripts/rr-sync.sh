#!/bin/bash
# rr-sync.sh <tree-name> [git-rev]: sync to Selene R/<tree-name> (no docs/, only the offset-read-cost experiment).
# With a rev: git archive of that rev into a fresh dir; else the worktree (rsync -rlc).
set -e
W=/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/redo-retire-2026-11-28
R=/mnt/nvme-scratch/shisoft/redo-retire-20261128
name=$1; rev=$2
ssh 192.168.89.253 "mkdir -p $R/$name $R/bin $R/evidence && ln -sfn /mnt/nvme-scratch/shisoft/cfg-shared2/wasm-tools-transaction $R/wasm-tools-transaction"
if [ -n "$rev" ]; then
  git -C $W archive --format=tar $rev -- . ':!docs' ':!experiments' | gzip -1 | ssh 192.168.89.253 "cd $R/$name && tar xzf -"
  git -C $W archive --format=tar $rev experiments/transaction-components/offset-read-cost | gzip -1 | ssh 192.168.89.253 "cd $R/$name && tar xzf -"
else
  rsync -rlcz --delete --exclude target --exclude .git --exclude /docs \
    --include '/experiments/' --include '/experiments/transaction-components/' \
    --include '/experiments/transaction-components/offset-read-cost/***' --exclude '/experiments/**' \
    --exclude '.worktrees' $W/ 192.168.89.253:$R/$name/
fi
if [ -n "$rev" ]; then r=$(git -C $W rev-parse $rev); else r="$(git -C $W rev-parse HEAD)+worktree"; fi
ssh 192.168.89.253 "echo $r > $R/$name/MATRIX_REVISION"
