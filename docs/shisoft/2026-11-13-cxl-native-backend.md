# Dedicated CXL persistent-memory backend

The checked transaction adapter has independent `CxlPmem`, `OptanePmem`, and
`FileBacked` storage choices. Native choices share the DAX block layout, allocator,
transaction logging and persistent GC; media qualification and recovery admission
are separate policies. CXL is not an alias for file persistence or Optane.

## Select the backend

Compile `wasmtime` with `transaction-storage-cxl`. Enable
`transaction-storage-optane` as well if the same embedding must select either
native policy. Other component features continue to select addressing, CC,
visibility, logging and collector implementations independently.

```rust
use wasmtime::{TransactionComponentConfig, TransactionStorageConfig,
               TransactionStorageMode};

let components = TransactionComponentConfig::new(
    TransactionStorageConfig::CxlPmem {
        memory_path: "/mnt/cxl/app.memory".into(),
        log_path: "/mnt/cxl/app.log".into(),
        mode: TransactionStorageMode::Create { log_blocks: 64 },
    },
);
store.configure_transaction_components(&module, &components)?;
```

Use `TransactionStorageMode::Open` with the same paths and exact module bytes
for recovery. `OptanePmem` has the same fields. A missing compilation feature,
unsupported topology, unhealthy device, or non-DAX file is an error; there is no
fallback. Native checked storage currently accepts transactional object roots.
Modules with transactional linear memory are rejected before file creation;
`memory_path` reserves the path rather than creating a dummy memory file.

## Persistence contract

1. Qualify the backing filesystem through the opened FD's device, Linux sysfs
   namespace/region and mapped DIMMs. Creation first checks the existing parent,
   then checks the actual opened regular file for fsdax and topology before mapping.
2. Real native writable mappings require `MAP_SHARED_VALIDATE | MAP_SYNC`,
   including reopen, fixed windows and remap. The immutable mapping policy
   survives aliases and remapping; unsupported MAP_SYNC fails without fallback.
   Ordinary FileBacked/research mappings retain their existing policy. This
   filesystem offset/fault-metadata guarantee is separate from the hardware
   protected-domain premise in the TLA+ model.
3. CXL requires the CXL NVDIMM bus/provider, `cxl_nvdimm`, and Linux's advertised
   protected `memory_controller` domain. Optane requires Intel NFIT topology
   and a supported protected persistence domain. Neither accepts the other.
4. Write back cache lines with the existing native x86 persistence engine and
   order completion with SFENCE. File creation/namespace metadata still uses
   filesystem synchronization. Mapped transaction data does not use the
   FileBacked msync/fdatasync path.
5. CXL Global Persistent Flush is a platform/device operation during power
   failure or shutdown, not a software mailbox required on every commit.
   Acknowledgement means data reached the advertised protected domain; it need
   not already be on media.
6. Save the persistent namespace UUID, stable serial and individual shutdown
   counter of every mapped CXL device in the module manifest at creation. Device
   ordering and volatile sysfs names are excluded from that identity. Missing,
   ambiguous or unusable evidence is rejected.
7. On reopen, verify backend, module, collector and unchanged health baseline
   **before** opening the mapped log for recovery/repair. A failed GPF can lose
   acknowledged data; changed counters cause refusal instead of pretending the
   old data remains durable. Reopening never resets or adopts a new baseline.

Linux exposes a probe-time shutdown count. The caller must exclude in-session
device resets, hotplug and platform reconfiguration; this implementation is not
a live fault-management service. Caller-owned exclusive storage access remains
required. All previous manifest formats are rejected; no compatibility path is
provided. The DAX allocator retains its TRG5 publication protocol.

Shared execution ownership and allocator locks are preserved during native
creation, recovery, attachment and pending-GC adoption. CXL cleanup authority
retains a distinct backend identity throughout those paths.

## Model and simulator

Astra checked the persistence-domain design before implementation. Eighteen TLC
configurations passed their expected outcomes: three safe configurations, eight
unsafe variants detected by invariant failures, and seven reachability witnesses.
The safe healthy configuration explored 679 distinct states. This is bounded
model checking, not a proof over arbitrary hardware or capacity.

