# Offset proof hoisting: matched native comparison

Run only after the offset proof-hoisting model gate and native regression gate
pass on the final candidate commit. This tool requires qualification on the
exact candidate commit and source inventory, including both
`library-offset-single` and `library-offset-mvcc`. It checks qualification again
during every build and before measurement. It does not run or approve the model
gate. Python 3.11 or newer is required.

The isolated, clean control is commit
`26223e7c3b3b9ab42319fefc8b5cc85b737d188f`, containing the current object-table
reader and current offset reader. The candidate adds reduced offset proof work.

| Variant | Checkout | Driver feature |
| --- | --- | --- |
| `baseline-offset` | control | `offset` |
| `optimized-offset` | candidate | `offset` |
| `object-table` | control | `table` |

Each variant has single-version and MVCC builds. All six use the unchanged
`../offset-chain-comparison` guest and native driver. The builder compares the
driver's manifest, lockfile, optional build script, source and fixtures in both
checkouts; compiler version, sysroot, Cargo version and build environment; and
the common parser checkout's revision and hashed tracked-file inventory. The
driver's actual parser patch paths must resolve to that checkout. Only the
parser's operational `.dropboxignore` marker is permitted as an untracked file;
its hash is retained separately. Use `--parser-root` to name the actual parser
checkout if needed; it does not rewrite dependency paths.

The candidate must be committed and guarded runtime/compiler/driver paths clean.
Source receipts retain the commit and guarded source inventory hash. Qualification
uses exactly the source inventory defined by `offset-chain-comparison/qualify.py`.
If the control lacks its ignored driver lockfile, the builder copies the
candidate lockfile and verifies equality. It never overlays other driver inputs
or runtime source.

## Commands

These commands are for a later, gated run. Qualification and build invoke Cargo;
measure invokes the native benchmarks. Use fresh output paths for every command.

```sh
CANDIDATE=/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-proof-hoist-2026-11-13
CONTROL=/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/table-borrowed-reader-2026-11-12
EVIDENCE=/home/shisoft/.cache/wasmtime-offset-hoisted-comparison-20261113
OLD_BUILD=/home/shisoft/.cache/wasmtime-table-borrowed-comparison-20261112/build-v2/build.json
RUN="$CANDIDATE/experiments/transaction-components/offset-hoisted-comparison/run.py"

python3 "$CANDIDATE/experiments/transaction-components/offset-chain-comparison/qualify.py" \
  --case library-offset-single --case library-offset-mvcc \
  --target-dir "$EVIDENCE/qualification-target" \
  --output "$EVIDENCE/qualification"

python3 "$RUN" build \
  --control "$CONTROL" --candidate "$CANDIDATE" \
  --qualification "$EVIDENCE/qualification/qualification.json" \
  --cache-from-build "$OLD_BUILD" \
  --output "$EVIDENCE/build"

python3 "$RUN" measure \
  --build "$EVIDENCE/build/build.json" --output "$EVIDENCE/measured" \
  --cpu 14 --reads 100 --repeat-reads 5000 --repetitions 6

python3 "$RUN" analyze \
  --campaign "$EVIDENCE/measured" --output "$EVIDENCE/analysis"
```

Select an available CPU with `--cpu`. Builds use four jobs by default (`--jobs`).
Without `--cache-from-build`, the builder creates a fresh dedicated Cargo target
at `build/target`, or at a fresh `--target-dir` on another filesystem. It writes
an ownership marker into a new target and records its hash in `build.json`.

## Cache-only reuse

`--cache-from-build` reuses only the prior build's dedicated Cargo cache. It
compares common driver inputs, compiler/sysroot/Cargo, parser identity and build
environment. Source commits and checkout paths may change: the supplied old
manifest has a `71e68482…` control, which is deliberately **not** this campaign's
baseline. Old qualification, binaries and measurement results are never reused.
Cargo runs with `--release --offline --locked --no-default-features` for each
of the six variants. Every resulting executable is copied into the new
`build/bin`, independently hashed, and paired with a build log and command.

