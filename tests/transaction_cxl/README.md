# CXL persistence and failure experiments

This experiment adds an explicit persistence-domain simulator, a patched x86
TCG transport, Linux CXL guest probes, and tests beneath the production mapped
transaction log. It uses DAX for the guest persistent-memory mappings. CXL does
not inherently require DAX; our initial fsdax path reuses the existing Optane
mapping approach. The instruction-only probe maps the raw CXL window separately from the DAX storage tests.

The Python domain is functional, not a calibrated CXL performance model. Its
native wire is compatible with the pinned CXLMemSim QEMU fork, extended with
opcode 14 for writeback. An optional `--timing-port` forwards supported operations
to a separate CXLMemSim instance for timing responses; that combined
configuration needs its own qualification. Our shadow image, rather than the
upstream simulator's eager backing-file synchronization, determines durability.

## Layout

- `model/`: TLA+ commit ordering and version/snapshot/fence/epoch/CAS models,
  including expected counterexamples and reachability witnesses.
- `sim/region.py`: coherent visible memory, immutable writeback snapshots,
  word-granular persistence, fence watermarks, durable shadow and failure injection.
- `sim/server.py`: native packed TCP protocol plus a local JSON control socket.
- `test_sim.py`: failure-model and protocol tests, all 256 cache-line word
  subsets, and 416 seeded transaction-protocol cut schedules. The small protocol
  oracle is separate from production Wasmtime integration.
- `guest/` and `setup.py`: strict fsdax guest setup and probes.
- `qemu/`: pinned-source build, persistence patch and real instruction probes.
- `crates/wasmtime/src/runtime/vm/memory/tmemory/block_region/persistence_sim.rs`:
  test-only serialized mapping profile, with production log/GC recovery tests in
  `runtime/transaction/cxl_failure_tests.rs`.

## Failure contract

The default domain has fixed capacity and eight-byte persistence atomicity.
A cache line is **not** atomic: a cut can retain any subset of its words.
Visible word mutations receive backing-wide coherence stamps; writeback keeps
both bytes and stamps. A later durable version cannot be overwritten by an old
queued snapshot, even when requests complete out of order or early eviction
persists newer data. The Python CAS operation is serialized with stores and
snapshots.

A fence covers the issuing owner's requests present at entry. It does not
write back otherwise dirty data. Early eviction is permitted. Errors can occur
before execution, after execution with lost acknowledgement, or partway through
multiword store/drain/fence operations. Uncertain completion is not rollback.
Powercut clears pending/visible-only state, retains the durable shadow and
invalidates the old execution epoch. The service exclusively locks its durable image, including access through hard-link aliases. Unexpected host shadow-I/O errors poison the current domain and abort the experiment; restart cannot clear that failure. Validate the image offline before opening a new instance. The supervisor must stop and discard guest
CPU state before restarting; mutating a backing file under a live guest is not
our host-power-loss experiment.

The native QEMU profile deliberately accepts only one device, one vCPU, TCG,
TCP and fixed capacity. This is a failure-testing reference configuration,
not a multicore or timing claim. The stronger two-context TLA/Python checks do
not establish multicore QEMU qualification. Transport errors must fail closed.
LSA is a separately and eagerly persisted setup domain in the initial service;
label provisioning failures are outside the application failure matrix.

## Reproduce

From this worktree, using Python's standard library:

```sh
python3 -m unittest discover -s tests/transaction_cxl -p test_sim.py -v
python3 tests/transaction_cxl/model/check.py \
  --jar /path/to/hash-verified/tla2tools.jar --output /path/to/external/evidence
python3 tests/transaction_cxl/model/concurrency-run.py
python3 tests/transaction_cxl/setup.py build
python3 tests/transaction_cxl/setup.py run
python3 tests/transaction_cxl/qemu/build.py --jobs 8
python3 tests/transaction_cxl/qemu/native_harness.py
python3 tests/transaction_cxl/qemu/qualify.py
python3 tests/transaction_cxl/qemu/crash_harness.py
```

The concurrency runner currently uses the verified TLC jar already cached on
this research host. Guest/build scripts record source/package provenance in
`~/.cache/wasmtime-cxl-failures/`; generated binaries and images stay outside
Git. Read the guest and QEMU documentation for environment requirements.

