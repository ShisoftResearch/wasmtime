# Native PMem backend qualification after the GC comparison

2026-11-11. This records the initial read-only inventory, a prepared test-only
follow-up, and deferred execution commands. No build, test, stress workload, or
benchmark was run to prepare or qualify the follow-up.
The parent owns execution after the ongoing GC comparison finishes.

The existing checked public `FileBacked` adapter used by the three-collector GC
comparison does not advertise `DaxPmem`. Mounting its files on fsdax Optane proves
storage placement, not use of the native cache-line persistence backend. This
protocol qualifies the separate existing native `DaxPmemMapping`, `TMemory`, and
`TxDurableLog` fsdax paths without modifying those APIs or collector code.

## Actual persistence instructions

In `crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs`:

- `DaxPmemMapping::new_fsdax_path` and existing-fsdax constructors validate
  effective `STATX_ATTR_DAX` and select `PersistenceMode::RequireDaxPmem`.
- `PersistEngine::hardware_flush_available` checks x86 CPUID leaf 7, subleaf 0,
  EBX bit 24, the CLWB feature. `hardware_flush_kind` selects `X86Clwb` or fails;
  it does not silently select a research/no-op engine.
- `DaxPmemMapping::flush` calls the selected persistence engine on the actual
  mapped range. `flush_clwb_range` rounds down to the 64-byte cache-line boundary
  and executes `clwb [address]` for every intersecting line, with compiler fences
  around the loop. Nonzero flushes exercise this path.
- `DaxPmemMapping::fence` calls `PersistEngine::fence`, which executes `sfence`.
  Native `DaxPmemMemory::commit_range` writes, flushes the range, then fences.
- File creation also uses ordinary file/directory synchronization. Those calls
  must not be mistaken for the CLWB/SFENCE data-persistence path.

**There is no CLFLUSH or CLFLUSHOPT fallback/selection option in this engine.**
The remote kernel reports `clwb`, `clflushopt`, and `clflush` CPU flags, but the
current real backend chooses CLWB. Comparing alternative flush instructions
would require a separately reviewed implementation; no such comparison is
claimed here. Research-temp DAX constructors select `NoopResearch` and are not
valid substitutes for the real-fsdax tests below.

The host's PMem region reports persistence domain `memory_controller`; successful
normal reopen is not a power-loss/ADR validation. Do not infer durability under
arbitrary device failure from these tests.

## Host state and isolated paths

Host: `shisoft@192.168.89.253`, Xeon Platinum 8276M, kernel 6.8.0-149-generic.
`/dev/pmem0` is the existing XFS fsdax namespace on NUMA node 0, filesystem UUID
`3c9eeb99-3f24-46f3-b5ef-9bb69d7315f0`, mounted at `/mnt/wasmtime-optane-gc`
with `dax=always`. A shisoft-owned test file reported attributes `0x200000`,
mask `0x203070`, so effective file DAX was verified. That test file was deleted.
Setup evidence and exact reproduction commands are in
`../concurrent-gc/reference-gc/remote-setup/` relative to this protocol directory.

Use only `/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft` and new children
for test data. The pre-existing `wasmtime-dcpmm` directory is excluded and must
remain untouched. Some tests delete fixed filenames before running: never use
their default `/pmem0/wasmtime-dcpmm` path. Always set the directory override.
`pmem1` remains unmounted; no two-device run is authorized by this protocol.

Keep source, build output and logs on root NVMe:

