#!/bin/bash
# lc27-sync.sh: full re-sync of the worktree (git archive of HEAD + working-tree changes) to Selene, rsync -rlc.
set -e
W=/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/logging-cost-model-2026-11-27
R=/mnt/nvme-scratch/shisoft/logging-cost-20261127
ssh 192.168.89.253 "mkdir -p $R/wasmtime $R/bin $R/evidence && ln -sfn /mnt/nvme-scratch/shisoft/cfg-shared2/wasm-tools-transaction $R/wasm-tools-transaction"
rsync -rlc --delete --exclude target --exclude .git --exclude /docs --exclude '.worktrees' $W/ 192.168.89.253:$R/wasmtime/
