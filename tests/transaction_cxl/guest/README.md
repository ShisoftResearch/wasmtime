# Linux CXL fsdax guest and cold recovery

All generated artifacts stay in `/home/shisoft/.cache/wasmtime-cxl-failures/guest/`.
No sudo, system installs, runtime/model/service edits, or commits. Build dependencies:
Python 3.11+, apt metadata/network, dpkg-deb, static BusyBox, gcc/static libc,
cpio, strip, kmod, mkfs.ext4, and readable matching host kernel modules.

```sh
python3 tests/transaction_cxl/setup.py build
python3 tests/transaction_cxl/setup.py run
python3 tests/transaction_cxl/setup.py run --mode prepare --fresh
```

The root-only `/boot/vmlinuz-7.0.0-43-generic` is not read. Build extracts the matching
unsigned Ubuntu kernel package and userland into the cache, includes module
transitive dependencies and ldd libraries, and records package SHA256 values.
`provenance.json` checks CXLMemSim tree `a9d46ecce92830455a666fb3b836fe67e6b2e245`'s
`lib/qemu` gitlink against `d986b2f591c00cbf4e676863ba8199523ceda3f0` using the supplied
`/home/shisoft/.cache/cxlmemsim-assessment-1gmyuh4p/tree.json`.

## Guest modes and controller boundaries

All modes create the volatile CXL decoder region. Only smoke/prepare initialize
namespace/filesystem metadata. Existing namespace labels must reappear for all
other modes; those modes never call create-namespace or mkfs.

| Mode | Behavior |
|---|---|
| `smoke` (default) | Fresh backing, fsdax namespace, ext4; strict mapped DAX smoke probe; power off. |
| `prepare --fresh` | New backing only; format; allocate one 4096-byte word file; aligned eight-byte baseline `0x1111111111111111`, CLWB/SFENCE, fsync file/directory; clean shutdown. |
| `dirty` | Existing fs only; reopen word without resizing/creating; store `0x2222222222222222` without WB/fence; print READY and hold forever without cleanup. |
| `fenced` | Same existing word; eight-byte store, CPUID-qualified CLWB (CLFLUSH fallback), SFENCE; print READY and hold forever without cleanup. |
| `recover` | Existing fs only; raw-word oracle mounts `ro,noload,dax=always`; opens O_RDONLY; reads without stores, truncation, msync or filesystem sync. Optional `--value` asserts expected value. |

The word probe requires `STATX_ATTR_DAX` and `MAP_SHARED_VALIDATE|MAP_SYNC`.
`BASELINE_ACK_STABLE` acknowledges prepare's baseline; `FENCE_ACK` reports the
workload fence return. There is no buffered-mmap fallback.

Kernel arguments: `cxl.mode=...`, `cxl.fresh=1`, `cxl.hold=1`, `cxl.value=0x...`.
With `--hold`, the guest emits `FILESYSTEM_READY` and `WAITING_FOR_GO`, then waits
for `GO\n` on ttyS0 before `WORKLOAD_START`. The controller must arm cuts/faults
only at that gate. Dirty/fenced emit `READY mode=...` after the workload and then
pause without close/munmap/msync/fsync/sync. The controller QMP-stops, SIGKILLs
and reaps QEMU, then calls service powercut/restart with execution_stopped=true.
Recovery uses a fresh QEMU/CPU state and new service connection.

## Launch/reuse APIs

`setup.py start` launches a controllable detached QEMU and returns its output
path. `run` waits for a clean PASS and poweroff; use `start` for held workloads.
Python `setup.start(setup.parser().parse_args([...]))` returns a `Guest` with
`wait_for`, `go`, `qmp`, `cut`, `proc`, `out`, and `backing`. Logs and sockets:
`serial.log`, `qemu.log`, `console.sock`, `qmp.sock`, `pid`, `launch.json`.

```sh
python3 tests/transaction_cxl/setup.py start --mode dirty --hold \
  --reuse-run-dir /home/shisoft/.cache/wasmtime-cxl-failures/guest/run-kg892ofj
```

