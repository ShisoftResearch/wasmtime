#!/usr/bin/env bash
set -uo pipefail

assessment_dir="$(cd "$(dirname "$0")" && pwd)"
workspace="$(cd "$assessment_dir/../.." && pwd)"
cd "$workspace"
baseline_tools="${DEUCE_BASELINE_TOOLS:-/tmp/deuce-baseline-tools}"
baseline_java="${DEUCE_BASELINE_JAVA_HOME:-$baseline_tools/jdk8u504-b01}"
kotlin_java="${DEUCE_KOTLIN_JAVA_HOME:-/tmp/transaction-jdk/usr/lib/jvm/java-25-openjdk-amd64}"
gradle="${DEUCE_GRADLE:-/tmp/transaction-gradle/gradle-9.5.1/bin/gradle}"
failed=0

JAVA_HOME="$kotlin_java" GRADLE_USER_HOME="${GRADLE_USER_HOME:-/tmp/transaction-gradle-home}" \
    "$gradle" -p "$assessment_dir/pilot" --offline --no-daemon \
    :workloads:compileDevelopmentExecutableKotlinWasmWasi :workloads:compileProductionExecutableKotlinWasmWasi \
    :bounds:compileDevelopmentExecutableKotlinWasmWasi :bounds:compileProductionExecutableKotlinWasmWasi \
    :index:compileDevelopmentExecutableKotlinWasmWasi :index:compileProductionExecutableKotlinWasmWasi \
    > "$assessment_dir/gradle-ledger.log" 2>&1 || exit 1

JAVA_HOME="$kotlin_java" GRADLE_USER_HOME="${GRADLE_USER_HOME:-/tmp/transaction-gradle-home}" \
    "$gradle" -p "$workspace/examples/transaction-kotlin" --offline --no-daemon \
    :concurrency-test:compileDevelopmentExecutableKotlinWasmWasi :concurrency-test:compileProductionExecutableKotlinWasmWasi \
    > "$assessment_dir/gradle-concurrency.log" 2>&1 || exit 1

for backend in norec tl2 tl2cm lsa; do
    JAVA_HOME="$baseline_java" PATH="$baseline_java/bin:$PATH" \
        "$baseline_java/bin/java" -cp "$baseline_tools/*:$assessment_dir/upstream/lib/junit.jar" \
        org.apache.tools.ant.Main -f "$assessment_dir/baseline.xml" \
        -Dbaseline.tools="$baseline_tools" -Dprofile="$backend" all-inventory backend-index \
        > "$assessment_dir/baseline-$backend.log" 2>&1 || failed=1
done

for profile in default mvcc; do
    features=transaction
    if [[ "$profile" == mvcc ]]; then features=transaction,transaction-mvcc; fi
    for mode in development production; do
        TWASM_DEUCE_CONCURRENCY_WASM="$workspace/examples/transaction-kotlin/concurrency-test/build/compileSync/wasmWasi/main/${mode}Executable/kotlin/transaction-kotlin-concurrency-test.wasm" \
        TWASM_DEUCE_RESULTS="$assessment_dir/results-concurrency-$profile-$mode.json" TWASM_DEUCE_CONCURRENCY_ROUNDS=10000 \
            cargo test --offline --release --features "$features" --test transaction_deuce_concurrency -- --include-ignored --nocapture \
            > "$assessment_dir/concurrency-$profile-$mode.log" 2>&1 || failed=1
        TWASM_DEUCE_PILOT_WASM="$assessment_dir/pilot/workloads/build/compileSync/wasmWasi/main/${mode}Executable/kotlin/deuce-kotlin-pilot-workloads.wasm" \
        TWASM_DEUCE_RESULTS="$assessment_dir/results-$profile-$mode.json" \
            cargo test --offline --release --features "$features" --test transaction_deuce_pilot deuce_semantic_pilot -- --ignored --nocapture \
            > "$assessment_dir/ledger-$profile-$mode.log" 2>&1 || failed=1
        for kind in bounds bounds-ordinary index; do
            if [[ "$kind" == bounds-ordinary && "$profile" == mvcc ]]; then continue; fi
            project="${kind%%-*}"
            TWASM_DEUCE_PROBE_WASM="$assessment_dir/pilot/$project/build/compileSync/wasmWasi/main/${mode}Executable/kotlin/deuce-kotlin-pilot-$project.wasm" \
            TWASM_DEUCE_PROBE_KIND="$kind" TWASM_DEUCE_RESULTS="$assessment_dir/results-$kind-$profile-$mode.json" \
                cargo test --offline --release --features "$features" --test transaction_deuce_pilot deuce_remaining_probe -- --ignored --nocapture \
                > "$assessment_dir/ledger-$kind-$profile-$mode.log" 2>&1 || failed=1
        done
    done
done

cargo test --offline --features transaction --test transaction_deuce_pilot deuce_case_manifest \
    > "$assessment_dir/ledger-manifest-validation.log" 2>&1 || failed=1
cargo test --offline -p wasmtime-transaction-tools \
    > "$assessment_dir/ledger-rewriter-validation.log" 2>&1 || failed=1
python3 "$assessment_dir/generate_ledger.py" || exit 1
python3 - "$assessment_dir/ledger.json" <<'PY' || failed=1
import json
import sys
ledger = json.load(open(sys.argv[1]))
if set(ledger["kotlin_summary"]) != {"passed"}:
    sys.exit(1)
if any(set(summary) != {"passed"} for summary in ledger["java_summary"].values()):
    sys.exit(1)
PY
exit "$failed"
