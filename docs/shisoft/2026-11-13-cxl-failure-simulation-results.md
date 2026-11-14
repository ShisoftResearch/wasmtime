# CXL persistence failure simulation

Worktree: `.worktrees/cxl-failure-sim-2026-11-13`.
Branch: `research/cxl-failure-sim-2026-11-13`.
Base: `8b63a0a917` on `transaction`. The ongoing offset optimization worktree is
untouched. The CXL storage path uses DAX as requested.

## What runs

A pinned, patched QEMU runs Linux with one persistent CXL Type 3 device. Guest
CLWB/CLFLUSHOPT/CLFLUSH instructions resolve through the programmed CXL decoder
and issue writeback requests. SFENCE/MFENCE issue persistence fences. The
separate Python service maintains coherent visible bytes, immutable writeback
snapshots and a durable shadow. A power cut discards simulated volatile state
and requires a new guest execution epoch. The supervisor kills and reaps the
writer before resetting the domain, then boots a fresh guest against the same
durable image.

The bridge uses the pinned CXLMemSim QEMU fork and its packed TCP protocol with
an added writeback opcode. It is a functional persistence experiment, not a
calibrated CXL performance result. An optional external CXLMemSim timing-server
connection exists but has not been qualified. We did not use the simulator's
eager whole-pool file synchronization as the power-loss model.

## Verified results

| Check | Result | Scope |
| --- | --- | --- |
| Python domain/protocol tests | 24 passed | Includes stale snapshots, CAS, epoch rejection, lost acknowledgements, poisoning, exclusive ownership and constructor cleanup |
| Cache-line partial persistence | All 256 word subsets passed | Eight-byte atomic units, no cache-line atomicity assumption |
| Seeded publication schedules | 416 passed | Small append/publication oracle; separate from production Wasmtime |
| TLA+ configurations | 27 expected results | Five bounded safety checks, fourteen deliberate negative controls, eight reachability witnesses |
| Concurrency model | 2,117,865 distinct states; no safety violation | Two contexts, two words, snapshots, fences, CAS and two crashes |
| Native instruction routing | Passed | Four CXL writebacks; ordinary RAM flushes excluded; locked CMPXCHG exercised |
| Native crash/reboot cases | 7 passed | Unflushed, undrained/drained CLWB, fenced, and fence errors before/during/after completion |
| Fail-closed qualification | 8 passed | Unsupported profiles, TCP disconnects and service errors; exact diagnostics checked |
| Strict fsdax mapping and cuts | Passed | DAX attributes/MAP_SYNC; dirty update recovered old value, fenced update recovered new value |
| Offset unit suite | 2,584 passed, 0 failed, 21 ignored | Default retained collector / lock-based offset build |
| Object-table production crash tests | 3 passed, 1 ignored helper | Commit sweep, old-event-19 reproducer, selected GC cuts |
| Allocation gate image cuts | 4 passed | Fresh/reused gate subsets, old LP hiding and publication prefixes |
| Actual transactional Wasm | TRG5 update ACK42 then fresh guest recovered42 | Checked FileBacked log on strict CXL fsdax; frozen executable |

The cache-line and seeded-schedule rows are subcases of the Python run, not
additional independent test totals. Negative TLA checks pass by finding the
specifically expected counterexample; witnesses establish reachability.

The native instruction probe maps the raw CXL window to isolate transport
routing. The filesystem and application tests use fsdax. The application test
exercises the existing checked file-backed persistence API, whose kernel
flushes travel through CXL; it does not qualify Rust's internal native CLWB
storage setup API. Initial filesystem/application provisioning was imported
from a clean stock-QEMU baseline and is outside these cut tests.

The TRG5 run uses a newly seeded application, the repaired runtime and a fresh
guest after a kill/cut/restart sequence. Frozen ELF/initramfs/kernel/emulator
hashes identify the executed artifacts. Its manifest records two unit-test
import formatting changes between compilation and commit `15aac94081`; it does
not claim byte-exact source reproducibility. The earlier pre-TRG5 checkpoint is
retained separately and is not used as validation of the fix. Earlier failed
setup attempts also remain indexed separately.

## Correctness issue found while integrating production tests

The exhaustive mapped production commit test failed after persistence event
19 of 25, with one pending eight-byte word retained. The first word of a
32-byte metadata descriptor could publish Active state while its chunk address
remained stale. Cold recovery rejected the image. This was kept as a regression,
not removed from the cut matrix.

The replacement protocol, model checked before implementation, uses an aligned
atomic eight-byte authority gate. It persists descriptor bodies before publishing
Active. Retired reuse first durably converts the whole authorized extent to
Free at the next generation, before changing old framing. Ordinary free changes
only the gate and preserves generation; inactive body bytes are ignored by the
Free decoder. Recovery completes interrupted reuse conversion only after global
preflight. The storage format advances to TRG5 and rejects older research images.

The model covers two spans and two crashes, assuming retirement authorization
and atomic gates. It does not prove the whole production allocator or collector.
The final offset suite passes all 2,584 enabled tests. The mapped integration
sweeps every commit persistence event before and after execution, retains the
original event-19 reproducer, and cold-recovers twice after selected first/last
GC cuts. It does not exhaust every GC interruption point or run parallel
collectors in the serialized profile. The object-table build passes the three
production CXL tests as well.

The broad suite initially found old-format corruption/repair fixtures and a
pre-existing offset pin test failure. Corruption tests now bypass the checked
publisher explicitly, activation tests stage bodies before cutting atomic gates,
and obsolete Retired/Active acceptance is removed. The pin fixture replaces the
whole root with a fresh identity so the old chunk is actually dead; forwarding
anchors are no longer mistaken for reclaimable storage.

## Limits and reproduction

The native bridge accepts one device, one vCPU, TCG, TCP and fixed capacity.
Multicore QEMU, KVM, DMA/external writers, migration, device hotplug, dirty-shutdown
tracking and provisioning-failure recovery are not qualified. Real-DAX live
linear-payload growth rejects before mutation until a separate durable growth
protocol is provided. LSA is a separate,
eagerly persistent setup domain. No physical CXL latency or Optane-equivalent
performance claim is made. The in-process mapped failure profile is explicitly
serialized and requires all aliases to be gone before image restoration; its
scope is narrower than the abstract two-context model.

See `tests/transaction_cxl/README.md`, `guest/README.md`, `qemu/README.md` and
`model/README.md` for commands, contracts and source provenance. Evidence summaries
are in `docs/shisoft/cxl-failure-sim-2026-11-13/`; full images and traces remain in
`~/.cache/wasmtime-cxl-failures/`. Normal Wasmtime GC is unchanged.

## Checkpoints

- `0e0697c6ea`: bounded persistence models and deterministic shadow service.
- `e84bfe630c`: QEMU instruction bridge and failure qualification.
- `4cf0f0476e`: model of atomic metadata gates and interrupted reuse.
- `e2e88b558c`: shadow ownership, poisoning and constructor cleanup regressions.
- `41c7db80d1`: DAX guest setup, cut supervisors and application fixture runners.
- `15aac94081`: TRG5 production fix and mapped recovery regressions.

All work remains isolated on the research branch. The primary checkout remains
on `transaction`; no branch was removed and no upstream action was performed.