Alternatively pass both `--pmem PATH --lsa PATH`; reuse paths must be inside the
cache. Each launch uses a new output directory (`--run-dir` must not exist).
Reuse is rejected for smoke/prepare, and dirty/fenced/recover require reuse.
Prepare requires `--fresh` and freshly created backing, preventing accidental
format of an existing image. `--kernel-arg` appends non-CXL kernel parameters;
mode/fresh/value/hold have dedicated options. `--qemu`, repeated `--qemu-arg`,
and `--vcpus 1|2` select alternate emulators/configurations. Default is one vCPU,
TCG thread=single. Strict patched QEMU requires that profile.

Topology: q35, one CXL host bridge/root port, persistent Type 3 `sn=1`, 512 MiB
pmem, 2 MiB LSA, 1 GiB CFMWS, 1 GiB guest RAM. `hypervisor=off` permits Linux
7.0's CXL cache-invalidation policy; the kernel is unmodified. `--map=mem` keeps
namespace struct-page metadata in guest RAM while the file remains fsdax; map=dev
caused millions of avoidable metadata RPCs. Nonfatal dirty-shutdown/GPF warnings
are retained in logs and do not qualify device dirty-shutdown tracking.

## Strict native word proof (actually run)

```sh
python3 tests/transaction_cxl/guest/native_cycle.py \
  --baseline /home/shisoft/.cache/wasmtime-cxl-failures/guest/run-kg892ofj
```

This runner starts the existing main-owned `sim.server`, imports the clean stock
pmem and LSA into **separate** `durable` and `durable.lsa`, and runs the patched
binary `/home/shisoft/.cache/wasmtime-cxl-failures/qemu/build/qemu-system-x86_64`
with CXL_PERSIST_STRICT=1, TCP transport, single-vCPU TCG. No strict-mode mkfs.
The baseline import qualifies preexisting durable storage, not provisioning
persistence. Each case receives a sparse copy of the same baseline; no formats
per cut. Native opcodes are read=0, store=1, writeback=14, fence=5.

Successful evidence: `native-cuts-d3nndx8k/report.json` under the guest cache.

| Case | Fresh guest recovery | WB | Fence | Persisted 8-byte units |
|---|---|---:|---:|---:|
| dirty | `0x1111111111111111` | 0 | 22 | 0 |
| fenced | `0x2222222222222222` | 1 (64 bytes) | 23 | 8 |

The fence totals include kernel/setup/recovery fences. Both cases have exactly
one service workload store of the new eight-byte value at CXL DPA 35975168.
Both new recovery boots have **zero stores/writebacks** in their service epoch.
`service_evidence` includes all counts, the store/writeback event, authoritative
durable word, whole-durable-image SHA256, and read-only recovery counts. Raw
`events.jsonl`, guest serial logs, QMP/service lifecycle files and durable images
are preserved. `evidence.py RUN` independently revalidates/enriches this report.

Earlier `cuts-44uu4yxu/report.json` is a stock-only controller test: both cases
recover the new word, expressly **not persistence proof**. `run-ysxglfew`,
`run-orrmls6u`, `run-dj6_o0kx` are original stock fsdax/MAP_SYNC smoke successes.
Failed native attempts `native-cuts-rzu5nw0n` (map=dev RPC flood, controller-stopped)
and `native-cuts-8d3cjc_b` (host ENOSPC interrupted recovery) are not proof.
Completed private cache images were sparsified byte-for-byte to relieve space.

## Production Wasmtime fixture

```sh
python3 tests/transaction_cxl/setup.py build --fixture-bin /path/to/wasmtime-test-binary
python3 tests/transaction_cxl/guest/fixture_cycle.py \
  --baseline /home/shisoft/.cache/wasmtime-cxl-failures/guest/run-kg892ofj
```

