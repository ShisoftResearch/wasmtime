#!/bin/sh
set -eu
cd "$(dirname "$0")"
trap 'rm -f ./probe-tests ./probe-bin' EXIT
set -x
rustc --version
rustfmt --check probe.rs
compile() {
    rustc --edition=2024 --cfg 'feature="comparison"' \
      --cfg 'feature="encoding-whole"' --cfg 'feature="encoding-delta"' "$@"
}
compile -D warnings --test probe.rs -o probe-tests
./probe-tests --nocapture --test-threads=1
compile -A dead_code probe.rs -o probe-bin
./probe-bin
