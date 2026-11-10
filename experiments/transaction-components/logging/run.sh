#!/bin/sh
set -eu
cd "$(dirname "$0")"
trap 'rm -f ./probe-tests ./probe-bin' EXIT
set -x
rustc --version
rustfmt --check probe.rs
rustc --edition=2021 -D warnings --test probe.rs -o probe-tests
./probe-tests --nocapture --test-threads=1
rustc --edition=2021 -A dead_code probe.rs -o probe-bin
./probe-bin
