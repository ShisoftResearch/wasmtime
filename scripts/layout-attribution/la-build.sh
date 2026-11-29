#!/bin/bash
# la-build.sh <name> <variant>...  (Selene; run under build-guard2.sh + numactl node 1)
# Builds the offset-read-cost harness of tree $LA_ROOT/t/<name> (a `git archive` copy, see la-mktree.sh) for each
# variant (offset | mvcc | table; all Zero) twice:
#  1. release (the harness profile: opt-level 3, CGU 16, no LTO), linked by la-cc.sh: unshuffled -s0 plus one
#     relink per seed in LA_SEEDS (default 1..10) -> $LA_ROOT/bin/<name>-<variant>-s<seed>;
#  2. coverage (RUSTFLAGS=-C instrument-coverage, same profile) with one added harness line that writes
#     Module::serialize() of the harness's own module to $LA_SERIALIZE when set (step 3, the guest code; the
#     harness's own Config and compile path; the coverage instrumentation of Cranelift does not change what
#     Cranelift emits) -> $LA_ROOT/bin/<name>-<variant>-cov. (Instrumented build scripts and proc macros run
#     during the build; LLVM_PROFILE_FILE sends their profiles into the target dir, not the source tree.) The tree's main.rs is restored afterwards.
# LA_STEPS (default "rel cov") selects the builds. Both target dirs are deleted at the end. Log: $LA_ROOT/ev/build/<name>.log.
set -u
R=${LA_ROOT:-/mnt/nvme-scratch/shisoft/layout-attr-20261128}; S=$(cd "$(dirname "$0")" && pwd)
name=$1; shift; VARIANTS="$*"; T=$R/t/$name; H=$T/experiments/transaction-components/offset-read-cost
export CARGO_INCREMENTAL=0 LA_SEEDS=${LA_SEEDS:-"1 2 3 4 5 6 7 8 9 10"}; unset RUSTUP_TOOLCHAIN RUSTFLAGS
L=$R/ev/build; mkdir -p $L $R/bin; log=$L/$name.log; J=${LA_JOBS:-24}
feat() { case $1 in table) echo "--no-default-features --features table" ;; mvcc) echo "--features mvcc" ;; offset) echo "" ;; *) echo BAD ;; esac; }
echo "$(date +%T) $name start variants=$VARIANTS seeds=$LA_SEEDS" >> $log
STEPS=${LA_STEPS:-rel cov}
for v in $VARIANTS; do
  case " $STEPS " in *" rel "*) ;; *) break ;; esac
  f=$(feat $v); [ "$f" = BAD ] && { echo "bad variant $v" >> $log; exit 2; }
  (cd $T && CARGO_TARGET_DIR=$R/tgt/$name-rel CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$S/la-cc.sh \
     LA_OUT=$R/bin LA_TAG=$name-$v cargo build --release --locked -j $J $f --manifest-path $H/Cargo.toml) >> $log 2>&1
  rc=$?; [ -x $R/bin/$name-$v-s0 ] || rc="$rc (no binary)"
  echo "$(date +%T) $name $v release rc=$rc" >> $log
done
case " $STEPS " in *" cov "*) docov=1 ;; *) docov=0 ;; esac
M=$H/src/main.rs; [ $docov = 1 ] && cp $M $R/t/$name.main.rs.orig
ANCHOR='    let module = Module::new(&engine, SOURCE)?;'
n=$(grep -cxF "$ANCHOR" $M)
if [ $docov = 0 ]; then :
elif [ "$n" != 1 ]; then echo "serialize anchor found $n times; no coverage build" >> $log; else
  python3 - "$M" "$ANCHOR" <<'EOF'
import sys; p, a = sys.argv[1], sys.argv[2]; s = open(p).read()
s = s.replace(a + '\n', a + '\n    if let Ok(p) = std::env::var("LA_SERIALIZE") { std::fs::write(p, module.serialize()?)?; }\n', 1)
open(p, 'w').write(s)
EOF
  for v in $VARIANTS; do
    f=$(feat $v)
    (cd $T && CARGO_TARGET_DIR=$R/tgt/$name-cov RUSTFLAGS="-C instrument-coverage" \
       LLVM_PROFILE_FILE=$R/tgt/$name-cov/buildrun-%p-%m.profraw \
       cargo build --release --locked -j $J $f --manifest-path $H/Cargo.toml) >> $log 2>&1
    rc=$?; echo "$(date +%T) $name $v coverage rc=$rc" >> $log
    [ $rc = 0 ] && cp $R/tgt/$name-cov/release/wasmtime-offset-read-cost $R/bin/$name-$v-cov
  done
  cp $R/t/$name.main.rs.orig $M
fi
rm -rf $R/tgt/$name-rel $R/tgt/$name-cov
(cd $R/bin && md5sum $name-*) > $L/$name.md5
echo "$(date +%T) $name BUILT" >> $log
