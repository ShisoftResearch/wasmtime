# Single version interleaving evidence

`validation.json` records runtime/model commits, exact commands, exit statuses,
source hashes and log hashes. Final main-checkout suites include the preserved
pre-existing Kotlin/toolchain and tmemory changes. Parent `libcalls.rs` received
only formatting after those runs; the pre-format hash is recorded. The staged
runtime excludes the user delta, and an isolated worktree additionally tests the
committed Rust source without it.

The isolated `--locked` attempt refused existing stale lock metadata. The
successful offline attempt changed only the registry source/checksum for the
existing `json-from-wast` package, captured as `clean-lock-metadata.patch`; it
changed no Rust source. The current root checkout's lock file was not replaced.

The full source/test commands are in the ledger. The compressed final logs
include repeated child process exits at marking/closing/sealed boundaries and
the added single-version failure tests. `before-fix.log.gz` preserves the null
root failure; other superseded failures are named separately. They are not
counted as passing qualification.

`tla-report.json` and `tla-freeze.json` bind the captured runner, jar, models and
configs. The current retained-cut model directory matches the input hashes.
The individual TLC logs are compressed here. To reproduce, run from the repo:

```console
python3 tests/transaction_gc_tla/retained_cut/check.py --output-dir /tmp/new-single-version-check
node docs/shisoft/component-evidence/2026-11-09-single-version-gc/verify-map.cjs
```

The JavaScript verifier reads the frozen `interface-map.html` in this directory.
Its bytes match the main HTML at qualification. All 168 selector cases are
checked, not executed as 168 runtime systems. New models are finite logical
component checks; no hardware or full-Rust refinement proof is claimed.