The manifest and target must exist, belong to the current user and have no
symlinked path components. A new-style cache must have its recorded ownership
marker. For the supplied legacy cache, the builder verifies that `build-v2`'s
recorded reuse hash matches `build-v1/build.json`, that the original build created
its own `build-v1/target` without reuse, and that all six original Cargo commands
name that target. This permits the existing cache without treating an arbitrary
shared target as dedicated. Later manifests retain this ownership evidence.
An optional `--target-dir` must agree with the cache path. The new receipt records
`cache_from_build`, `cache_from_build_sha256` and `cache_ownership`; it records
the new control and candidate identities separately. There is no `--reuse-build`
option because old build artifacts have no validity for this comparison.

## Measurement and result contract

`measure` revalidates source, driver, compiler, parser, environment, exact
qualification, orchestrator and all six binary hashes. It runs the nine existing
parent/update workloads in both visibility modes, with rotating variant order
and reversed orders in the second half of the six paired repetitions. Workload
group order uses fixed seed `20261113`. Each case uses a separate file-backed
store. It checks binary addressing/visibility/release mode, compiled runtime
components, workload arguments, full fixture values and graph at five stages,
read counts and checksums, host alias identity, commits, explicit GC and reopen.
Automatic GC is disabled during the timed read phase. Plan, host metadata, raw
JSON, stderr, hashed per-case receipts and a final completion receipt are retained.

`analyze` requires a complete matched campaign and revalidates raw output,
stdout/stderr hashes and the plan. `analysis/pairs.json` has schema
`offset-hoisted-matched-pairs-v1`, with matched within-trial ratios and medians
for every visibility and parent/update workload. The comparisons are
`optimized-offset / baseline-offset` (primary optimization effect),
`optimized-offset / object-table` (candidate gap), and
`baseline-offset / object-table` (baseline gap). Lower duration ratios are faster.

Rows preserve the sibling harness's warm precast scalar and alias guest batches,
first post-update alias calls, committed-update native totals, pre/post-GC
recovery opens, post-reopen warm scalar reads and explicit-GC native totals.
The precast scalar batch includes one cast, loop arithmetic and transaction
boundaries; it is not a raw field-load timing. Zero-update cases omit the
committed-update ratio. Recovery reuses the compiled module and does not evict
the OS cache. Min/max ratios describe observed trial spreads, not confidence
intervals. The driver fixes the retained-graph collector and lock-based
concurrency policy; this campaign compares addressing/read implementations and
visibility modes.

## Supplemental policy checks

After freezing the candidate source, run the focused policy matrix:

```sh
python3 "$CANDIDATE/experiments/transaction-components/offset-hoisted-comparison/check_policies.py" \
  --target-dir "$EVIDENCE/qualification-target" \
  --output "$EVIDENCE/policy-checks"
```

This invokes Cargo for 13 cases: all five `region_runtime::atomic_read_witness`
tests and all direct borrowed-read tests under each of `nowait-abort`,
`optimistic-validation`, `strict-2pl`, `timestamp-ordering`, `wait-die` and
`wound-wait` in single-version mode, plus borrowed tests under optimistic MVCC.
The borrowed selector is exactly
`persist::direct_address::user_read::collective::borrowed::tests`:
`user_read.rs` declares `collective`, which includes `borrowed.rs`.

Each case keeps the crate's default features except its default concurrency
policy, and adds offset addressing, moving-offset GC, reference GC, parallel GC
and its selected policy (plus MVCC only for the final case). The checker uses
`run.py`'s exact qualification inventory, records the commit and both runner
hashes, and requires all of them to stay stable. It inventories test names from
the frozen Rust source and requires every expected name to report `ok`, with
matching passed counts and no ignored or failed tests. Zero-test success fails.
`results.json` retains the expected/observed names, commands, features, summaries,
source identity and log/archive hashes. These focused checks supplement the
model and native gates and do not replace full language suites for every policy.