```sh
# Deferred: run on the remote host, only after the GC comparison.
set -euo pipefail
cd /home/shisoft/.cache/wasmtime-gc-comparison/src
PMEM_BASE=/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft
PMEM_WORKSPACE=/home/shisoft/.cache/wasmtime-gc-comparison
PMEM_LOG_DIR=$(mktemp -d "$PMEM_WORKSPACE/pmem-protocol-logs.XXXXXXXX")
PMEM_RUN_DIR=$(mktemp -d "$PMEM_BASE/pmem-protocol.XXXXXXXX")
mkdir -m 0700 "$PMEM_RUN_DIR/pmem0"
export WASMTIME_TEST_REAL_PMEM=1
export WASMTIME_TEST_DAX_PMEM_DIR="$PMEM_RUN_DIR/pmem0"
export TMPDIR="$PMEM_RUN_DIR/pmem0"
test "$WASMTIME_TEST_REAL_PMEM" = 1
findmnt -T "$PMEM_RUN_DIR" -o TARGET,SOURCE,FSTYPE,OPTIONS,UUID
rustc -Vv > "$PMEM_LOG_DIR/rustc.txt"
git rev-parse HEAD > "$PMEM_LOG_DIR/source-revision.txt"
git status --short > "$PMEM_LOG_DIR/source-status.txt"
```

The `pmem0` path component is deliberate: the existing stress NUMA-label helper
infers a node from a path component named `pmemN`; it does not inspect hardware.
The setup inventory independently establishes that this filesystem is actually
local to node 0. Bind all native runs with
`numactl --physcpubind=0-7 --membind=0`, without changing other processes or global
governors. `perf_event_paranoid=4` may restrict unprivileged perf counters; no
policy change is part of this protocol.

## Existing ignored tests and exact oracles

All tests below are library unit tests. They use real fsdax constructors, not the
checked public storage adapter. Names are complete libtest paths.

| Test | Oracle |
| --- | --- |
| `runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path` | Prepared test-only revision asserts real mode and x86 CLWB; writes/flushes/fences ranges `(128,4)`, `(63,3)`, `(4031,65)`, reopens and compares all 4096 bytes, including untouched bytes. Native execution pending. |
| `runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_commit_survives_reopen` | Commit a granule containing `0x5a`, reopen and compare bytes, retain at least 16 Wasm pages of capacity and verify subsequent growth. |
| `runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_growth_survives_reopen` | Grow to nine Wasm pages, preserve values before and beyond the native block boundary across reopen. |
| `runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_zero_capacity_grows_after_reopen` | Reopen a zero-capacity region, grow, commit bytes, reopen again and compare. |
| `runtime::transaction::persist::tests::dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen` | Publish object 41, retire its dead chunk, reopen, publish object 42 into the same chunk with generation exactly incremented by one; 42 is recovered and 41 is absent. |

The first four test families are real-fsdax paths in `block_region.rs` and
`tmemory.rs`. The durable-log test explicitly calls
`TxDurableLog::{create,open}_dax_pmem_fsdax_for_test`, which use
`DaxPmemBlockRegion` with real fsdax backing. The five ignored test bodies remove
their own named files on successful completion.

An additional nonignored guard test,
`runtime::vm::memory::tmemory::block_region::tests::pmem_real_mode_reports_platform_availability`,
checks that real-mode selection succeeds exactly when CLWB is available on x86.
It does not by itself exercise a nonzero flush.

If a matching debuginfo-enabled libtest binary already exists, set
`PMEM_TEST_BINARY` to its exact path and record its SHA-256. Otherwise the parent
may build it **after** the GC measurements, using the chosen pinned toolchain:

```sh
cargo test --offline --locked \
  --target-dir "$PMEM_WORKSPACE/target" -p wasmtime \
  --features transaction-gc-reference,transaction-gc-retained,transaction-gc-parallel \
  --lib --no-run --message-format=json \
  > "$PMEM_LOG_DIR/build.jsonl" 2> "$PMEM_LOG_DIR/build.stderr"
PMEM_TEST_BINARY=$(python3 - "$PMEM_LOG_DIR/build.jsonl" <<'PY'
import json, sys
paths = []
for line in open(sys.argv[1]):
    try:
        r = json.loads(line)
    except ValueError:
        continue
    if (r.get('reason') == 'compiler-artifact' and r.get('target', {}).get('name') == 'wasmtime'
            and r.get('profile', {}).get('test') and r.get('executable')):
        paths.append(r['executable'])
paths = sorted(set(paths))
assert len(paths) == 1, paths
print(paths[0])
PY
)
sha256sum "$PMEM_TEST_BINARY" > "$PMEM_LOG_DIR/test-binary.sha256"
"$PMEM_TEST_BINARY" --list --ignored > "$PMEM_LOG_DIR/ignored-tests.txt"
```

