# gcs-feats.sh: source; feats <vis> <addr> <log> [cc] prints the comma-free feature list of one matrix build
BASE="anyhow async backtrace cache gc gc-copying gc-drc gc-null wat profiling parallel-compilation cranelift pooling-allocator demangle addr2line coredump debug-builtins runtime component-model component-model-async threads stack-switching std debug compile-time-builtins wit-parser transaction-gc-retained"
feats() {
  local v=$1 a=$2 l=$3 c=${4:-lockbased} out="$BASE"
  case $c in lockbased) out+=" transaction-cc-lockbased";; optimistic) out+=" transaction-cc-optimistic-validation";; timestamp) out+=" transaction-cc-timestamp-ordering";; wound-wait) out+=" transaction-cc-wound-wait";; esac
  [ $v = mvcc ] && out+=" transaction-mvcc"
  [ $a = offset ] && out+=" transaction-address-offset"
  [ $l = undo ] && out+=" transaction-logging-undo"
  [ $l = redo ] && out+=" transaction-logging-redo"
  echo "$out transaction-storage-optane"
}
