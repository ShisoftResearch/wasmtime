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
  --application-baseline --backend file --through update \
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

## Dedicated public native backend qualification

The new ignored helper selects `TransactionStorageConfig::CxlPmem`,
`OptanePmem`, or `FileBacked` through `Store::configure_transaction_components`.
`CXL_GUEST_BACKEND=cxl|optane|file` selects the policy explicitly. With
`transaction-storage-cxl` compiled, an absent backend variable defaults to CXL;
otherwise it defaults to file for legacy host fixture use. Native policies never
fall back to FileBacked on feature, DAX, topology, or cleanup-identity failure.
The in-process mapped-crash tests retain their existing file-backed body.

Guest `cxl.backend=cxl|optane|file` exports that variable before the fixture.
`fixture_cycle.py --backend cxl --initialize-cxl-health` provisions a fresh
filesystem and native-CXL seed under one unchanged health authority, then
requires native backend verification in workload/recovery boots. Native mode
rejects `--baseline`, FileBacked seeds, and application health imports. Use `--backend file` explicitly when reproducing
older FileBacked-only frozen checkpoints above; those are historical FileBacked
results, not native-backend qualification. `--output-root` can place fresh runs
under `/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/`.

After public configuration succeeds, the helper checks the actual shared
storage backend and `TxDurableLog::cleanup_identity()`. CXL must be
`Reopenable { backend: CxlPmem, ... }` (printed as `ReopenableCxlPmem`); Optane
must carry the native DAX cleanup identity. The console prints
`BACKEND_VERIFIED backend=cxl cleanup=ReopenableCxlPmem`, then
`READY action=... backend=cxl`. These assertions precede the application ACK;
the controller requires the CXL assertion in both seed and fresh recovery.
The native CXL log path uses cache-line writeback/SFENCE, rather than treating
CXL as an alias of the checked msync/fdatasync FileBacked log.

Required feature profile for the first offset build is
`transaction-address-offset,transaction-gc-retained,transaction-storage-cxl`
(optionally also `transaction-storage-optane`, without using Optane hardware).
A new native-backend manifest/storage format requires fresh CXL-native seed41,
never reuse an older FileBacked or pre-native seed. Stock QEMU is permitted only
for the no-application filesystem bootstrap. Native Create must run under the
DSC-capable patched QEMU and CXL service; stock QEMU without real health commands
cannot create a qualified native manifest. Provisioning power-loss schedules
remain excluded. Use single-vCPU TCG/service execution for seed41 and update
ACK42, discard CPU state, complete normal GPF/powercut/restart, and check fresh
native Open/read41/read42. GC is optional
and is not implied by a passing update/read result.

The initial actual topology probe is retained in cache at
`native-backend/t1/serial.log` and `native-backend/topology.json`. It boots the
existing raw-word filesystem read-only and dumps real kernel paths without
selecting a fake sysfs root. Linux 7.0 exposes:

* PFN `pfn0.1` pointing to namespace0.0, bound to `nd_pmem`;
* namespace0.0 `modalias=nd:t5`, `nstype=5`, `mode=memory`;
* region0 `nstype=5`, `modalias=nd:t2`, `persistence_domain=memory_controller`;
* NVDIMM bus provider `CXL`, mapping0 to nmem0;
* nmem0 `cxl/provider=pmem0`, bound through the real `cxl_nvdimm` provider.

The matching installed Linux UAPI declares ND_DEVICE_NAMESPACE_PMEM=5. This
probe caught the initial synthetic-fixture assumption `nd:t4`/4; that runtime
validator correction belongs to its owning worker and must be built before
native CXL provisioning. No DAX or topology checks are bypassed in this guest.
That initial old-QEMU probe did not expose a dirty_shutdown counter and logged a
GPF setup warning, so it is topology evidence only and cannot qualify native
CxlPmem. The current native contract requires real DSC, namespace UUID, and device
serial identity in the application manifest. Missing/unknown or changed health
must reject before native log repair. Neither a sysfs persistence-domain string
alone nor a missing DSC interpreted as zero is accepted.

The DSC-capable qualification controller starts `sim.server --profile cxl
--initialize-cxl-health` on fresh blank media and creates the namespace and
filesystem under that same live health authority. The health sidecar is
initialized once, before any filesystem or public native Create operation. It never
initializes or rebaselines health on application reopen or imports a native
application snapshot with newly invented health. QEMU uses
`CXL_PERSIST_PROFILE=cxl` and the strict single-vCPU TCP pipeline; GET_HEALTH,
GET_SHUTDOWN_STATE, and SET_SHUTDOWN_STATE must expose real Linux DSC/device IDs.
Native log capacity defaults to 64 blocks; `CXL_GUEST_LOG_BLOCKS` accepts an
explicit nonzero override. File-backed helper default remains 256 blocks.