Initial model SHA256:
`3e15dc1018aec827ffa34d206b2e287548345895248cceedaf7e6484852ae1c5`.
The initial evidence remains in
[cxl-domain-model-results.json](cxl-failure-sim-2026-11-13/cxl-domain-model-results.json).

A native Linux cold boot then exposed missing emulator support for non-temporal
stores. Linux's `memcpy_flushcache` uses MOVNTI for aligned bulk writes; these
writes need acceptance through SFENCE without an explicit CLWB. The PFN signature
at device offset 4096 was present in the visible-write trace but never accepted
into the protected domain, and was absent from media after a successful GPF.
The application had acknowledged seed value 41, but cold boot saw a raw
namespace and could not mount the filesystem. This failed run is preserved;
it does not qualify recovery.

Before the fix, Astra extended the domain model to 23 passing configurations
(8,126 safe distinct states), and checked a separate masked-coherence model in
seven configurations (43 safe distinct states). The model covers frozen exact
byte masks, independent byte versions, atomic eight-byte merges, reversed NT4
halves and an older full writeback interleaved with newer partial NT data.
Unsafe whole-word counters, unmasked acceptance and stale overwrites are
counterexamples. SFENCE must not implicitly promote unrelated cached bytes.

Final model hashes:

- CxlDomain: `82d478265a572e39636c42e8450a9a1b0e3c5d6859dbbd83ebd80d6c9d6777ee`.
- CxlMasks: `1a001355fcdd005dfbe13cb9653b9b849953036db31c6538766f5a676604d713`.

The corresponding `cxl-native-*-model-results.json` files retain all outcomes
and configuration hashes. This is a bounded model of the algorithm; it does not
prove the implementation or wider-vector atomicity.

The CXL simulator separates CPU-visible bytes, accepted protected bytes, and
media. Normal GPF drains accepted data. Failed GPF may retain a partial media
prefix, increments a separately durable sticky shutdown counter before loss,
and never clears that history on a later clean shutdown. Service failure while
armed also records an unclean shutdown. Existing images with missing/corrupt
health are rejected. An explicit initial filesystem import is only for a clean
image before application creation; it is not recovery or health rebaselining.

The QEMU profile exposes standard health and shutdown mailbox commands through
Linux, deriving device identity from the independent health record. Normal
shutdown completes GPF only after guest execution is quiescent; host kill or QMP
quit does not synthesize success. The supervisor performs the selected
power-failure GPF after discarding guest CPU state.

The supported NT instruction profile queues exact naturally aligned 4/8/16/32
byte ranges after the actual store. SFENCE drains prior WB and NT requests;
neither acceptance nor SFENCE performs GPF. Non-temporal masked-byte store
instructions (MASKMOVQ/(V)MASKMOVDQU) targeting CXL are rejected before writes,
rather than silently treated as cached stores. Ordinary RAM retains its normal
instruction behavior. Wider unavailable instruction families are not advertised
by the pinned TCG CPU. This is an explicit emulator scope, not a restriction of
the Rust CXL storage backend on real hardware.

The emulator is a functional failure-testing profile: one CXL device, one vCPU,
TCG and fixed capacity. It is not a CXL performance or multicore qualification.
LSA/filesystem provisioning remains a separate setup domain.

## Validation

- Python: 40 passed (24 original failure-model tests and 16 CXL protected-domain,
  GPF, sticky-health, restart, masked-coherence and mailbox-protocol tests).
- TLC: 23 final domain and 7 masked-coherence configurations produced their
  expected outcomes; the original 18-case checkpoint is retained.
- Final full Rust offset-addressing suite with both native features and the
  MAP_SYNC correction: 2,614 passed, zero failures, 21 explicitly ignored.
- Final full Rust object-table suite with both native features and MAP_SYNC:
  2,374 passed, zero failures, 20 explicitly ignored.
- All five focused MAP_SYNC rejection/remap/cleanup regressions passed. Earlier
  checkpoint counts remain in the result JSON for provenance.
