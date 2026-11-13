# Final review and scope

Runtime and benchmark source: `7d49e789a34ba2651419104555022a47894ae12b`.
Control: `71e68482ebf84dc7ee2631ebf7ae90e59a0b024a`.

Astra independently reviewed the final receipts and raw outputs and returned
**GO for correctness and the measured tradeoff**. The review verified source/log
hashes for both model batches, benchmark binary/output hashes, native-output
contracts, paired arithmetic, headline ranges and these counts:

- 10,455 passing invocations = 10,386 qualification + 33 policy helpers/MVCC
  selections + 36 native policy mechanisms; zero failures, 98 existing ignored
  subprocess-entry invocations.
- 104 expected TLC outcomes = 25 exhaustive safe + 45 negative controls +
  34 reachability witnesses. Finite component checks are not full-runtime,
  hardware-memory-ordering, persistence or liveness proofs.
- 324/324 final benchmark processes pass the graph, value, alias, commit,
  collection and reopening contracts.

The review required the summary to state the remaining regressions explicitly.
All nine single-version mixed-alias cohorts remain 15.2–21.2% slower than the
previous table reader, improved from 40–49% in the first campaign. Single-version
first-alias calls remain 17.4–47.7% slower. MVCC mixed-alias cohorts improve
7.0–29.7%. Warm scalar ratios are 0.248–0.272; update ratios are 0.987–1.024.
The summary includes these findings. No further runtime fix was justified by
this read-only review.

Do not attribute the remaining regression solely to polls or initial setup.
Backoff prevents repeated cold recertification within that transaction, but
polls, eligibility checks and authority stamping continue on the fallback path.
Cold first-alias calls can select/pin multiple distinct objects, and a new
transaction resets backoff. These are plausible contributors, not a measured
cost decomposition or a proof that the remaining overhead is unavoidable.

Formatting: the targeted rustfmt check passed for all 30 changed Rust files.
Workspace-wide `cargo fmt --all -- --check` reports differences in five unrelated
files: `cranelift/src/disasm.rs`, `crates/fiber/src/stackswitch.rs`,
`crates/jit-icache-coherence/src/libc.rs`, `crates/unwinder/src/arch/mod.rs`, and
`crates/wasi/src/filesystem/unix.rs`. Each is byte-identical to the control
revision. These baseline differences were not changed in this experiment.
`format-results.json` and exact logs are in the evidence archive. Diff whitespace
checks pass for the delivered change.

The report preserves both campaigns, their source identities, earlier failed
or partial attempts, exact commands and raw logs. Large native executables and
Cargo scratch are outside the archive; the index records their capture-time
hashes and locations. Shared native Cargo-cache paths may later be overwritten.
The matched benchmark executables remain separately retained in each campaign's
`build/bin` directory. `bundle.json` hashes every final report artifact except
itself; the archive index and embedded manifest hash every archived small file.

This branch is isolated from the user's unrelated changes in the main
`transaction` worktree. No upstream pull request or comment was created.