This selects the existing object-table build with all three collectors, without
enabling moving offsets. These backend tests do not themselves compare collector
algorithms. Do not infer collector/PMem adapter integration from their results.

Run the five-test minimal qualification serially:

```sh
for pmem_test in \
  runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path \
  runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_commit_survives_reopen \
  runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_growth_survives_reopen \
  runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_zero_capacity_grows_after_reopen \
  runtime::transaction::persist::tests::dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen
do
  pmem_log="$PMEM_LOG_DIR/${pmem_test##*::}.log"
  numactl --physcpubind=0-7 --membind=0 "$PMEM_TEST_BINARY" \
    --exact "$pmem_test" --ignored --nocapture --test-threads=1 \
    2>&1 | tee "$pmem_log"
  python3 - "$pmem_log" "$pmem_test" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
assert 'test ' + sys.argv[2] + ' ... ok' in text, text
assert re.search(r'test result: ok\. 1 passed; 0 failed;', text), text
assert 'set WASMTIME_TEST_REAL_PMEM=1' not in text, text
PY
done
```

Set the environment exactly to `1`. Several small tests enable on variable
presence, so setting `0` does not disable them. Conversely, missing environment
can cause an ignored test to print a skip message and return success. Reject
zero-test matches and skipped/soft-success runs; do not report them as hardware
qualification.

## Explicit nonzero flush/fence execution witness

Source mode selection plus a passing real-fsdax mapping test exercises CLWB and
SFENCE. For a separate debugger witness without source instrumentation, use the
same debuginfo-enabled test binary and mapping test under GDB after the minimal
qualification. First verify assembly and retain it:

```sh
command -v objdump
objdump -Cd "$PMEM_TEST_BINARY" > "$PMEM_LOG_DIR/test-binary.disassembly"
rg -n '\b(clwb|clflushopt|clflush|sfence)\b' \
  "$PMEM_LOG_DIR/test-binary.disassembly" > "$PMEM_LOG_DIR/persist-instruction-sites.txt"
```

Assembly presence alone is not an execution trace. If GDB is available and
ptrace of an owned child is permitted, record entry into the real flush and fence
functions while the mapping test completes:

```sh
cat > "$PMEM_LOG_DIR/flush-witness.gdb" <<'GDB'
set pagination off
set confirm off
set breakpoint pending off
set $clwb_calls = 0
set $sfence_calls = 0
break wasmtime::runtime::vm::memory::tmemory::block_region::flush_clwb_range
commands
  silent
  set $clwb_calls = $clwb_calls + 1
  continue
end
break wasmtime::runtime::vm::memory::tmemory::block_region::sfence
commands
  silent
  set $sfence_calls = $sfence_calls + 1
  continue
end
run
printf "observed_clwb_range_calls=%d observed_sfence_calls=%d\n", $clwb_calls, $sfence_calls
if $clwb_calls < 1
  quit 3
end
if $sfence_calls < 1
  quit 4
end
if $_exitcode != 0
  quit 5
end
quit 0
GDB
gdb -q -nx -batch -x "$PMEM_LOG_DIR/flush-witness.gdb" \
  --args "$PMEM_TEST_BINARY" --exact \
  runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path \
  --ignored --nocapture --test-threads=1 \
  > "$PMEM_LOG_DIR/flush-witness.log" 2>&1
```

This is a function-entry witness tied to the checked nonzero flush ranges and
completion oracle, not a hardware persistence counter. For an instruction-level
witness, use the disassembled CLWB/SFENCE addresses in that same binary and
single-step those sites; record the instructions and PC transitions. Do not
claim that static disassembly or function-call counts measure cache lines
persisted, physical Optane traffic, or power-failure durability. An optimized
binary may inline or remove separately named symbols: unresolved breakpoints
must fail the witness, not be treated as a successful trace. GDB availability
and this execution witness were not tested during this read-only inventory.

