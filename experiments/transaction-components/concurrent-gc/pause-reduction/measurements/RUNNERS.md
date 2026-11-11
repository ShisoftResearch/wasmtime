# Final native runners

Prepared from the parent's `/tmp/gc-pause-audit-run.py`,
`/tmp/parallel-gc-opt-final-matrix.py`, and latest core filters in
`/tmp/gc-pause-core-qualify.py`. [PREPARED_RUNNERS.json](PREPARED_RUNNERS.json)
records the exact delivered scripts' hashes, their shared `runner_metadata.py`
helper hash, and the source-script hashes. Keep the helper beside both scripts.
Syntax, dry-run, and live metadata-capture checks passed. This worker ran no
Cargo commands.

The parent coordinates source completion and serializes Cargo against the
shared target. Run the qualification and benchmark runners one at a time after
the final source refinements land. Both runners resolve the worktree root from
their own path, so they also work from another current directory. The commands
below assume the shared worktree root:

```sh
python3 experiments/transaction-components/concurrent-gc/pause-reduction/measurements/run_final_qualification.py
```

```sh
python3 experiments/transaction-components/concurrent-gc/pause-reduction/measurements/run_final_benchmarks.py
```

Default Cargo target:
`/home/shisoft/.cache/wasmtime-other-component-modules/target`. Both use offline,
locked Cargo with `-j4` and a fresh temporary `TMPDIR` under that target's parent
on the same filesystem as the previous measurements. `TMPDIR` is removed after
the runner exits. Both support `--target-dir PATH`, `--prefix NAME`, and optional
positional profile names to select a subset. Repeating a prefix replaces that
prefix's logs/results; use a fresh prefix to preserve an earlier run. Neither
runner reuses old successful logs, edits runtime sources, or forces root
enumeration.

Inspect commands without running Cargo or writing result files:

```sh
python3 experiments/transaction-components/concurrent-gc/pause-reduction/measurements/run_final_qualification.py --dry-run
python3 experiments/transaction-components/concurrent-gc/pause-reduction/measurements/run_final_benchmarks.py --dry-run
```

## Nine-profile qualification

`run_final_qualification.py` keeps the original matrix:

- `both-table`, `both-offset`, `both-table-mvcc`, `both-offset-mvcc`;
- `retained-table`, `retained-moving`, `retained-moving-mvcc`;
- `parallel-only-table`, `parallel-only-offset`.

Parallel-only profiles explicitly disable defaults and re-enable the current
default feature list minus `transaction-gc-retained`, plus the parallel collector
and optional offset feature. Moving profiles use the retained collector.

The filters are the union of the earlier matrix and latest core qualification:
retained fresh factory/store/cut/carried/F capture, retained inventory and source
description, interleaved root/trace/F-preparation/read-only regressions, all
automatic GC (including pressure tests), parallel tests, volatile GC, bounded
heap, volatile arena, transactional GC, raw-copy, control, relocation and
selected recovery tests. They are explicit in `FILTERS` in the archived script.
This is filtered qualification, not the full library suite. Ignored benchmarks
are not executed. Tests use four libtest threads within each serial Cargo run.

Outputs:

- `final-qualification-logs/PROFILE.log` — complete Cargo output;
- `final-qualification-manifest.json` — exact commands, source revision/dirty
  status, source hashes, runner/helper hashes, Rust version, platform/machine/
  filesystem metadata, target, actual `TMPDIR`, log hashes, test summaries,
  exit codes and counts.

The runner attempts all selected profiles and exits unsuccessfully if any
profile fails, lacks an expected test summary, or runs zero passing tests.
Parent-reported earlier four-profile core counts were 68/70/67/69; these are
prior subset results, not outcomes from this prepared nine-profile runner.

## Six-profile schema-2 benchmarks

`run_final_benchmarks.py` uses `table`, `offset`, `table-mvcc`, `offset-mvcc`,
`moving`, and `moving-mvcc`, with the feature lists documented in README.md.
Default prefix is **`final-schema2`**, separate from the original cached and
unconditional-root observations. Every profile runs fresh, with one libtest
thread. The first four profiles require 18 distinct trials each (both
collectors, three workloads, three repetitions); moving profiles require nine
each (retained only).

The runner requires `schema_version=2`, all new admission-window/max-call fields,
and consistent per-stage admission counts before saving parsed observations.
It stops at the first native or parsing failure and preserves that failure's
complete log and command in the manifest. Successful observations retain the
benchmark's field locations; no raw JSON aggregation rewrites their semantics.

Outputs:

- `final-schema2-logs/PROFILE.log` — complete Cargo output;
- `final-schema2-PROFILE.json` — validated raw trial observations;
- `final-schema2-manifest.json` — exact commands, revision/dirty status, runner
  and benchmark/helper hashes, source hashes, Rust version, platform/machine/
  filesystem metadata, target, actual `TMPDIR`, log/result hashes, exit status,
  and trial counts or validation errors.

## Source and host provenance

Each manifest's `source_sha256` freezes all HEAD-relative changed Rust files
(including staged changes), all Git-visible untracked Rust files, and all
Git-visible `Cargo.toml`/`Cargo.lock` files across the worktree. Paths are relative
to the worktree root. A missing/deleted input is recorded as null. This includes
root and Wasmtime Cargo inputs even when they are unchanged. Clean Rust files
remain identified by the recorded HEAD. The scripts never alter the index or
runtime sources.

Each case captures `source_sha256` immediately before its Cargo command and
`source_sha256_after` afterward. `source_unchanged` requires both to match the
matrix's initial snapshot. A source change causes benchmark validation to stop
or the qualification matrix to report failure, even if Cargo passed. Keep the
final source diff and new source files with the evidence archive too; hashes
identify inputs but do not contain their contents.

Selective metadata records capture time in UTC; OS/kernel, architecture, node
and Python version; CPU model/count/affinity and total physical memory; and
worktree, Cargo-target, log-directory and actual temporary-directory filesystem
probes. Filesystem fields include mountpoint, type, device number, block sizes,
total size and available bytes. Missing optional host probes are null; they are
not guessed. The capture reads platform facts and `/proc`, and invokes
`findmnt` with only mountpoint/type/device columns. It does not dump environment
variables, mount options or process environments. The inherited Cargo
environment is not included in the manifest.

Neither runner changes system caches. The old
`closing_wall_nanos` results cannot be retroactively promoted to schema-2
closed-window measurements. See [README.md](README.md) for metric definitions.