- Native features disabled: 13 component configuration tests passed. CXL-only
  and Optane-only library builds each passed independently.
- Final focused rebuild: 13 component, 17 storage and 3 manifest tests passed.
- Both addressing builds compiled with both native policies, all three collector
  modules and MVCC enabled together. These are compilation checks, separate
  from the runtime guest profile below, and were repeated after MAP_SYNC.
- Actual integrated topology fixtures: 15 passed; strict recovery identity: 2
  passed. Tests cover missing health, independent device counters, namespace
  identity and sysfs-name changes.
- Native Linux application sequence P4: passed. Native Create committed 41;
  a fresh guest recovered 41 after a successful-GPF power cut. Update committed
  42; another fresh guest recovered 42. Failed GPF after an acknowledged update
  incremented DSC to 1; native Open rejected before backend-ready/application
  ACK, and a later clean shutdown retained the failure history. This first
  success used the post-NT/pre-MASKMOV-guard ELF (`081d82...ef1c5`); the separate
  P5 pre-mapping checkpoint and P6 strict-mapping qualification are recorded below.

The first native application guest attempt stopped before Rust with
`missing-existing-pmem`: stock filesystem labels referenced serial 1, while the
new health authority derived a different stable device serial. This failed
attempt is not qualification. Filesystem provisioning must use the same device
identity as the later native application. The original synthetic topology
fixtures also incorrectly assumed namespace type 4; an actual Linux guest and
ND UAPI inspection established PMEM namespace type 5. Both discoveries are
retained here because the research process matters.

Runtime implementation checkpoint: `72f157aeca`; model/simulator checkpoint:
`5d11753c33`. Work remains isolated on `research/cxl-failure-sim-2026-11-13`.

The final QEMU binary is
`db8dfe172c8998cd1c5c1ae3f68fc1714bddb1d7dd1a26bfc60ecf6779bc61d3`.
All seven NT instruction-path cases passed on this binary, covering 14 supported
forms, cold PFN-signature recovery, cached neighbours, three masked-store
rejections, generic rejection, disconnect and alignment failures. Five real
Linux health boot cycles, three invalid-counter rejections and eight
transport/configuration rejections also passed on the same frozen ELF. The
initial health-only checkpoint remains separate. Copied result files and Rust
summaries are in
[cxl-failure-sim-2026-11-13](cxl-failure-sim-2026-11-13/).

## MAP_SYNC correction and final qualification

A final source review found that the original native fsdax factories still used
plain `MAP_SHARED`. The raw guest probe independently established MAP_SYNC
support, but did not prove the runtime selected it. Earlier P4/P5 functional
commit/GC/counter results remain valid for their executed artifacts; they do not
qualify the native filesystem fault-metadata contract.

The correction adds an immutable Shared/SyncDax mapping policy and threads it
through all real native creation, existing-file, fixed-window and remap paths.
Astra approved the design and distinguished the filesystem premise from the
modeled hardware persistence domain. The native guest helper now verifies the
actual writable log VMA in `/proc/self/smaps`: `sf` (VM_SYNC) and `sh` must be
present before it can acknowledge backend readiness.

The final new-application qualification uses a complete copy of the closed P5
media, labels and health, retaining its device identity and shutdown count 1.
It creates a distinct application path with a new manifest baseline 1; the old
application and baseline are preserved. This is fresh application creation on
an existing device, not rebaselining or recovering the rejected old application.
All four corrected-runtime stages passed: Create/seed 41, cold Open/update 42,
cold Open/GC (three chunks reclaimed), and cold Open/read 42. Every actual
writable log VMA reported `sf` and `sh` before backend-ready and application ACK.
Each writer was killed and reaped before successful-GPF powercut/restart. The
final read exited normally, then its volatile service state was also discarded.
The original P5 log and manifest content hashes were unchanged, as were the
original snapshot files. Health finished unarmed, with the same UUID and
shutdown count 1. No history was reset.

Corrected stripped fixture SHA256:
`58be160086dc067a77ebc9ed28f9832c2711b4a893917d5708b0796f40f0a411`.
The report, frozen-artifact manifest and independent verification are copied as
`cxl-native-map-sync-{application-results,artifacts,verification}.json` in the
evidence directory. Core strict-mapping checkpoint: `0b95aeabba`.