`--failed-gpf-check` adds one live native update after healthy recovery. After
its ACK, the controller stops/kills/reaps all guest execution, requests failed
GPF with a zero-unit media prefix, restarts the service, and requires fresh
public native Open to reject on sticky DSC1 without an ACK. A later normal
shutdown must not clear that failure evidence. This is a rejection test, not
permission to repair or continue after disaster. Each guest stage is bounded
by `--timeout` (default 300 seconds). The model gate for this contract is the
18/18 CxlDomain run `cxldomain-evidence-iizzco2a`; native results are reported
separately from model and service unit tests.

For the actual native v7-health qualification, use the freshly packaged native
initramfs and DSC-capable QEMU, not an older frozen FileBacked fixture:

```sh
python3 tests/transaction_cxl/guest/fixture_cycle.py \
  --backend cxl --initialize-cxl-health --through update --failed-gpf-check \
  --output-root /home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend \
  --initrd /path/inside/guest/cache/to/new-native-initrd.gz \
  --kernel-image /path/inside/guest/cache/to/vmlinuz \
  --qemu /path/to/DSC-capable-qemu-system-x86_64
```

Every native run starts with blank media and new health. Namespace labels,
filesystem, application manifest and later Open see the same UUID-derived
serial; no stock serial-1 labels are imported under a new serial. Initial
filesystem/application provisioning crash durability remains excluded. A pass
marker alone is not normal shutdown: the controller waits for QEMU exit using
the configured timeout and confirms health `armed=false`, `dsc=0`, `failed=false`
after filesystem prepare and healthy recovery. The earlier attempted import
`native-backend/c-81b7ppbx` failed before the fixture because old labels did not
activate `/dev/pmem0`; `native-backend/c-s9m0sh7b` reached filesystem baseline but
its old 15-second shutdown wait expired. Both failed reports remain separate.

The first strict-health fresh-filesystem run `native-backend/c-56fdf0ht` (p3)
verified public `CxlPmem` and `ReopenableCxlPmem`, then ACKed seed41 in 92.1
seconds. It did **not** qualify recovery: after successful normal GPF/cut the
namespace reappeared as raw and ext4 mount failed before the Rust Open helper.
Read-only diagnostics found the PFN superblock signature at DPA4096 in the
store trace, 512 eight-byte PFN stores, followed by a fence with watermark0 and
completed_units0 and no PFN writeback/protected acceptance. The media signature
was zero after cut. See cache `native-backend/p3-pfn-diagnostics.json`,
`p3-pfn-loss-summary.json`, and `p3-pfn-events.jsonl`. This exposed the emulator's
missing non-temporal-store acceptance path, not permission to weaken DAX,
reformat application storage, or treat cached stores as implicitly persistent.
The failed image/health/report remain preserved. Native recovery and GC are
unqualified by p3; a new qualification requires the separately gated exact-range
NT-store model and QEMU/service implementation.

The corrected native controller also checks the authoritative media PFN
signature at DPA4096 after completed filesystem normal exit, then explicitly
performs successful service powercut/restart before application seed. This
clears service-visible CPU-only state that a normal GPF alone does not discard.
It repeats this cache-discard boundary after each healthy read guest exits.
These are classified as validation reboot boundaries after completed normal
GPF, separately from the ACK-boundary cuts and the failed-GPF case. A visible-only
PFN header cannot pass the pre-seed media oracle or reach native Create.

### P5 completed functional scope and late mapping correction

`native-backend/g/c-tizrdk2v/report.json` passed seed41/cold41,
update42/cold42, native GC complete with 3 reclaimed chunks/cold42, and failed
GPF sticky DSC1/public Open refusal without ACK. Exact artifacts and stable
namespace/device identity are in `native-backend/manifest-p5.json` and
`final-verification-p5.json`. The final QEMU ELF is
`db8dfe172c8998cd1c5c1ae3f68fc1714bddb1d7dd1a26bfc60ecf6779bc61d3`;
the native fixture is
`a44bd92887e7b6e28542d1e9a06a4ee7d073c6c27745fccf03a2909140a4bbec`.

Late source review found the executed native mapper used MAP_SHARED without
MAP_SHARED_VALIDATE|MAP_SYNC. P5 therefore remains an artifact-scoped functional
native CLWB/SFENCE/GPF/GC/DSC result, **not native MAP_SYNC page-fault metadata
qualification**. The separate `/word` MAP_SYNC check does not establish flags
on the Rust runtime's mappings. The P5 manifest records this exclusion; its
DSC1/failed health must never be reset or reconstructed to replay an earlier
baseline. No pre-failed-GPF whole-media+LSA+health checkpoint was captured.

