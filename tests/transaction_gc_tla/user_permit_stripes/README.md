# Striped user permits: bounded protocol check

Run `python3 check.py` here. Requires Java and tla2tools.jar; `TLA_JAR`
overrides its default path. The safe check must finish exhaustively with no
error, including deadlock checking. Each negative control and reachability
witness must fail with exit 12 on its named invariant. Logs, state counts, the
Java version, the jar hash and the source hashes go to `evidence/`.

Code: `crates/wasmtime/src/runtime/transaction/region_runtime/user_permits.rs`,
`begin_user_transaction_region` and `begin_persistent_gc` in
`region_runtime.rs`, and `close_user_admission_fast` /
`publish_user_admission_fast` in `region_runtime/atomic_read_witness.rs`.

Scope: three users and two stripes. Two users share the first stripe, so
lock-free entries contend on one word. Actors:

- **Users.** A user reads the mirror. If it is open, the user makes one
  compare-exchange on its stripe, which fails if `CLOSED` is set. Otherwise,
  or on failure, the user takes `gc_state`. Under the lock it checks canonical
  admission (`gc_active`) and enters with a fetch-add that keeps `CLOSED`.
  Exit is a lock-free fetch-sub.
- **GC.** It takes `gc_state` and counts with a freeze, one stripe per step.
  If the count is zero, it closes: freeze, mirror off, `gc_active` on. It then
  releases without thawing and works with the lock free. To end, it retakes the
  lock, clears `gc_active`, opens the mirror and releases with a thaw.
- **Quiescent holder.** Stands for `attach_durable_stream_issuer`,
  `restore_durable_stream_allocator` and similar. It takes the lock, freezes
  and counts, acts only if the count is zero, then releases with a thaw.

Release thaws one stripe per step, still holding `gc_state` (the guard's
`Drop` runs before the inner `MutexGuard` drops), and only while the mirror is
open and the stripes are frozen. Every action is one atomic step of the code:
a load, one read-modify-write, or a critical section under `gc_state`.
Sequentially consistent atomics are assumed; the code's acquire/release
orderings are not checked here.

Invariants (`Safe`):

- `CountsExact`: each stripe's count equals the permits its users hold.
- `GcExcludesUsers`: no user holds a permit while GC is active.
- `QuiescentExcludesUsers`: likewise during the quiescent holder's action.
- `MirrorCoversStripes`: with `gc_state` free, an open stripe implies an open
  mirror, and an open mirror implies canonical admission.

Negative controls (each must violate `GcExcludesUsers`):

- `CountWithoutFreeze`: count without setting `CLOSED` (`observe` in place of
  `freeze`).
- `ThawAlways`: thaw on release even with the mirror closed.
- `EnterIgnoresClosed`: the lock-free entry does not check `CLOSED`.

Witnesses (each must be reachable): GC active, the quiescent action, a
lock-free entry after a completed GC (thawing reopens the fast path), and an
entry under `gc_state`.

This is safety only. Condition-variable waits, poisoning, panics, the
attached-store hint and the collective generation are not modeled, and neither
is fairness or progress.