`io_measurement` explicitly excludes the DAX CLWB/SFENCE wrappers. Its ordinary
mapped-file flush/fence counters cannot be used as native PMem instruction counts.
`strace` of `fsync`/`msync` likewise cannot observe user-space CLWB or SFENCE.

## Sized stress: source fix prepared, native execution pending

The initial inventory found two stress recovery paths selecting only `[41]`
while checking the count and samples of all published objects. That source
blocker is now resolved in a **parent-reviewed, test-only local patch**; it has
not been built or executed. The qualified GC comparison revision `8795edc61a`
and its remote measurement source remain unchanged. The parent will commit and
qualify these tests separately after the performance matrix.

Both paths now use `recover_published_stress_objects` to select every expected
ID from each writer's `(root_index, object_count)` inventory, using the same
root-partitioned ordinals 1..N that the writer publishes. Exact recovered counts
and all existing sample-byte checks remain intact. A new regular, nonhardware
regression publishes five actual file-backed array records across two root
partitions, checks single-root and combined recovery, validates every fixture
sample, and requires a missing expected publication to remain an error:

```text
runtime::transaction::persist::tests::dax_stress_recovery_selects_all_published_ids_and_validates_samples
```

After building the separate test-only revision, run this regression first
(without `--ignored`), followed by the five real-fsdax tests and then sized stress:

```sh
"$PMEM_TEST_BINARY" --exact \
  runtime::transaction::persist::tests::dax_stress_recovery_selects_all_published_ids_and_validates_samples \
  --nocapture --test-threads=1
```

The existing ignored stress test remains:

```text
runtime::transaction::persist::tests::dax_pmem_fsdax_persistent_data_stress
```

The mapping-test follow-up also asserts `RequireDaxPmem` and `X86Clwb` on x86,
checks unaligned cache-line crossings and a write ending exactly at the mapping
boundary, then compares every byte after reopening. Its strict stdout witness is
`dax_pmem_flush_boundary_witness`, including mode, flush kind, ranges and
`reopened_exact_bytes=true`. This strengthens the hardware-test oracle without
changing the production `PersistEngine`, adding a fallback, or claiming an
instruction counter. Execution remains pending with the parent.

Its supported environment and meaning:

| Variable | Meaning |
| --- | --- |
| `WASMTIME_TEST_REAL_PMEM=1` | Exact literal required by stress; missing/different values return without running. |
| `WASMTIME_TEST_DAX_PMEM_DIR` | Single owned fsdax root; set explicitly to avoid the legacy default path. |
| `WASMTIME_DAX_STRESS_DIRS` | Optional comma-separated root list overriding the single root. Do not include the unmounted pmem1. |
| `WASMTIME_DAX_STRESS_BYTES` | Per-root budget; decimal bytes or binary `K/KiB`, `M/MiB`, `G/GiB`, `T/TiB`. |
| `WASMTIME_DAX_STRESS_SEED` | Decimal or `0x` hexadecimal input seed; default `0x5eed_dacc_2026_0621`. The implementation also mixes PID/root index, so fixed input seed alone is not an identical cross-process workload guarantee. |
| `WASMTIME_DAX_STRESS_OBJECT_ONLY=1` | All target bytes allocated to objects; otherwise split target 45% object encoded bytes, 45% linear bytes, 10% nominal headroom. |
| `WASMTIME_DAX_STRESS_KEEP_FILES=1` | Preserve generated files for inspection; otherwise success cleans up its files. Failure may leave artifacts. |

The byte setting is not a hard file-size or physical-write cap. Object storage
reserves approximately twice the encoded target plus fixed overhead, and the
last generated record can overshoot the target. Encoded records use 20-byte
scalar slots for logical eight-byte array elements; logical and encoded bytes
are different metrics. Allow additional space for durable log/allocator metadata.

