# Qualified CXL persistence bridge

This test-only patch targets `CXLMemUring/qemu` commit
`d986b2f591c00cbf4e676863ba8199523ceda3f0`. The original pin advertises TCG
CLWB/CLFLUSHOPT but decodes CLWB, CLFLUSHOPT and CLFLUSH as NOPs, and permits
local backing-memory fallback after TCP errors. `persistence.patch` replaces
these paths in qualified mode. Persistent state and failure semantics remain
entirely in `../sim/server.py`.

## Build

```sh
python3 tests/transaction_cxl/qemu/build.py
```

The script verifies SHA256 hashes of the fork tarball and three pinned QEMU
subprojects, applies the patch, and builds only `x86_64-softmmu` with TCG.
Installed compiler/GLib/pixman dependencies are used without sudo. Source,
subprojects, Python build environment, binary, and `provenance.json` live under
`/home/shisoft/.cache/wasmtime-cxl-failures/qemu/`. No CXLMemSim large artifact
is downloaded or tracked. The build requires a little-endian x86_64 host because
the fork's existing protocol uses native packed structs; compile-time checks
require 105-byte requests and 81-byte responses. The binary is
`CACHE/build/qemu-system-x86_64`.

## Launch contract

```sh
export CXL_PERSIST_STRICT=1 CXL_TRANSPORT_MODE=tcp
export CXL_MEMSIM_HOST=127.0.0.1 CXL_MEMSIM_PORT=9999
# Use the guest worker's topology with these CPU arguments:
# -accel tcg,thread=single -smp 1 -cpu max,hypervisor=off
```

Start the Python service first with matching fixed capacity (512 MiB in these
harnesses). Strict mode explicitly rejects more than one possible vCPU, KVM,
non-TCP transport, multiple Type3 devices, DCD and GFAM. KVM is also disabled in
the reproducible build. Type3 serial number 1 and `hypervisor=off` are necessary
for this Linux guest's CXL pmem setup. Existing guest `setup.py run` defaults to
two CPUs; override that when reusing it.

Actual cache-instruction helpers check guest virtual read permissions using
TCG's architectural MMU probe, resolve the physical MemoryRegion, require the
CXL fixed-window operations, route to a Type3 endpoint, and resolve its programmed
HPA-to-DPA decoder. Only then is opcode 14 sent for the aligned 64-byte line.
Ordinary RAM and unrelated MMIO never issue writeback RPCs. SFENCE and MFENCE
send opcode 5 after their TCG barrier. TCP requests use context 0 in the existing
timestamp field. No opcode 15 is used. Initial connection failure, short I/O,
disconnect, service error status, and disabled-media access terminate QEMU with
failure in strict mode; they cannot select the local backing image. LSA opcodes
6/7 retain the service's separate eager control-plane storage.

## Native checks

First prepare the guest worker's cached kernel/initramfs inputs:

```sh
python3 tests/transaction_cxl/setup.py build
python3 tests/transaction_cxl/qemu/native_harness.py
python3 tests/transaction_cxl/qemu/qualify.py
python3 tests/transaction_cxl/qemu/crash_harness.py
```

All generated harness artifacts stay in the QEMU cache. `native_harness.py`
creates its own initramfs from the guest's prepared root, commits the CXL decoder,
and maps GPA `0x110000000` through `/dev/mem`. It does not create or format a
namespace. This is a raw CXL routing/persistence check; the separate guest worker
owns strict fsdax and filesystem recovery checks.

`native_probe.c` executes literal CLWB, CLFLUSHOPT, CLFLUSH, SFENCE, and MFENCE
instruction bytes, including the same flushes on ordinary RAM. A recording TCP
proxy and service trace must show exactly four CXL writebacks at DPAs
`0,64,128,0`, context 0, and matching durable words. Locked CMPXCHG must return
the prior value and update coherent memory. On this single-vCPU MMIO path it
uses QEMU's serialized guest read/write atomic handling; it does not emit a
native opcode-4 CAS. This does not establish atomicity against external writers.

`qualify.py` exercises two-vCPU, KVM and non-TCP rejection; precise READ/WRITE
TCP disconnects; and service READ/WRITE/WRITEBACK errors. Each failure requires
nonzero QEMU exit, the expected failure diagnostic and opcode, and absence of
the probe-success marker. `wire.json` preserves the frames.

`crash_harness.py` establishes a baseline through native instructions, then clones
its durable image, separate service LSA image, and device backing files per case.
The writer waits for a host GO before changing two words. After the HOLD marker,
the host kills and reaps that exact QEMU process, then sends service powercut and
restart with `execution_stopped=true`. Recovery launches a new QEMU against the
same images and checks both words through a fresh guest mapping. Fault cases
require QEMU to exit with failure before this cut/restart sequence. Expected
word pairs are:

| Case | Recovered first word | Recovered second word |
| --- | --- | --- |
| Unflushed store | baseline | zero |
| CLWB, no drain/fence | baseline | zero |
| CLWB, controller drains its request | new | new |
| CLWB + SFENCE | new | new |
| Fence error before drain | baseline | zero |
| Fence error during first eight-byte unit | new | zero |
| Fence error after drain | new | new |

The host also checks durable-image bytes and service writeback/cut/restart
counts; a printed guest PASS alone is insufficient. Every suite saves logs,
traces and JSON results under its unique cache directory.

## Limits

This profile has one CPU/context and one persistent Type3 endpoint. Do not use
additional CXL endpoints, DMA into the persistent range, external memory writers,
CPU hotplug, migration, snapshots, or KVM as qualified configurations. It models
explicit writeback with service-controlled optional early completion, not a
cycle-accurate CPU cache. WBINVD and other cache instructions are not persistence
hooks. Non-strict mode retains the fork's ordinary behavior. No GC code changes
or upstream submission are included.

## Verified evidence (2026-11-13)

Under `/home/shisoft/.cache/wasmtime-cxl-failures/qemu/`:

* `reproducible-build.log` and `provenance.json`: pinned build succeeds; patch
  also dry-runs forward against pristine tarball files.
* `native-0qowa8e1/{result,counts,wire}.json`: PASS; 5 READs, 4 WRITEs,
  4 WRITEBACKs, 13 fences; 32 persisted eight-byte units in `events.jsonl`.
  All context fields are zero. Exactly four CXL line writebacks exclude the
  three ordinary-RAM flushes.
* `crash-4j_s_43g/result.json`: all seven kill/cut/restart/fresh-guest recovery
  cases pass. Per-case writer/recovery logs, service traces and image bytes are
  retained. These are raw CXL tests, not filesystem recovery claims.
* `qualification.json` and `qualification-e8fho77w/result.json`: all eight
  negative checks pass with the exact observed diagnostic and artifact path.
  Disconnect checks require `transport=-1 status=0`; service failures require
  `transport=0 status=1`, each at the expected opcode. The first WRITE disconnect
  leaves both the authority's store/writeback trace and local backing unchanged.

Rerun all negative guests with `python3 tests/transaction_cxl/qemu/qualify.py`.
Revalidate retained raw logs, wire frames and backing bytes without rebooting:

```sh
python3 tests/transaction_cxl/qemu/qualify.py --recheck \
  /home/shisoft/.cache/wasmtime-cxl-failures/qemu/qualification-e8fho77w
```

Both commands atomically save valid JSON to `CACHE/qualification.json` and the
suite's `result.json`. Validators check the specific reason, launch inputs,
QEMU exit status, final RPC opcode and absence of the success marker.
