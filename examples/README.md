# Examples of the `wasmtime` API

This directory contains a number of examples of using the `wasmtime` API from
different languages.

Most examples are available in Rust, C, and C++, using the `wasmtime` crate or the 
[C/C++ embedding API](https://docs.wasmtime.dev/c-api/). Examples are accompanied by a
`*.wat` file which is the wasm input, or a Rust project in a `wasm` folder which
is the source code for the original wasm file.

Rust examples can be executed with `cargo run --example $name`. C and C++ examples
can be built with `cmake -B build -S examples` followed by `cmake --build build`
to build all examples, or `cmake --build build --target wasmtime-$name` to build
a single one, where for C `$name` is the basename of the example, and for C++
it is `[basename]-cpp`. The resulting executable is placed in `build/`.
They can also be [built manually](https://docs.wasmtime.dev/c-api/).

For more information see the examples themselves!

## Transactional Storage (Research Branch)

The standalone Kotlin SDK, source frontend, rewriter, and example now live in
[`tools/transactional-kotlin`](../tools/transactional-kotlin/README.md).
That directory can be archived and built outside the Wasmtime checkout; the
examples here reuse its canonical SDK and frontend sources.

`transaction_storage.rs` creates or reopens a native transactional Wasm bank
using the public `Store::create_transaction_storage` and
`Store::open_transaction_storage` methods. Standard instantiation automatically
binds durable roots and module-defined function identities.

Persistent roots now use `pglobal`; `tglobal` is transactional but volatile.
Both use `tglobal.get` and `tglobal.set`. Kotlin uses `@TxnPersistent` for
persistent properties and `@TxnGlobal` for volatile transactional properties.
The latter is a distinct annotation, not an alias. See
[transactional globals](../docs/shisoft/transactional-globals.md).

```sh
cargo run --offline --features transaction --example transaction_storage -- create /tmp/twasm-bank-demo
cargo run --offline --features transaction --example transaction_storage -- open /tmp/twasm-bank-demo
```

Use a fresh directory for the first command. Each run commits a withdrawal,
checks abort rollback, and verifies account aliases. Repeating `create` refuses
existing storage. The second command must resume at the previously committed
balance, not rerun the bank initializer.

This prototype requires exact module bytes on reopen. The host enables
`Config::retain_wasm_bytecode(true)` without guest-debug instrumentation or the
`debug` crate feature. It supports one module instance per Store and requires exclusive
file access. It does not provide schema migration or power-loss certification;
after a setup I/O error, discard the Store and inspect partial files.

## Transactional Object Benchmarks (Research Branch)

`transaction_benchmark.rs` measures typed host/Wasm calls, empty transaction
boundaries, ordinary-GC and native transactional reads/writes, abort rollback,
and two-object graph publication. Native cases run in memory and through the
public checked file-backed storage API. File-backed cases also time recovery
and recovered instantiation in a fresh Engine/Store.

```sh
cargo run --offline --release --features transaction --example transaction_benchmark -- 1000 3 100 > /tmp/txn-object-single.jsonl
cargo run --offline --release --features transaction,transaction-mvcc --example transaction_benchmark -- 1000 3 100 > /tmp/txn-object-mvcc.jsonl
```

Arguments are measured calls, repetitions, and warmup calls. Output is JSONL;
require the final `complete` record and a successful exit. Debug builds are
labelled `debug-probe`, not release measurements. Each sample validates final
balance, return values, and aliases after GC; recovered cases additionally
validate another committed write and abort. Guest debugging is never enabled.

These are single-worker batch averages, not per-operation latency percentiles
or concurrency scalability results. Compilation, startup, warmup, validation,
and explicit post-sample GC are outside call timing; ordinary allocation can
still trigger GC inside the timed sample. Storage is created under the system
temporary directory, so filesystem/device choice matters. Publication replaces
a root with a new account/bank pair, not an arbitrarily large graph. Persistent
history collection is not measured. Use `scripts/transaction-cc-bench.py` for
the separate granule-level contention matrix; do not pool its results with the
native-object samples.

## Transactional Kotlin Concurrency Tests (Research Branch)

`transaction-kotlin/concurrency-test` contains annotated-root counter and
scalar/array/reference workloads. `tests/transaction_deuce_concurrency.rs` runs
them on real OS threads, with separate Stores sharing one internal test runtime.
It checks cross-Store handoff, forced conflicts, explicit aborts, lost updates,
and retained aliases after GC. Setup is serialized, not whole transactions.

Build both Kotlin executable modes with the example Gradle project, then follow
[the concurrency report](../reports/deuce-stm-assessment/concurrency-report.md)
for the environment variables and test command. Native/host controls run with:

```sh
cargo test --offline --release --features transaction --test transaction_deuce_concurrency
```

The Kotlin artifact-dependent test is ignored by default. The full default/MVCC
matrix passes with both collectors and both Kotlin build modes, including all
40,000 updates per stress case. Native regressions cover initializer children,
cross-Store MVCC identity and record installation before commit ownership release.
This is correctness testing, not a scalability benchmark. Shared root binding
uses an internal test helper, not the exclusive public create/open storage API.
