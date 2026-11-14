# CXLMemSim storage feasibility

## Decision

We can explore simulated CXL persistent memory as another storage configuration.
The best initial route is to run transactional Wasmtime in a Linux QEMU guest
and reuse our mapped DAX storage implementation. This is a source-level
feasibility assessment: no guest has been booted and no recovery or performance
result has been established.

Keep the existing logging, addressing, transaction and GC components shared.
A CXL deployment does not itself require another collector or object format.
Durability qualification is required before calling this equivalent to our
Optane backend.

Reviewed revisions:

- CXLMemSim: `a9d46ecce92830455a666fb3b836fe67e6b2e245`.
- Its QEMU submodule, `CXLMemUring/qemu`:
  `d986b2f591c00cbf4e676863ba8199523ceda3f0`.
- Wasmtime assessment base: `cfc3144b9e` on `transaction`.

## Proposed path

```text
transactional Wasmtime inside Linux guest
  -> shared DAX mapping and persistence implementation
  -> regular file on guest fsdax filesystem
  -> guest CXL persistent region
  -> QEMU CXL Type 3 device
  -> CXLMemSim timing/coherence and qualified persistence model
```

QEMU supports both volatile and persistent Type 3 memory, with explicit
`persistent-memdev` and label storage configuration. A file backing a device
does not by itself select persistent CXL memory. Start with one host and one
persistent Type 3 device; dynamic capacity and distributed pooling are separate
experiments. [QEMU CXL documentation](https://www.qemu.org/docs/master/system/devices/cxl.html)

Use a guest fsdax file first. Our `DaxPmemMapping` wraps `FileBackedMapping`,
including file sizing and filesystem checks; a raw `/dev/dax` character device
would need different setup. `PersistEngine` currently requires CLWB and uses
SFENCE. Preserve those checks for the real-DAX path.

The checked public `TransactionStorageConfig` currently exposes `Volatile` and
`FileBacked`; internal DAX object-log setup is not exposed there. A usable
integration needs checked DAX create/open configuration for the intended
persistence scope, rather than only a simulator launch script. Relevant code:

- `crates/wasmtime/src/runtime/transaction/components.rs`.
- `crates/wasmtime/src/runtime/transaction/persist.rs`.
- `crates/wasmtime/src/runtime/vm/memory/tmemory/block_region.rs`.

## Source findings that affect correctness

The inspected `SharedMemoryManager` normal write path synchronously calls
`msync` on the entire pool after writes; `flush_cacheline` delegates to a
whole-pool flush. Retaining a backing file can support reopen experiments, but
this does not establish a volatile-cache versus durable-media failure model.
The v2 coherence adapter also delegates data writes to this manager.
[Shared-memory implementation](https://github.com/SlugLab/CXLMemSim/blob/a9d46ecce92830455a666fb3b836fe67e6b2e245/src/shared_memory_manager.cc),
[v2 adapter](https://github.com/SlugLab/CXLMemSim/blob/a9d46ecce92830455a666fb3b836fe67e6b2e245/src/coherence_server_runtime_v2.cpp)

In the inspected QEMU Type 3 path, the fence and atomic RPC helpers are marked
unused. Read/write transport failures can fall back to local device memory.
Consequently, protocol support alone does not prove that guest CLWB, SFENCE and
CAS exercise those operations. A qualified mode should report transport failure
and prove actual routing with counters.
[Pinned Type 3 implementation](https://github.com/CXLMemUring/qemu/blob/d986b2f591c00cbf4e676863ba8199523ceda3f0/hw/mem/cxl_type3.c)

The legacy TCP server logs a failed fence flush without returning a failure
status. Its PGAS path selects the storage-manager data path only for SSD
streaming. These are transport-specific findings, not a claim that every mode
has identical behavior. The separate v2 client has a dirty-line-draining fence
API, but its existence still does not prove guest instruction routing or a
power-failure model.
[Legacy server](https://github.com/SlugLab/CXLMemSim/blob/a9d46ecce92830455a666fb3b836fe67e6b2e245/src/main_server.cc),
[v2 client](https://github.com/CXLMemUring/qemu/blob/d986b2f591c00cbf4e676863ba8199523ceda3f0/hw/cxl/cxl_memsim_v2.c)

## Implementation and acceptance sequence

1. Boot a minimal guest with a persistent CXL region and fsdax filesystem.
   Confirm DAX attributes, CLWB availability, create/open and mapped reads.
   Check simulator traffic under the chosen accelerator; do not assume KVM
   observes every load/store. Use an instrumentable execution mode first.
2. Establish store, writeback, fence and CAS routing with counters and injected
   errors. A per-operation socket backend alone is insufficient: our borrowed
   mapped reads and atomic accesses can bypass ordinary read/write callbacks.
3. Specify the persistence domain, ordering and write atomicity. Model check
   writeback/fence/crash behavior before extending it. Separate volatile state,
   pending writebacks and durable state, allowing permitted early persistence.
   Crash must discard only state outside the declared durable domain. A normal
   VM shutdown or host-file reopen is a different test.
4. Expose the checked DAX configuration and, if needed, a separate simulation
   persistence hook behind the shared storage contract. Never treat
   `ResearchPretendDaxPmem` as validated persistence.
5. Run repeated crash/recovery, commit publication, log reclamation and resumed
   GC tests; then exercise the supported logging, addressing, transaction and
   collector combinations. Direct offsets remain region-relative, not host
   virtual addresses; validate their mapped atomic operations specifically.
6. Report functional emulation, failure-model results and modeled performance
   separately. Calibrate timing; simulator/IPC wall time is not a bare-metal
   Optane latency measurement. Coordinate Optane server use with the ongoing
   direct-offset optimization work.

Recommendation: proceed with a small functional guest proof first. The main
uncertainty is persistence and instruction routing in the simulator, rather
than compatibility with our GC interface. No runtime code or research-branch
state was changed by this assessment.
