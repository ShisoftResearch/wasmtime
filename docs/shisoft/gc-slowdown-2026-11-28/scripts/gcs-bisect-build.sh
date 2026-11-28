#!/bin/bash
# gcs-bisect-build.sh <commit...>: build sv-table-zero lib test binaries of main-line commits (base f0ab1d38fb + reverse patch) with the bisect probe test.
R=/mnt/nvme-scratch/shisoft/gc-slowdown-20261128
. $R/gcs-feats.sh
[ -d $R/base ] || cp -a /mnt/nvme-scratch/shisoft/matrix-harness-20261128/wasmtime $R/base
for c in "$@"; do
  rsync -rlc --delete --exclude target $R/base/ $R/bisect/
  cd $R/bisect
  if [ $c != f0ab1d38fb ]; then git apply $R/patches/$c.patch || { echo "$c: PATCH FAILED"; continue; }; fi
  cp $R/gcs_bisect_probe_tests.rs crates/wasmtime/src/runtime/transaction/
  printf '#[cfg(all(test, target_os = "linux", feature = "transaction-storage-optane", feature = "cranelift", feature = "gc", feature = "wat"))]\nmod gcs_bisect_probe_tests;\n' >> crates/wasmtime/src/runtime/transaction/mod.rs
  echo $c > MATRIX_REVISION
  bash $R/gcs-build.sh $R/bisect $R/target-bisect $R/bin/gcs-bis-$c-sv-table-zero $(feats sv table zero) && echo "$c: built"
done
