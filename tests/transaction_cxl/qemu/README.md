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

## Native CXL health profile

`CXL_PERSIST_PROFILE=cxl` additionally requires `CXL_PERSIST_STRICT=1` and
forwards health to the service's CXL persistence domain. Generic mode does not
advertise these added commands. Start a fresh domain (or use the service's
explicit health bootstrap only for a verified stock image containing no
application state):

```sh
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=tests/transaction_cxl python3 -m sim.server \
  --profile=cxl --image /absolute/cache/path/durable --capacity 536870912 \
  --control /absolute/cache/path/control.sock \
  --trace /absolute/cache/path/events.jsonl --port 9999
export CXL_PERSIST_PROFILE=cxl CXL_PERSIST_STRICT=1 CXL_TRANSPORT_MODE=tcp
export CXL_MEMSIM_HOST=127.0.0.1 CXL_MEMSIM_PORT=9999
```

The service owns the durable health UUID, dirty shutdown count (DSC), dirty
arming, protected persistence domain, and GPF failure semantics. QEMU adds no
persistent health model or fallback file. Existing packed packet sizes and
versions are unchanged:

| Native RPC | Meaning |
| --- | --- |
| 15 HEALTH | Response data: little-endian u64 DSC at bytes 0–7, armed byte 8, 16 UUID bytes at 9–24 |
| 16 SET_SHUTDOWN | Request `value` is 0 or 1; Linux arms with 1 |
| 17 COMPLETE_GPF | Complete normal guest-shutdown GPF |

The primary PCI mailbox advertises standard GET_HEALTH_INFO (0x4200),
GET_SHUTDOWN_STATE (0x4203), and SET_SHUTDOWN_STATE (0x4204). Health returns
exactly 18 bytes with little-endian u32 DSC at offset 6. Other health metrics
are zero in this bounded virtual model; thermal/wear/error metrics are not
simulated. Shutdown GET/SET use exactly one state byte and reject reserved
values. The existing Device GPF DVSEC remains present. Linux owns SET exclusively;
userspace probes read the two GET commands through `CXL_MEM_SEND_COMMAND`.

At realization QEMU obtains health **before** creating the PCI serial capability.
The serial is the first eight SHA-256(UUID bytes) bytes interpreted little-endian,
masked to 63 bits, with zero mapped to one. Thus all UUID bits influence the
positive nonzero serial printed by Linux `cxl/id`; a replacement health image
changes the tested identity. This is a 63-bit cryptographic projection, not a
lossless UUID representation. The complete UUID is checked on subsequent health
queries and before state transitions. A changed UUID, zero UUID, invalid state,
or DSC **greater than or equal to UINT32_MAX** terminates QEMU; saturation never
wraps or establishes a new baseline.

A notifier embedded in the single Type3 device is registered only after
successful realization and removed on teardown. It handles only
`SHUTDOWN_CAUSE_GUEST_SHUTDOWN`: quiesce all vCPUs, verify bound health, then send
RPC17. QMP quit, host signals, reset and panic do not synthesize a clean GPF.
Forced SIGKILL cannot run it; the supervisor must kill/reap the guest and invoke
the service's powercut/restart controller explicitly. **SFENCE/MFENCE remain
RPC5 only, with no GPF per fence or per application commit.** A completed GPF
does not clear a previously increased DSC.

Linux sources for payloads and actual sysfs exposure:

* [CXL v7.0 payload structures](https://github.com/torvalds/linux/blob/v7.0/drivers/cxl/cxlmem.h#L718)
  cite CXL 3.2 tables 8-148 and 8-152.
* [Mailbox sizes and kernel arm/read calls](https://github.com/torvalds/linux/blob/v7.0/drivers/cxl/core/mbox.c#L1359).
* [nmem cxl/id and dirty_shutdown visibility](https://github.com/torvalds/linux/blob/v7.0/drivers/cxl/pmem.c#L49):
  dirty count is exposed only after successful SET, Device GPF DVSEC discovery,
  and GET_HEALTH_INFO. `dirty_shutdown` is captured at driver probe, not refreshed
  as a live counter; recovery requires a fresh guest boot.

### Health qualification

```sh
python3 tests/transaction_cxl/qemu/health_harness.py
python3 tests/transaction_cxl/qemu/health_boundary.py
python3 tests/transaction_cxl/qemu/qualify.py
```

The health harness boots an unmodified Linux 7.0.0-43 guest with a 256 MiB Type3
endpoint and no namespace/application formatting. It reads actual
`/sys/bus/nd/devices/nmem*/cxl/{id,dirty_shutdown}` and mailbox GET results. A TCP
recording proxy confirms kernel RPC16 with value 1, no RPC17 before shutdown,
exactly one RPC17 at normal poweroff, and no RPC17 after SIGKILL. It then cuts
with `gpf=false,units=0`, restarts the service domain, and boots a fresh QEMU:
DSC 1 must remain visible across later clean shutdowns. A separate fresh health
image must publish a different `cxl/id`. No sysfs file or positive health result
is synthesized. The separate boundary test injects deliberately invalid native
HEALTH replies and requires refusal before PCI identity publication.

`build.py` preserves applied patches by SHA256 in `CACHE/patches`. On an update,
it verifies the recorded old patch, reverses it in staging, compares every
affected complete file with the pinned source tarball, dry-runs the new patch,
then reverses/applies the verified patches to the cached source. Unexpected
source edits or a missing old patch abort the upgrade. `provenance.json` records
the source hashes, current patch hash, previous patch hash, and configure flags.

Health evidence before NT routing (2026-11-14), all below `CACHE`:

* ELF used for that health run, `build/qemu-system-x86_64`, SHA256:
  `3c60f222723becdc88141afd8297ad52ad716d581f505ccec47cdb8b4d3a05a2`.
* `persistence.patch` SHA256:
  `ccdf8f791b82fcab3a40850f6aac68696848b28e510f1b62ee336c697845c77c`.
  `health-boundary-build.log` records the verified upgrade and successful build;
  `provenance.json` records the pinned sources and patch lineage.
* `health-0kiw8dni/result.json`: all five actual Linux health cycles PASS on
  the final ELF. Same-image `cxl/id=6728975280246135252`, DSC 0 initially and
  1 after failed GPF, still 1 on a subsequent clean reboot. Fresh-image
  `cxl/id=8288037042598357336`, DSC 0. GET payload sizes 18/1 match real sysfs.
  Aggregate wire counts: 36 FENCE, 480 LSA_READ, 29 HEALTH, 5 SET_SHUTDOWN(1),
  4 COMPLETE_GPF. The four GPFs correspond exactly to the four normal shutdowns;
  the fifth guest was SIGKILLed and had no normal GPF. No data/namespace was
  formatted. Result SHA256:
  `8c6c51eae215170a604233875f7975d4ce1085af5de1bbbe28ada5c47f65b7d2`.
* `health-boundary-9egrx60p/result.json`: all three injected DSC responses
  (UINT32_MAX, UINT32_MAX+1, UINT64_MAX) rejected at the initial HEALTH RPC,
  with exit 1 and the exact invalid-health diagnostic, before DSN publication.
  Result SHA256:
  `6856357e6ced0aed295185dd465d076042c4b3b58c002d020b33f1ca21e9b9e8`.
* `qualification-ngvgpayu/result.json`: all eight original generic profile
  configuration/RPC rejection checks PASS with specific reason/opcode checks.
  Result SHA256:
  `8c2d210e99a92fb23942fc23fe3651aeecac5612ce50aa69f06035990dd8e9d4`.

## Non-temporal stores (NT)

The original fork decoded MOVNTI as ordinary MOV and SIMD NT stores as ordinary
vector stores. Linux `memcpy_flushcache()` uses MOVNTI for aligned fixed-size
4/8/16-byte copies and its bulk loop. Consequently, treating every guest store
as cached dirty data lost Linux PFN metadata even when followed by SFENCE.
The preserved integration failure is documented separately by the guest worker;
no failed image was repaired or reformatted by this worker.

After the extended CxlDomain/CxlMasks model gates passed, the decoder gained an
NT-store flag. Only after the actual scalar/vector store and generic writeback
finish, the helper resolves the guest virtual write mapping to the CXL fixed
window and Type3 DPA and sends **RPC18 NT_ACCEPT(addr,size)**. Packet size/version
is unchanged. The supported qualification scope is naturally aligned 4/8/16/32
bytes, single vCPU/context0. Other CXL alignments or widths fail closed; ordinary
RAM never emits RPC18. Strict generic CXL mode also sends RPC18, which its generic
Region service explicitly rejects with status1 instead of pretending persistence.
The pinned TCG CPU does not advertise AVX512/EVEX512 support.

The service freezes precisely the written byte mask and per-byte versions in a
pending owner0 request. It does not round NT acceptance to a cache line or whole
word. Completion merges only newer masked bytes into an atomic eight-byte
protected unit. This preserves cached neighbors, two pending MOVNTI4 halves,
and newer bytes against stale CLWB completion. The store-to-accept snapshot relies
on the qualified single execution context; this does not establish wider-vector
atomicity or external-writer coherence. SFENCE/MFENCE RPC5 drains earlier WB and
NT requests into the protected domain; neither RPC18 nor RPC5 performs a GPF.

Fourteen fully routed decoder NT forms are covered by literal-instruction probes:

| Form | Bytes |
| --- | --- |
| MOVNTI r32 / r64 | 4 / 8 |
| MOVNTQ mm | 8 |
| MOVNTDQ / MOVNTPS / MOVNTPD xmm | 16 each |
| AMD MOVNTSS / MOVNTSD | 4 / 8 |
| VMOVNTDQ / VMOVNTPS / VMOVNTPD xmm | 16 each |
| VMOVNTDQ / VMOVNTPS / VMOVNTPD ymm | 32 each |

```sh
python3 tests/transaction_cxl/qemu/nt_harness.py
# Optional cases: --case cxl|generic|disconnect|unaligned|maskq|maskdqu|vmaskdqu
python3 tests/transaction_cxl/qemu/health_harness.py
python3 tests/transaction_cxl/qemu/health_boundary.py
```

`nt_probe.c` executes all 14 forms first on ordinary RAM and then on mapped CXL.
The positive case requires 19 exact-range NT requests, no CLWB and no GPF before
its hold, cached neighbors remaining unprotected, and both four-byte halves
surviving. It SIGKILLs/reaps QEMU, invokes successful controller GPF/cut/restart,
compares the full 8192-byte media oracle, then boots a fresh QEMU and checks every
word. The oracle includes literal `NVDIMM_PFN_INFO\0` at DPA4096. This is an
instruction-level PFN-signature check; the guest worker owns the stronger actual
Linux namespace/PFN and Wasmtime integration qualification. Negative cases require
specific status1 unsupported-generic RPC18, TCP disconnect at RPC18, and explicit
unaligned-CXL rejection, with no successful GPF or durable data publication.

Model evidence: Domain 23/23, safe 8126 distinct states, SHA256
`82d478265a572e39636c42e8450a9a1b0e3c5d6859dbbd83ebd80d6c9d6777ee`;
Masks 7/7, safe 43 distinct states, SHA256
`1a001355fcdd005dfbe13cb9653b9b849953036db31c6538766f5a676604d713`.
These bounded model results are not proofs of the implementation. The service
worker additionally ran 16 CXL and 24 generic tests successfully.

Linux primary sources:
[fixed-size MOVNTI](https://github.com/torvalds/linux/blob/v7.0/arch/x86/include/asm/string_64.h#L84),
[bulk memcpy_flushcache](https://github.com/torvalds/linux/blob/v7.0/arch/x86/lib/usercopy_64.c#L75).

### Implicit masked NT stores

MASKMOVQ and (V)MASKMOVDQU use an implicit DS:RDI destination and a byte mask,
so they do not enter the regular memory-destination post-store hook. They are
**unsupported for CXL in this bounded profile**. Immediately after the original
DS:RDI address calculation and before either original masked-store helper,
QEMU probes the target range without faulting inaccessible masked-off RAM
pages. It walks page/MemoryRegion boundaries and exits with the specific
`unsupported masked non-temporal store` diagnostic on any CXL target. No
selected byte can reach the CXL device first. Ordinary RAM retains the original
masked-store helper. This guard needs no service or model extension.

The native probe executes MASKMOVQ, MASKMOVDQU and VMASKMOVDQU on ordinary RAM
with byte-for-byte content checks, then separately targets CXL with each form.
Each negative requires exit 1 with the exact diagnostic, zero CXL WRITE/NT RPCs,
and unchanged local/durable backing bytes. Astra's bounded decoder audit found
no additional runnable NT class: MOVNTDQA is a load; VMASKMOVPS/PD and VPMASKMOVD/Q
are temporal; MOVDIRI/MOVDIR64B are not supported by this pinned TCG decoder.
This is a scoped audit, not a claim about arbitrary future x86 instructions.

### Final NT and mask-guard evidence

All paths below are under `CACHE`; these supersede the earlier ELF/patch hashes:

* ELF SHA256: `db8dfe172c8998cd1c5c1ae3f68fc1714bddb1d7dd1a26bfc60ecf6779bc61d3`.
* Patch SHA256: `8fdb040ff24b612d1bfc18f2710ca9d11f6764c0dfd177c5e39f545e87945793`.
* `nt-mask-build.log`: successful build through the verified patch upgrade;
  `provenance.json` records current and previous patch hashes.
* `nt-cdrfavnu/result.json`: **7/7 PASS** on that ELF. Positive: all 14 routed
  forms, exactly 19 NT requests, three additional masked-RAM content checks,
  complete 8 KiB cold-recovery oracle and PFN signature at DPA4096. Negatives:
  generic RPC18 rejection, RPC18 disconnect, unsupported alignment, and all
  three masked-CXL forms rejected before any data RPC. Result SHA256:
  `79f33d99747cdde1844fd6b895f5f947565ad63c39f28bf2093ee858c2b70983`.
* `health-5kwitxmb/result.json`: **5/5 PASS**, standard real Linux health/identity,
  failed-GPF DSC increment and sticky count, clean shutdown and new-image identity,
  on the same final ELF. Result SHA256:
  `cd1357c653236cbb64b12b41f1aede913a5a3022a85e415194f88153c5159a57`.
* `health-boundary-9crjvbj2/result.json`: **3/3 PASS**, saturation and out-of-range
  HEALTH replies rejected before identity publication on the same ELF.
  Result SHA256:
  `6af33870e2c837fb92367f638a46a4dcf6d0cacdbf1b676f79379c3f09e15dff`.

* `qualification-29m7zvg8/result.json`: **8/8 PASS**, dedicated rerun after the
  final mask-guard ELF was frozen. `elf-provenance.json` records that ELF's full
  SHA256 and validates all eight launch-file timestamps after its build time.
  The earlier `qualification-tyqdpm3o` overlapped the rebuild and is not evidence
  that every case used the final ELF. The dedicated result SHA256 is
  `7f4ecb9016e8a0094c1e712da64a4dfc823a2f79daad43c8de0a5a4bd353d498`.

The final source/ELF is frozen after these checks; no commit or upstream action
was performed by this worker.
