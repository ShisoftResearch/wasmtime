# Final-source native PMem qualification

`remote_pmem_final.py` consumes the completed all-component build and its source
freeze. It never invokes Cargo, extracts test patches, writes native source, or
runs a GC benchmark. Keep `remote_pmem.py` and its old receipts frozen: that
baseline script replaces whole source files and must not run on final source.

The parent runs this qualification after final GC checks and build completion,
before final campaign timings. No final native qualification has run as part
of this tool's implementation.

## Selection and checks

The input workspace contains `build.json` and `source-freeze.json` from
`all_components_build.py`. The tool verifies both frozen source trees, lockfiles,
build-log hashes, compiler hash/version, build configuration hashes and the
freeze hash. It selects only the successful native libtest job `cc-lockbased`,
target `wasmtime`, copied as `bin/cc-lockbased--wasmtime`, with the exact recorded
binary hash and frozen CC feature recipe. Missing or ambiguous artifacts fail;
there is no alternate binary search, build or source-patch fallback. Other
all-component job failures remain recorded in the qualification metadata.

This CC artifact intentionally has no transactional collector feature. The
native PMem tests do not require one. Two actual libtest inventories establish
that all eight required test names exist exactly once, with the two regressions
regular and the other six tests ignored. The 13 execution cases are:

- Two regular inventory/reused-chunk regressions.
- Five ignored real-fsdax mapping, commit, growth, zero-capacity growth and
  retired-chunk reuse tests.
- The ignored persistent-data stress test three times at 256 MiB and three times
  at 4 GiB, with both object and linear workloads enabled.

Every case requires exit zero, exactly one passing test, no ignored test and no
soft-skip/configuration message. The mapping case must print
`RequireDaxPmem`, `X86Clwb` and `reopened_exact_bytes=true`. Each stress case must
report exactly one root, the requested budget, matching positive
published/recovered object counts, and positive object/linear samples and
linear segment count. These are native backend/reopen oracles, not a physical
power-cut test or a complete payload reread.

## Invocation after parent readiness

Pure local recipe inspection:

```sh
python3 experiments/transaction-components/gc-comparison/remote_pmem_final.py plan
```

On the authorized Optane host, with the final build already present:

```sh
python3 /FINAL-SOURCE/experiments/transaction-components/gc-comparison/remote_pmem_final.py run \
  --execute \
  --workspace /absolute/final-all-components-build \
  --output /absolute/NEW-final-pmem-qualification \
  --pmem-dir /mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft
```

The output must be new and outside the source trees and build artifacts. The
PMem base must already exist, be owned by the caller, and resolve to XFS with
DAX enabled. The tool holds the same workspace and media lock files used by
`remote_all_components.py`, preventing overlapping campaign timing runs. It
creates a fresh owned PMem child and separate case directories. Files left by
failed cases are retained. It never formats or cleans an existing namespace.

Each native process uses `numactl --physcpubind=0-7 --membind=0`; an exec wrapper
records and checks actual CPU affinity and NUMA bind policy before replacing
itself with the libtest binary. Inherited stress root/budget/seed/keep-file and
CC benchmark request variables are cleared. The real-PMem flag is explicitly
`1`; stress roots remain inside the fresh owned child.

## Receipts and failure behavior

The output includes the source freeze and build receipt, compiler/mount/test
inventory command output, per-case command/environment/placement/raw stdout and
stderr hashes, all 13 result slots, completion status and artifact hashes.
Source/build/binary identities are checked before every case and at completion.
A test failure does not suppress later cases. An inventory or preflight failure
retains the planned cases as `not-run` and records its error and completion;
it cannot produce a passing qualification. Timeouts retain partial output and
terminate only that command's process group. Existing output directories cannot
be reused or overwritten.

Use a passing `metadata.json` and its artifact hashes as evidence for the
campaign's source-freeze-bound `pmem_debug` attestation. An optional debugger
witness must independently use this final binary and its new pins; the old
baseline CLWB/SFENCE receipt must not be attributed to final source. This tool
does not invoke the baseline patching runner or automatically run that witness.

Offline contract tests (no native executable, media, SSH or Cargo):

```sh
python3 -B -m unittest discover \
  -s experiments/transaction-components/gc-comparison \
  -p test_remote_pmem_final.py -v
```
