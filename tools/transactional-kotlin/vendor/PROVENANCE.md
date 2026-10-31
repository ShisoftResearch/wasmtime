# Vendored transactional Wasm tooling

The five crates under `wasm-tools/crates` are source snapshots from
`wasm-tools-transaction` commit `048b5f89b4a1801ce24a7c2b470cc15d48d9ec2c`.
They implement this project's experimental transaction binary/text encodings,
including the `pglobal` extension. Registry releases are not substitutes.

Source files and README files are preserved. Crate manifests are adapted to
the standalone workspace: upstream development dependencies, benches, and
external test harness declarations are omitted. Upstream licensing files are
retained in `wasm-tools`. The enclosing package has its own license file.

Updating this snapshot is an explicit compatibility change. Run the Kotlin
rewriter regressions, reference-interpreter contract, and Wasmtime execution
tests before distributing an updated toolchain. No external checkout is used
when building an extracted archive.
