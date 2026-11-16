# Stream-authority cache: bounded protocol check

Run `python3 check.py` here. Requires Java and tla2tools.jar; `TLA_JAR`
overrides its default path. The safe check must finish exhaustively with no
error, including deadlock checking. Each negative control and witness must fail
with exit 12 on its named invariant. Logs, state counts, the Java version, the
jar hash and the source hashes go to `evidence/`.

Code: `stream_authority` and `LogSegmentsGuard::drop` in
`crates/wasmtime/src/runtime/transaction/region_runtime/log_streams.rs`.

Scope: two runtimes that start with different authority, two reader threads
with one cache slot each, shared by both runtimes, and one writer making up to
three changes.

- **Writer.** It takes a runtime's registry mutex and changes the authority.
  Still holding the mutex, it publishes a version from the process-wide
  counter (the guard's `Drop` runs before its inner `MutexGuard` drops), then
  unlocks.
- **Reader.** It loads the runtime's version without a lock. If the slot
  carries that version, it returns the cached copy. Otherwise it locks the
  registry, reads the version and the authority together, and fills the slot.

A write takes effect when it is published. Before that, the mutex hides the
new value from every other path.

Invariant: `Linearizable`. Every returned authority was the runtime's
published authority at some point during that read.

Negative controls (each must violate `Linearizable`):

- `SkipPublish`: a write changes the authority without a new version.
- `PerRuntimeVersions`: versions count per runtime, so two runtimes can share
  a version and one runtime's cached copy answers for the other.

Witness: a cache hit after a write.

Sequentially consistent atomics are assumed; the acquire/release pairing on
the version is not checked. The authority is one abstract value: the issuer
presence, selected birth floor, revisions and slot addresses are published
together.

Callers rely on authority changes happening only under `gc_state` without
user permits (see `user_permit_stripes`), so a permit holder's reads are
stable across its call. That composition is argued in the code, not checked
here.
