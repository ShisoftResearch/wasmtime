# Table borrowed reader: matched native comparison

Run this only after the table borrowed model gate and native regression gate
pass on the final, clean candidate commit. The script itself checks the native
qualification receipt against the candidate's exact `qualify.py` source
inventory, then checks it again before measurement. It does not run or approve
the model gate.

Use an isolated control checkout at
`71e68482ebf84dc7ee2631ebf7ae90e59a0b024a`. The three variants are:

| Variant | Checkout | Driver feature |
| --- | --- | --- |
| `final-offset` | control | `offset` |
| `baseline-table` | control | `table` |
| `optimized-table` | candidate | `table` |

Each has single-version and MVCC builds. The existing
`../offset-chain-comparison` guest and driver are used in both checkouts. The
builder compares all driver inputs including `Cargo.lock`, compiler and sysroot,
and a hashed inventory of the sibling `wasm-tools-transaction` parser checkout.
If the isolated control lacks its ignored driver lockfile, the builder copies
the candidate's lockfile into it and verifies equality. It never overlays any
other driver input or changes runtime source. Supply `--parser-root` if the
parser checkout is not a sibling of the candidate worktree.

## Commands

Set `CONTROL` to the isolated base checkout. Use fresh evidence paths. The
candidate must be committed and clean before qualification and build.

```sh
CANDIDATE=/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/table-borrowed-reader-2026-11-12
CONTROL=/path/to/isolated-71e68482eb-control
EVIDENCE=/home/shisoft/.cache/wasmtime-table-borrowed-comparison-20261112

python3 "$CANDIDATE/experiments/transaction-components/offset-chain-comparison/qualify.py" \
  --case library-table-single --case library-table-mvcc \
  --target-dir "$EVIDENCE/qualification-target" \
  --output "$EVIDENCE/qualification"

python3 "$CANDIDATE/experiments/transaction-components/table-borrowed-comparison/run.py" build \
  --control "$CONTROL" --candidate "$CANDIDATE" \
  --qualification "$EVIDENCE/qualification/qualification.json" \
  --target-dir "$EVIDENCE/dedicated-target" \
  --output "$EVIDENCE/build"

python3 "$CANDIDATE/experiments/transaction-components/table-borrowed-comparison/run.py" measure \
  --build "$EVIDENCE/build/build.json" \
  --output "$EVIDENCE/measured" \
  --cpu 14 --reads 100 --repeat-reads 5000 --repetitions 6

python3 "$CANDIDATE/experiments/transaction-components/table-borrowed-comparison/run.py" analyze \
  --campaign "$EVIDENCE/measured" --output "$EVIDENCE/analysis"
```

`--target-dir` may point to another filesystem with enough space. It must be a
fresh dedicated path; the script will not reuse a shared target. With no option,
the build target is inside the build evidence directory. All six binaries are
copied to `build/bin` and hashed. The builder requires both table library
qualification cases to pass; the parent may run a broader qualification matrix.

For a later iteration, `--reuse-build /previous/build.json` can reuse that
build's dedicated Cargo cache. The tool first verifies the common control
revision, driver, compiler, parser and environment. It still runs Cargo for
every variant and copies and hashes every resulting executable into the new
output directory; the candidate requires a fresh exact-source qualification.

Supplemental checks for all six nondefault single-version concurrency policies,
plus the borrowed path under optimistic MVCC:

```sh
python3 "$CANDIDATE/experiments/transaction-components/table-borrowed-comparison/check_policies.py" \
  --target-dir "$EVIDENCE/qualification-target" \
  --output "$EVIDENCE/policy-checks"
```

These focused checks do not replace the full language suites for each policy.
The measured driver fixes the retained-graph collector and lock-based
concurrency policy; it compares addressing/read implementations and visibility,
not every component combination.

## Result contract

`analysis/pairs.json` contains matched within-trial ratios and medians for each
visibility and parent/update workload. The primary ratio is
`optimized-table / baseline-table`; `optimized-table / final-offset` describes
the remaining gap. Rows distinguish warm precast scalar and alias guest batches,
first post-update alias calls, committed update native totals, pre/post-GC
recovery opens, post-reopen warm reads, and explicit GC native totals. The
precast scalar batch still includes one cast, loop arithmetic, and transaction
boundaries. It is **not** a raw field-load measurement. Recovery opens reuse the
compiled module and do not evict the OS cache. Min/max ratios are observed trial
spreads, not confidence intervals.

`measure` runs the nine existing parent/update workloads in both visibility
modes, with rotating variant order and six paired repetitions by default. Every
case uses a separate file-backed store and checks build mode, full fixture
values and graph at five stages, repeated-read checksums, host alias identity,
commits, GC, and reopen. Automatic GC is disabled during the timed read phase.
The script records raw JSON, stderr and receipts; `analyze` revalidates them.
