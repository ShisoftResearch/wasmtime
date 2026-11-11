# Native qualification sidecar

`native_qualify.py` prepares or executes the native feature matrix for the pause
work. It reads `reference-gc/verify.py`'s feature profiles, BASE filters and
REGRESSION filters as data through a restricted AST reader. It never imports that
runner, executes its top-level code, writes its `native-results.json`, or changes
frozen reference/model/source-review evidence.

The default is plan-only. Cargo runs require `--execute` and are serialized within
the process. The parent must serialize every other Cargo user of the target and
freeze runtime sources while the matrix runs. This implementation lane only ran
Python plan and failure/provenance tests, never Cargo.

## Profiles and supported scope

The twelve profile names and exact Cargo features come from the reference
runner, including its no-default-features reference/parallel exclusions. **Every
profile runs its complete regular `--lib` suite by default**, with no positive
filters and no skips. `--full-suite` is an explicit spelling of that default.

The profiles are `all-table`, `all-offset`, `all-table-mvcc`, `all-offset-mvcc`,
`reference-table`, `reference-offset`, `reference-table-mvcc`,
`reference-offset-mvcc`, `moving-reference`, `moving-reference-mvcc`,
`retained-without-reference`, and `parallel-without-reference`.

`--supported-filter-diagnostic` preserves the former supported-filter scope for
historical comparison only: two TABLE profiles remain full, reference-only
profiles retain BASE without incremental REGRESSION, and the other profiles use
BASE + REGRESSION. New helper groups are added to those diagnostic selections.
A diagnostic report has `full_suite_qualification=false` and finishes with
`diagnostic-passed` rather than `passed`; it **cannot qualify any profile**.
The final gate requires green full regular suites for all twelve profiles.

New helper groups include the 11 selected-C `semantic::tests::selection` tests,
nonobject validation, undo and latest PGC, ranged committed/raw records,
certificates/carriers/physical inventory/control decoding, retained snapshot,
stream reduction/cut encoding/layouts, capture read observations and preparation
tokens, control-linear/finalization, closing seams, and the exact retained-pin
regression. `helper_filter_groups` in each report is the complete filter list.
The new selected filter does not include the old `semantic::tests` module.

The historical diagnostic positive filters remain intact. The default full-suite
qualification uses none of them. The sidecar adds no
`--skip`, blanket test-module gate, expected-failure conversion, or failure
suppression. Failed tests, compile errors, a missing test summary, zero passing
tests, and changed inputs all fail qualification. It continues independent
profiles after ordinary failures to retain the complete ledger, but stops on
source changes or interruption. Native ignored tests retain their libtest status;
this is a regular suite, not a claim that ignored PMEM/measurement cases ran.

Some helper filters match no registered tests under a compile-selected capability
(e.g. the nonmoving selection module in a moving build). Each filter's actual
match count and every observed test status are recorded rather than inferred,
including under full suites where the groups are reporting labels only.

## Invocation and external output

Both `--output-dir` and `--target-dir` must resolve outside the source worktree
and common repository. A nonempty output directory is refused, so use a new
output directory for every plan or execution. The Cargo target can be reused by
serialized parent runs. Test temporary files use an external temporary directory
inside the selected output directory.

```sh
python3 experiments/transaction-components/concurrent-gc/offset-pause-fix/native_qualify.py --list-profiles

python3 experiments/transaction-components/concurrent-gc/offset-pause-fix/native_qualify.py \
  --plan-only \
  --output-dir /tmp/gc-pause-qualification-plan \
  --target-dir /home/shisoft/.cache/wasmtime-other-component-modules/target

# Parent execution; choose a different, empty output directory.
python3 experiments/transaction-components/concurrent-gc/offset-pause-fix/native_qualify.py \
  --execute \
  --output-dir /tmp/gc-pause-qualification-run \
  --target-dir /home/shisoft/.cache/wasmtime-other-component-modules/target \
  --profiles all-offset all-offset-mvcc moving-reference moving-reference-mvcc
```

Omit `--profiles` to select all twelve. `--cargo-jobs` and `--test-threads` default
to four, matching the reference runner. Cargo uses `--offline --locked`. A
parent-managed baseline worktree can be selected with `--root`; its own reference
profile definitions and Cargo defaults are then read. Every output records that
root, HEAD, exact features, command and working directory.

An optional `--baseline-failure-log /external/historical-full-offset.log` records
its SHA-256 and compares failed names. A known failure still fails the current
case. Baseline failures outside the executed selection remain explicitly
unexecuted, not fixed or qualified. The historical full-offset red ledger and
the parent's baseline comparison stay separate and must be preserved; diagnostic
success cannot qualify a profile or claim that the complete offset suite is green.

## Evidence written per run

- `report.json`: scope, exact profile commands/features/filters, execution status,
  counts, failed names, observed test statuses and helper-filter match counts,
  toolchain versions, selected compiler flag environment, and log hashes.
- `inputs.json`: initial SHA-256 for every git-visible workspace `.rs`,
  `Cargo.toml` and `Cargo.lock`, plus all `.py` and `.jsonl` files under
  `tests/transaction_gc_scan_oracle`, including untracked inputs; deletions are
  null. This includes both compiled-in adapter fixture sets, the Python oracle,
  generators, comparisons and their tests, as well as all runtime Rust. Unrelated
  JSON/JSONL research evidence is excluded.
- `<profile>.inputs.before.json` and `<profile>.inputs.after.json`: the actual
  before/after snapshots for each executed profile. Inputs must equal the initial
  freeze. The sidecar and reference runner's own hashes are checked too.
- `logs/<profile>.log`: complete combined Cargo/build/test stdout and stderr,
  retained for both passing and failing commands and hashed in the report.

Planning writes the initial freeze and all commands but invokes neither Cargo nor
rustc. A source change discovered before a profile prevents that command from
running and fails the report. The same expanded input manifest is hashed initially and before/after every
profile. Changing an oracle dependency or fixture invalidates the run just as a
Rust source change does. These hashes are not a complete dependency/toolchain or
other non-Rust fixture manifest; logs/toolchain/flags and the stated source scope must
accompany any qualification claim.

The TABLE nonmoving source review and v6 native receipt remain historical scoped
facts. Final wrapper/profile tests require their own new execution output.
Moving/rebind selected-C remains synchronous and valid: its unbounded preparation
cost is an explicit performance residual. No latency, allocator/error-discard
bound, full-offset-suite GO, or full matrix GO follows from merely generating
this plan.

The sidecar's independent Python checks exercise all-twelve full-suite defaults, historical diagnostic support, repository
output refusal, known-failure retention, source-change rejection and zero-test
selection rejection with fake subprocesses:

```sh
python3 experiments/transaction-components/concurrent-gc/offset-pause-fix/native_qualify_tests.py
```

## Nested crash-child harness output

Summary counts come from the **last** libtest summary, which is the completed
parent suite. Earlier child summaries remain in the raw log. Failed parent names
come from that summary's immediately preceding failure footer when its count
matches; child diagnostic headings are not added to the parent's failures. The
observed per-test status map can contain child output and is labeled observational
evidence rather than the parent's registered test inventory. A full-suite pass
requires the selected summary to report zero filtered-out tests. A filtered child
success without a final parent summary cannot qualify the full parent suite, even
if the process unexpectedly exits zero.
