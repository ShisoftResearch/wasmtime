#!/bin/bash
# la-mktree.sh <commit> <name> [<from-name> <from-commit>]  (run in the repository; host $LA_HOST, default Selene)
# `git archive` <commit> into $LA_ROOT/t/<name>, without docs/ and reports/ (0.5 GB of evidence, no build input),
# with the sibling symlink wasm-tools-transaction -> the shared cfg-shared2 checkout (never deleted), and
# $LA_ROOT/t/<name>.COMMIT holding the full hash.
# With <from-name> <from-commit> (an existing tree of <from-commit>), the remote tree is a copy of that tree plus an
# archive of only the paths that differ (deleted paths removed), which is much faster over the slow link.
# <from-name> = <name> only verifies. Either way the result is verified: every regular file's git blob hash (git hash-object on the host) must equal
# `git ls-tree -r <commit>`, and no extra files may exist. Mismatch -> exit 1.
set -eu
c=$1; n=$2; from=${3:-}; fromc=${4:-}; h=${LA_HOST:-192.168.89.253}; R=${LA_ROOT:-/mnt/nvme-scratch/shisoft/layout-attr-20261128}
full=$(git rev-parse "$c^{commit}"); X=(-- . ':(exclude)docs' ':(exclude)reports')
if [ "$from" = "$n" ]; then :  # verify only
else ssh $h "mkdir -p $R/t && ln -sfn /mnt/nvme-scratch/shisoft/cfg-shared2/wasm-tools-transaction $R/t/wasm-tools-transaction && rm -rf $R/t/$n"; fi
if [ "$from" = "$n" ]; then :
elif [ -z "$from" ]; then
  ssh $h "mkdir $R/t/$n"
  git archive "$full" "${X[@]}" | gzip -1 | ssh $h "tar -xz -C $R/t/$n"
else
  ssh $h "cp -a $R/t/$from $R/t/$n"
  mapfile -t del < <(git diff --name-only --no-renames --diff-filter=D "$fromc" "$full" | grep -v -E '^(docs|reports)/' || true)
  mapfile -t chg < <(git diff --name-only --no-renames --diff-filter=d "$fromc" "$full" | grep -v -E '^(docs|reports)/' || true)
  if [ ${#del[@]} -gt 0 ]; then printf '%s\0' "${del[@]}" | ssh $h "cd $R/t/$n && xargs -0 rm -f"; fi
  if [ ${#chg[@]} -gt 0 ]; then git archive "$full" -- "${chg[@]}" | gzip -1 | ssh $h "tar -xz -C $R/t/$n"; fi
fi
# verify (regular files and symlinks; gitlinks/submodules are not archived)
exp=$(mktemp); got=$(mktemp)
git ls-tree -r "$full" | grep -v -P '\t(docs|reports)/' | awk '$2 == "blob" {print $3 "\t" substr($0, index($0, "\t") + 1)}' | sort -k2 > $exp
ssh $h "cd $R/t/$n && find . -type f -o -type l | sed 's|^\./||' | sort > ../$n.files && \
  while IFS= read -r f; do if [ -L \"\$f\" ]; then printf '%s\t%s\n' \"\$(printf %s \"\$(readlink \"\$f\")\" | git hash-object --stdin)\" \"\$f\"; \
  else printf '%s\t%s\n' \"\$(git hash-object \"\$f\")\" \"\$f\"; fi; done < ../$n.files" | sort -k2 > $got
if cmp -s $exp $got; then echo "$n: verified $(wc -l < $exp) files = $full"; ssh $h "echo $full > $R/t/$n.COMMIT"; rm -f $exp $got
else echo "$n: MISMATCH ($exp vs $got)"; diff $exp $got | head; exit 1; fi