Deferred one-root commands, after qualifying the prepared patch and finishing
the GC measurements:

```sh
unset WASMTIME_DAX_STRESS_DIRS
export WASMTIME_DAX_STRESS_SEED=0x5eeddacc20260621
export WASMTIME_DAX_STRESS_OBJECT_ONLY=0
export WASMTIME_DAX_STRESS_KEEP_FILES=1
for pmem_budget in 256MiB 4GiB; do
  export WASMTIME_DAX_STRESS_BYTES="$pmem_budget"
  numactl --physcpubind=0-7 --membind=0 "$PMEM_TEST_BINARY" --exact \
    runtime::transaction::persist::tests::dax_pmem_fsdax_persistent_data_stress \
    --ignored --nocapture --test-threads=1 \
    2>&1 | tee "$PMEM_LOG_DIR/stress-$pmem_budget.log"
done
```

Require the `dax-stress root[0]` summary, positive object/linear sample counts,
matching published/recovered object counts, one passing test, and no config/skip
message. The helper catches some config errors and returns success; a harness
exit code by itself is insufficient. Retain raw logs and files on failure.

The object workload publishes deterministic scalar arrays in variable-size
buckets and checks the recovered object count plus selected payload byte samples.
The linear workload writes deterministic bytes in 1-MiB chunks, segments at 4 GiB,
then reopens each segment and checks samples at the beginning, middle, end and
64-MiB strides. These are sampled payload oracles, not exhaustive rereads of every
stored byte. The single-root object recovery is obtained from its log's recovery
snapshot; the linear path explicitly closes and reopens its backing. Optional
multi-root recovery requires independently mounted, DAX-verified owned roots and
is not part of this one-device run. None of these is a physical power-cut test.

Report this as **native DaxPmem backend qualification**, separately from the
Reference/Retained/Parallel FileBacked-on-fsdax comparison. No supported public
three-GC-plus-native-DaxPmem adapter is introduced or claimed.

## Inventory provenance

Inventory taken at local HEAD `d60d1b2a820b02cdfc6563a63cffa7bfbcaedb28` with
concurrent parent work possible. The source SHA-256 values actually read were:

| File under `crates/wasmtime/src/runtime/` | SHA-256 |
| --- | --- |
| `vm/memory/tmemory.rs` | `96897428fc06fcab1c927233097e26fe2c1539789cd8596a4c778ded0ce45c34` |
| `vm/memory/tmemory/block_region.rs` | `1770b3aa5bea89ffc865dc2c92acf014aca408801d299db3f15ddc65e3718202` |
| `transaction/persist.rs` | `41448927604dac1d81ddd8774197729f8e2017f63020682e902f3bdbb970e398` |
| `vm/memory/tmemory/recovery.rs` | `ed290622c1b0bc6a5b5b241ff26b5fbadab047fbfb08e16c6420bc43364c2a8d` |

The later prepared test-only patch has these source hashes, distinct from the
original inventory above:

| File under `crates/wasmtime/src/runtime/` | Prepared SHA-256 |
| --- | --- |
| `transaction/persist.rs` | `dba3b5630b1e1075fb25d2e406b4d3e5a9f03fdd70aefc87651805a0bc8da828` |
| `vm/memory/tmemory/block_region.rs` | `c6fee77682a0c6bc5028298feb896b7dcfa5c1222d45880e7251aa98a1cf780b` |

Only cfg(test) helpers/regression and the existing ignored mapping-test body
changed. Production source was checked unchanged. Scoped formatting and diff
checks passed; those checks are not native qualification.

Record the eventual tested revision, dirty status, toolchain, binary hash,
namespace/mount/file-DAX evidence, CPU binding, environment, exact test match,
raw stdout/stderr and assertion results. The remote build compiler initially
observed during setup differs from local qualification; use a deliberately
chosen pinned toolchain. This document records no new runtime results.