Build strips directly to the cached copy (never modifies the original), records
its SHA256, and includes dynamic dependencies. Fixture modes use
`--fixture-action seed|update|read|gc` and optional `--fixture-hold`. Exact test:
`runtime::transaction::cxl_failure_tests::cxl_native_guest_fixture`, invoked with
`--ignored --exact NAME --nocapture`; env CXL_GUEST_STORE_DIR=/mnt/cxl/store,
CXL_GUEST_ACTION=action, CXL_GUEST_HOLD=0|1. It runs actual production file-backed
transaction storage on ext4 fsdax, without attaching the Rust simulator.

**Fixture recovery mounts RW with normal ext4 journal replay**, because actual
open_transaction_storage opens O_RDWR and may persist log repairs. This is
intentionally distinct from the raw-word `ro,noload` oracle. Fixture read/GC
repair writes therefore belong to the fault model and service trace. The fixture
controller cuts after ACK while mappings remain live, discards CPU state, restarts
the service, and checks read41 after seed / read42 after update or GC. It does not
claim an unacknowledged commit or torn-GC schedule from these ACK-boundary cuts.
Consult each `fixture-cuts-*/report.json` for actual completion, not this API.

## External service adapter / counters

`controller.py --plan --qemu PATH` prints a generic hook API. `--hook '["adapter"]'`
receives STAGE CASE: baseline-snapshot, case-reset, arm, before-cut,
powercut-restore, verify. Environment CXL_GUEST_SUITE/RUN/BASELINE/CASE/EXPECT
locates artifacts. The adapter must restore a separate durable baseline before
case boot, arm after FILESYSTEM_READY, discard volatile state after CPU death,
and independently verify trace/shadow evidence. Stock `--functional-stock` never
claims persistence. The provided native runners use the main service API directly.

`--counter-command ACTUAL_QMP_COMMAND --counter-arguments '{}'` captures a raw
patched QMP response in wait-mode runs; QMP errors fail the run. `query-status`
was transport-tested only, not a persistence counter. Current patched QEMU has
no QMP persistence counters: the native runners use the Python service's counters
and trace. CLWB/SFENCE execution on stock file backing alone is not persistence,
power-loss, cache-ordering, or crash-consistency evidence.

## Frozen first-proof checkpoint (no TRG5 qualification)

No further guest GC runs were launched after the successful update/read proof.
`/home/shisoft/.cache/wasmtime-cxl-failures/guest/frozen-pre-trg5/manifest.json`
indexes the positive reports separately from all excluded attempts, records build
profiles and source limitations, and identifies immutable cached copies of the
ELF, initramfs, kernel, QEMU, and guest-side sources.

Exact executed artifact identities:

* stripped Wasmtime fixture SHA256:
  `0b3a6bbca5a0fd9c1f73a147d5f4761b8223d3b3037fe76ffaf3e705ae087b96`
  (GNU build ID `aa921db88b4962cc8f3b703138879467753aec60`);
* strict QEMU SHA256:
  `20879fa71f6f6703741b91e10f2064171c3f0ac8b698957bc6ee5dd3fbe87d7a`;
* final guest initramfs SHA256:
  `6e1536a466d591f40f81d1d5f2d228759f0cd76a9d17b41ddb7500964316f0fe`.

Rust build profile supplied by its worker: debug `wasmtime --lib` test executable,
features `transaction,transaction-address-offset`; exact ignored fixture name
above. Build command was:

```sh
CARGO_TARGET_DIR=/home/shisoft/Dropbox/Code/Research/wasmtime/target \
  cargo test -p wasmtime --lib --features transaction,transaction-address-offset \
  cxl_native_guest_fixture -- --ignored --nocapture
```

That command against later source **does not reproduce this old binary**. The
worktree base commit was `3bd0c7033e7c1c1fcad68fa126c05479b782b58c`, with uncommitted
research changes. No exact dirty Rust source snapshot was captured at build time;
the base commit is not an exact source identity. The Rust worker confirmed this
packaged fixture and seed predate the TRG5 publication-protocol edits (TRG4).
Frozen ELF/initramfs hashes are the exact artifact identity. Never combine this
seed with a newly rebuilt TRG5 binary or claim the current fix qualified by it.

