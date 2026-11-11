# Native PMem instruction-execution witness

The separate debugger run on `192.168.89.253` passed on 2026-11-11 at 09:01 UTC.
The original `pmem-results/metadata.json` still records
`debugger_execution_witness: false`. Its bytes, instruction-site list, binary,
source files, manifest, and lockfile match their hashes before and after this
run. This receipt supplements the original baseline without rewriting it.

Evidence: [receipt.json](pmem-witness-results/20261111T090057Z/receipt.json),
[debugger output](pmem-witness-results/20261111T090057Z/no-capabilities.stdout),
[container configuration](pmem-witness-results/20261111T090057Z/no-capabilities-container.json),
[artifact hashes](pmem-witness-results/20261111T090057Z/artifact-sha256.json).

## Observed result

The baseline binary SHA-256 is
`9d7aa7689ef02c3a8ac97b031e94318261f19b6c9c337c141a78befc14d35846`.
The exact test was:

```text
runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path
```

It ran with `--exact --ignored --nocapture --test-threads=1` and reported:

```text
running 1 test
mode=RequireDaxPmem flush_kind=X86Clwb
reopened_exact_bytes=true
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2153 filtered out
PMEM_INFERIOR_EXIT=0
PMEM_ACTUAL_SITE_EXECUTION clwb=1 sfence=3
```

Both the container and inferior exited with code 0. The mapping test checked a
4096-byte real fsdax mapping, including writes crossing cache-line boundaries.
The mount is `/dev/pmem0`, XFS with `dax=always`.

| Instruction | ELF address | Bytes | Verified PC advance |
| --- | --- | --- | --- |
| CLWB in `DaxPmemMapping::flush` | `0xa4d790` | `660fae36` | 4 bytes |
| SFENCE in the mapping test | `0xaf43d2` | `0faef8` | 3 bytes |
| SFENCE in the mapping test | `0xaf44e3` | `0faef8` | 3 bytes |
| SFENCE in the mapping test | `0xaf45f6` | `0faef8` | 3 bytes |

GDB resolves the executable's ASLR load bias from the inferior's own mappings,
sets breakpoints at the recorded instruction addresses, checks each decoded
opcode, disables that breakpoint, and single-steps the instruction. A hit counts
only after the same thread reaches the instruction's expected next PC. The
receipt contains runtime addresses and the before/after PCs. Each breakpoint
is disabled after its first execution; counts are positive lower bounds, not
total flush counts or timing measurements.

This establishes instruction execution plus the test's reopen checks. It does
not establish power-cut durability and supplies no GC performance measurement.

## Isolation and retained artifacts

GDB 15.1 and numactl 2.0.18 were installed inside a disposable Ubuntu 24.04
Docker image. No host package was installed; the postflight check still finds
no host `gdb`. The image ID and build/package logs are archived with the receipt.
The image remains cached for a later final-source witness.

The successful first attempt used UID/GID `1000:1000`, an independent PID
namespace, `--network none`, a read-only root filesystem, read-only source,
target and debugger-input binds, `--cap-drop ALL`, and `no-new-privileges`.
SYS_PTRACE was not needed or added. Docker cpusets restrict CPUs to `0-7` and
memory nodes to `0`; the debugger's `/proc/self/status` confirms both effective
sets. This avoids changing Docker's default seccomp policy for NUMA syscalls.

Only a fresh user-owned child under
`/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/` was writable for PMem
files, with an ephemeral `/tmp` tmpfs. The container was removed. The mapping
test removed its data file; the owned PMem child retains only `execution.json`.
Remote logs remain under
`~/.cache/wasmtime-gc-comparison/pmem-witness-results/20261111T090057Z/`.

## Reuse with an already-built final binary

From the repository worktree:

```sh
python3 experiments/transaction-components/gc-comparison/remote_pmem_witness.py
```

The script builds the debugger image, verifies existing input hashes, runs only
the exact mapping test, and copies a separate receipt into a fresh timestamped
`pmem-witness-results/` child. It invokes no Cargo, native-code build, GC
benchmark, host package installer, or PMem namespace formatter. A SYS_PTRACE
retry is permitted only after an actual ptrace-denial diagnostic; it is not
used in the recorded baseline run.

For final-source qualification, first capture that binary's own
`metadata.json` and `instruction-sites.json` in a new input set. Supply it using
`--baseline-dir /path/to/new/input-set`, and use
`--remote-work /path/to/new/remote/workspace` when appropriate. The remote
workspace must contain `src/`, `target/`, and the matching `pmem-results/` input
files. The metadata must pin the binary, two source files, root manifest and
lockfile, and must retain its original debugger-false flag. The witness script
never transfers the baseline's execution claim to a changed binary or source.
Keep GC timing runs stopped while collecting this debugger witness.