The updated ignored native helper inspects its own `/proc/self/smaps` after
public native configuration and before BACKEND/READY/ACK. At least one writable
VMA for its canonical log file is mandatory, and every matching writable log
VMA must carry `sf` (VM_SYNC) and `sh` (VM_SHARED). It prints NATIVE_LOG_VMA plus
NATIVE_MAP_SYNC_VERIFIED. This inspects the actual Rust process rather than an
independent mapper or a monitor race. FileBacked mode is excluded from this
assertion. Guest `cxl.store_dir=/mnt/cxl/...` optionally selects a distinct store
directory, defaulting to `/mnt/cxl/store`.

The authorized efficient P6 route copies the entire **closed** P5 media, LSA,
and original health sidecar, preserving UUID and DSC1. It starts the CXL service
without health bootstrap/reset and creates only a new application under
`/mnt/cxl/map-sync`; the old application log and manifest remain content-hash
checked and untouched. A fresh Create may bind the known current counter1 for
its new manifest; this does not rebaseline or permit recovery of the old
counter0 application. Corrected actual-mapper builds and a new qualified P6
result are required before claiming native MAP_SYNC fault-metadata semantics.

### P6 final actual-native MAP_SYNC proof — complete, 2026-11-14

**PASS**, finished `2026-11-14T06:03:17.465859Z`:

* result: `/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/m/s-ae4a8dgc/report.json`;
* artifact/proof manifest: `/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/manifest-p6.json`;
* independent final verifier: `/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/final-verification-p6.json`.

All four actual Rust process launches—native Create/seed41, cold Open/update42,
cold Open/GC with **3 reclaimed chunks**, and final cold Open/read42—reported
writable canonical `/mnt/cxl/map-sync/log` VMAs with `sf` and `sh`, followed by
NATIVE_MAP_SYNC_VERIFIED before BACKEND/ACK. Each held action was stopped/killed
before normal GPF/cut/restart. The final read completed normal shutdown. This
qualifies the corrected native factory mapping flags and functional cold
Create/Open/retirement behavior; it is not a claim that every intermediate
page-fault or transaction/GC crash point, physical hardware, or Optane was tested.

P6 copied the entire closed P5 media, LSA and original health sidecar. It never
bootstrapped/reset health or reopened/rebaselined the old application. The new
application bound existing DSC1 history under the same authority UUID
`7c7eef37-3d54-44f5-a6db-309faae96de5`. Final health remained DSC1, failed-history
true, armed=false. Before/after hashes prove the old log and module-manifest
unchanged; the original source media, LSA and health hashes were also rechecked
and unchanged. Old file SHA256 values:

* `/cxl/store/log`: `7cdadb0ecef0c3f981d2427bf217860c0b6d3a13bcf02bbac222845151f31d7c`;
* `/cxl/store/log.module`: `288c5d31ed710a7088f5955d424ce0d0487e89b011b2c5bdd109b77f9ce9fd8e`.

Exact executed P6 artifact SHA256:

* stripped fixture: `58be160086dc067a77ebc9ed28f9832c2711b4a893917d5708b0796f40f0a411`;
* unstripped 4052 build: `23c2a9c86aca017abd324713066bc21d2604516f732bbc84024bfedbea23758a`;
* initramfs: `06dd024b5bffbbb9c6b10c6db995f4b3be3e483f2e5435890cf3b9550f91a711`;
* QEMU: `db8dfe172c8998cd1c5c1ae3f68fc1714bddb1d7dd1a26bfc60ecf6779bc61d3`.

Runtime/helper source checkpoint at packaging:
`0b95aeabba3ec3305e6832e003fb6caedd74b0bb`. The executed ELF hashes identify the
artifacts; guest init/runner source is committed separately by the coordinator.
Build profile: transaction-address-offset, transaction-gc-retained,
transaction-storage-cxl, transaction-storage-optane; only CXL was used. P5 remains
pre-MAP_SYNC functional CXL/GC/DSC-refusal evidence; **only P6 supplies the actual
native `sf` mapping proof**. No pre-failed-GPF clean health was invented or reset.

Reproduce from frozen P6 artifacts into a new output directory, without rebuilding
or changing the closed source snapshot (the command is documented, not rerun):

```sh
guest_cache=/home/shisoft/.cache/wasmtime-cxl-failures/guest
native_pack="$guest_cache/native-backend/p6"
qemu_firmware=/home/shisoft/.cache/wasmtime-cxl-failures/qemu/qemu-cxl-type2-d986b2f591c00cbf4e676863ba8199523ceda3f0/pc-bios
python3 tests/transaction_cxl/guest/map_sync_cycle.py \
  --snapshot "$guest_cache/native-backend/g/c-tizrdk2v" \
  --qemu "$native_pack/qemu" --qemu-arg=-L --qemu-arg="$qemu_firmware" \
  --initrd "$native_pack/initrd.gz" --kernel-image "$native_pack/vmlinuz" \
  --output-root "$guest_cache/native-backend/m" --timeout 600
```