Successful actual production evidence:
`fixture-cuts-vyi9u6zb/report.json`, update ACK42 followed by fresh-guest cold
read42, after QMP stop/SIGKILL/reap/service powercut/restart. The fixture's log
passed STATX_ATTR_DAX and MAP_SHARED_VALIDATE|MAP_SYNC in both boots. This
object-only module does not create a separate memory file: log existence and
DAX are mandatory; a memory file is validated only when one exists. No fake
memory file is created.

Before-cut service counters: 1,063,547 stores, 360,448 writebacks, 88 fences,
2,883,584 persisted eight-byte units (includes filesystem/open/action traffic).
The post-cut durable-image SHA256 was
`e752e63ab6679b46f28e94d7ca92a33a92638d600baf029fb7906d3e87c084d9`.
Recovery ran on `rw,dax=always` and returned ACK read42; repairs are permitted.

This qualifies actual checked **FileBacked storage on fsdax**, whose Linux
persistence operations reached the patched QEMU/service domain. It does not
qualify the Rust native CLWB backend, the later TRG5 fix, initial filesystem or
application provisioning durability, torn-commit schedules, or a guest GC cut.
The stock-seeded application baseline is `fixture-bootstrap-bdbo3hgv/seed` (ACK41,
clean PASS). Native initial seed `fixture-cuts-v2vmwnol` was stopped before ACK;
`fixture-cuts-36eg_f2x` failed the now-corrected optional-memory-file preflight.
Those failed reports remain excluded; they are not mixed with the positive proof.

Reproduce using the frozen artifacts, **without rebuilding current Rust**:

```sh
guest_checkpoint=/home/shisoft/.cache/wasmtime-cxl-failures/guest/frozen-pre-trg5
qemu_firmware=/home/shisoft/.cache/wasmtime-cxl-failures/qemu/qemu-cxl-type2-d986b2f591c00cbf4e676863ba8199523ceda3f0/pc-bios
python3 tests/transaction_cxl/guest/native_cycle.py \
  --baseline /home/shisoft/.cache/wasmtime-cxl-failures/guest/run-kg892ofj \
  --qemu "$guest_checkpoint/qemu-system-x86_64" \
  --qemu-arg=-L --qemu-arg="$qemu_firmware" \
  --initrd "$guest_checkpoint/initramfs.cpio.gz" \
  --kernel-image "$guest_checkpoint/vmlinuz"
python3 tests/transaction_cxl/guest/fixture_cycle.py \
  --baseline /home/shisoft/.cache/wasmtime-cxl-failures/guest/fixture-bootstrap-bdbo3hgv/seed \
  --application-baseline --through update \
  --qemu "$guest_checkpoint/qemu-system-x86_64" \
  --qemu-arg=-L --qemu-arg="$qemu_firmware" \
  --initrd "$guest_checkpoint/initramfs.cpio.gz" \
  --kernel-image "$guest_checkpoint/vmlinuz"
```

The runners start the main-owned service, select its ephemeral TCP port, and set
the strict transport environment themselves. Each run writes a new directory;
no existing baseline is formatted. The commands above are documented for a
future explicit rerun; they were not run again during checkpoint freeze.
To recreate the application seed on stock QEMU without reformatting the filesystem:

```sh
guest_cache=/home/shisoft/.cache/wasmtime-cxl-failures/guest
seed_storage=$(mktemp -d "$guest_cache/reseed-XXXXXXXX")
cp --sparse=always "$guest_cache/run-kg892ofj/pmem" "$seed_storage/pmem"
cp --sparse=always "$guest_cache/run-kg892ofj/lsa" "$seed_storage/lsa"
python3 tests/transaction_cxl/setup.py run --mode fenced --fixture-action seed \
  --pmem "$seed_storage/pmem" --lsa "$seed_storage/lsa" \
  --run-dir "$seed_storage/seed" \
  --initrd "$guest_checkpoint/initramfs.cpio.gz" \
  --kernel-image "$guest_checkpoint/vmlinuz"
# Substitute --baseline "$seed_storage/seed" in fixture_cycle.py above.
```