The native guest profile is offset addressing, single-version lock-based
transactions and the retained collector. Object-table and the other collector/
MVCC combinations have the separate host-test/compilation coverage listed
above. These are functional simulator results; initial provisioning crash
schedules, physical CXL hardware power-loss proof and calibrated timing are
outside this qualification.

## Reproduce the native qualification

Reproduce strict native mapping and new-application isolation using the closed,
unchanged P5 device snapshot. The driver copies it, preserves UUID/labels/DSC1,
and creates only the distinct `/mnt/cxl/map-sync` application:

```sh
cxl_guest=/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/p6
cxl_snapshot=/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/g/c-tizrdk2v
cxl_firmware=/home/shisoft/.cache/wasmtime-cxl-failures/qemu/qemu-cxl-type2-d986b2f591c00cbf4e676863ba8199523ceda3f0/pc-bios
python3 tests/transaction_cxl/guest/map_sync_cycle.py \
  --snapshot "$cxl_snapshot" --qemu "$cxl_guest/qemu" \
  --initrd "$cxl_guest/initrd.gz" --kernel-image "$cxl_guest/vmlinuz" \
  --output-root /home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/m \
  --timeout 600 --qemu-arg=-L --qemu-arg="$cxl_firmware"
```

The command below reproduces the pre-MAP_SYNC P5 checkpoint; it is not final
strict-mapping qualification. Use these frozen guest artifacts for that executed profile, always
creating a fresh image and health authority. No application image or shutdown
baseline is imported:

```sh
cxl_guest=/home/shisoft/.cache/wasmtime-cxl-failures/guest/native-backend/p5
cxl_firmware=/home/shisoft/.cache/wasmtime-cxl-failures/qemu/qemu-cxl-type2-d986b2f591c00cbf4e676863ba8199523ceda3f0/pc-bios
python3 tests/transaction_cxl/guest/fixture_cycle.py \
  --backend cxl --initialize-cxl-health --through gc --failed-gpf-check \
  --timeout 600 --qemu "$cxl_guest/qemu" \
  --initrd "$cxl_guest/initrd.gz" --kernel-image "$cxl_guest/vmlinuz" \
  --qemu-arg=-L --qemu-arg="$cxl_firmware"
```

To build a new fixture, compile the Wasmtime library tests with
`transaction-address-offset,transaction-gc-retained,transaction-storage-cxl,transaction-storage-optane`,
then pass the resulting test executable to `setup.py build --fixture-bin PATH`.
Use `qemu/build.py` for the hash-verified patched emulator. A newly built artifact
needs its own recorded hashes and results; an old result is tied to its frozen
binary. Generated images, kernels, binaries and raw traces stay outside Git.

## Primary sources

- [Linux mmap(2) MAP_SYNC contract](https://man7.org/linux/man-pages/man2/mmap.2.html):
  strict flag validation and persistence of writable file mappings at the same offset.
- [Linux smaps VM_SYNC flag](https://github.com/torvalds/linux/blob/v7.0/fs/proc/task_mmu.c):
  the actual process mapping reports `sf` for VM_SYNC.
- [Linux x86 flushcache copies](https://github.com/torvalds/linux/blob/v7.0/arch/x86/lib/usercopy_64.c):
  MOVNTI bulk stores and explicit flushing for cached unaligned tails.
- [Linux CXL PMEM driver](https://github.com/torvalds/linux/blob/master/drivers/cxl/pmem.c):
  region persistence flags, health admission and NVDIMM sysfs counters.
- [Linux NVDIMM region driver](https://github.com/torvalds/linux/blob/master/drivers/nvdimm/region_devs.c):
  the advertised persistence domain.
- [CXL RAS whitepaper, section 5.4](https://computeexpresslink.org/wp-content/uploads/2023/12/CXL-RAS-Whitepaper-Post-WG-Revision_FINAL.pdf):
  platform GPF and dirty-shutdown reporting.