Start a local persistence service, using a fresh experiment directory:

```sh
mkdir -p /tmp/cxl-experiment
PYTHONPATH=tests/transaction_cxl python3 -m sim.server \
  --image /tmp/cxl-experiment/durable --capacity 536870912 --port 9999 \
  --control /tmp/cxl-experiment/control.sock \
  --trace /tmp/cxl-experiment/events.jsonl --seed 13
```

Inspect or arm a precise fault:

```sh
python3 tests/transaction_cxl/control.py /tmp/cxl-experiment/control.sock \
  '{"operation":"status"}'
python3 tests/transaction_cxl/control.py /tmp/cxl-experiment/control.sock \
  '{"operation":"arm","fault":{"operation":"fence","nth":1,"timing":"during","units":1,"action":"powercut"}}'
```

Select the event after guest setup reaches the workload boundary, not while
provisioning the filesystem. A controller powercut/restart command requires
`execution_stopped: true`; the supervisor is responsible for actually stopping
and discarding the guest. Old native connections cannot execute in a new epoch.

Record the seed, injected cut, acknowledged transactions, trace, durable image,
QEMU launch arguments and cold-recovery result. Successful process restart alone
is not evidence of simulated power failure. These experiments leave the normal
production DAX validation and GC algorithms unchanged.

## Production recovery regressions

```sh
cargo test -p wasmtime --lib --features transaction,transaction-address-offset \
  cxl_failure -- --test-threads=1
cargo test -p wasmtime --lib --features transaction \
  cxl_failure -- --test-threads=1
```

The mapping profile keeps ordinary scratch mappings and borrowed readers; an
independent shadow controls cold recovery. It is test-only and serialized.
The complete commit event sweep and selected first/last GC cuts are distinct
from exhaustive GC cut coverage. The ignored native guest helper requires an
explicit storage directory and action; a normal test run never uses user stores.

These tests exposed a partial descriptor-publication bug. TRG5 now uses atomic
eight-byte metadata gates and body-before-gate persistence, with generation-safe
reuse repair. Earlier region formats are rejected. Real-DAX live linear-payload
growth is rejected before mutation pending a separate durable growth protocol.
The no-persistence research mapping is not a substitute for real DAX validation.

## Dedicated native storage policies

The checked adapter exposes `TransactionStorageConfig::CxlPmem` alongside
`OptanePmem` and `FileBacked`. Compile `transaction-storage-cxl` or
`transaction-storage-optane` explicitly; both may coexist. Native choices reject
ordinary filesystems and the other media topology, and never fall back to file
persistence. They share the DAX region layout and allocator, with separate
qualification and recovery policies. Native checked storage currently supports
transactional object roots; transactional linear-memory modules are rejected
before storage creation.

CXL requires Linux fsdax on a CXL persistent-memory namespace, an advertised
`memory_controller` persistence domain, stable namespace/device identities, and
usable per-device dirty-shutdown counters. CLWB followed by SFENCE reaches the
protected domain. Hardware/platform Global Persistent Flush (GPF), rather than a
software mailbox on each commit, drains that domain during power failure or
normal shutdown. The creation manifest saves the device/counter baseline;
reopen rejects changed or unavailable evidence before log recovery or repairs.
Exclude device reset, hotplug and reconfiguration during an open storage session:
Linux's exported shutdown count is a probe-time observation.

`sim.server --profile cxl` models a protected acceptance buffer separately from
media, normal GPF, failed GPF and independently durable sticky shutdown health.
Existing images without health are rejected. `--initialize-cxl-health` is an
explicit, one-time import of an independently clean filesystem **before** native
application creation; it is never recovery or rebaselining. The QEMU CXL profile
exposes health and shutdown mailbox commands through the actual Linux driver.
The generic word-atomic model remains available for log protocol experiments.

```sh
python3 -m unittest discover -s tests/transaction_cxl -p 'test_*.py' -v
python3 tests/transaction_cxl/model/cxldomain-run.py
```

See `docs/shisoft/2026-11-13-cxl-native-backend.md` for the API and native
qualification results. Earlier FileBacked-on-fsdax results remain recorded in
`docs/shisoft/2026-11-13-cxl-failure-simulation-results.md`.
