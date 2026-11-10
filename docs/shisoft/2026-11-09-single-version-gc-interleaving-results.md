# Persistent GC interleaving without application MVCC

Implemented on `transaction` in `cf668e7b8d`, after the model gate committed as
`87da9ec66c`. A single-version application can now commit transactions between
persistent GC marking increments. The collector reads retained E records while
the application uses current values under its selected concurrency control.

This is the existing retained-graph collector, not a second algorithm. It still
supports one Store and quiescent host boundaries. Capture, recovery, F closing,
copying and reclamation exclude application execution. No live Wasm frame is
interrupted or rewritten. The full resident object table, scan reconstruction,
main log, record encodings and original WasmGC algorithms are unchanged.

## Implementation

The GC graph reader and latest-F union already used immutable committed records
independently of MVCC. The configuration and recovery paths explicitly rejected
interleaving without the MVCC feature; those restrictions are removed. The
actual prerequisites remain checked native storage, an exact reconstructible E,
source protection, closed reference provenance and maintenance admission.
Opening marking never grants source retirement permission.

`TransactionPersistentCollector::supports_interleaved_marking()` expresses the
algorithm capability. Component validation and runtime capture/admission retain
their separate responsibilities. Interleaving can be requested with either
visibility implementation:

```rust
let config = wasmtime::TransactionPersistentGcConfig {
    interleave_transactions: true,
    ..Default::default()
};
```

The caller must inspect `transactions_allowed` before running application work.
An incomplete report alone does not permit it. Manual defaults remain exclusive.
Automatic scheduling defaults to interleaved marking in both builds. Recovery
continues the mode recorded by the unfinished cycle rather than reinterpreting
it using the new process's defaults.

The interleaving fixtures and closing observers are now available without MVCC.
They cover current reads and commits while E remains fixed, pointer moves,
partial arrays, aborts, below-frontier promotion, floating objects, registered
host aliases, final exclusion and two-region recovery from a carried C baseline.
The shared crash tests exit three times during marking, once before the final
seal and once after it, then verify current values, E-only survivors, aliases
and later-cycle reclamation.

## Terminal failure found and repaired

The source audit found an existing single-version commit problem. Staged VM
globals and volatile object payloads could be installed before the final durable
marker. On a pre-marker failure, abort freed new objects and cleared the
workspace without restoring those RAM values. A new regression reproduced it:
after a failed transaction assigned null to the root, reading the former root
trapped instead of returning its original value.

The single-version commit path now journals predecessors for globals, existing
volatile payloads, linear-memory granules and existing table elements. A
definitely uncommitted failure restores them before abort/free. Managed GC
predecessors have registered `OwnedRooted` references, and undo retrieves their
current raw values; native logical identities remain separate from WasmGC.

Growth is not reversible through this journal. An installation failure after
growth was requested, a rollback error, an uncertain final marker, or incomplete
installation after an accepted commit closes the Store for cold recovery.
Accepted commits are never treated as aborted. Publication bindings survive
long enough to quarantine even an error reported after active-workspace cleanup.
The process-local recovery-required flag survives that cleanup too.

Normal Wasm entry rejects quarantine before entry hooks or ordinary guest side
effects execute. Trap cleanup preserves accepted/uncertain allocations instead
of aborting them. GC admission also rejects quarantine. The five added terminal
regressions check:

- Null/new-root replacement and existing volatile payload rollback before LP.
- Memory byte/root rollback followed by more transaction and GC progress.
- Failed growth blocking writes, ordinary side effects and GC until cold reopen.
- Failure during post-LP object installation and after cleanup, preserving the
  accepted allocation and recovered value `777`.
- A DRC-managed external predecessor surviving its replacement write barrier.

An older unit test intentionally allowed missing root installation after an
accepted LP to clear active state. It now requires quarantine and retained
allocation ownership. These changes fix terminal semantics; they do not add a
new GC log, durable format or transaction snapshot implementation.

## Verification

| Final check | Result |
| --- | --- |
| Full default library, lock-based/single-version | 2,059 passed, 0 failed, 17 ignored |
| Full MVCC library, lock-based/MVCC | 2,198 passed, 0 failed, 18 ignored |
| Strict 2PL without MVCC, interleaving/failure tests | 12 passed, 0 failed, 1 ignored child harness |
| Optimistic validation without MVCC, same tests | 12 passed, 0 failed, 1 ignored child harness |
| Clean committed Rust source, five terminal regressions | 5 passed, 0 failed |
| Frozen TLA+ gate | All 21 expected outcomes matched, including eight new single-version checks |
| Interface-map logic | 168 cases: 84 compatible recipes and 84 rejected selections |

The focused clean-source and evidence details are recorded in
[the validation ledger](component-evidence/2026-11-09-single-version-gc/validation.json).
The full suites used the existing working checkout, preserving unrelated
Kotlin/toolchain and tmemory edits. The overlapping `libcalls.rs` changes were
staged separately; its original user delta remained uncommitted. Final parent
formatting was whitespace-only. The evidence identifies these source windows.
An isolated worktree at the runtime commit also passes all five terminal
regressions without the unrelated source edits. Its initial `--locked` attempt
refused stale dependency metadata; offline resolution added only the registry
source/checksum for the existing `json-from-wast` entry. No Rust source changed
in that worktree. This dependency-metadata limitation is retained in the ledger.

`SingleVersionGc.tla` has no application snapshot registrations: applications
read current accepted values, while GC reads E. Safe/progress checks explore
723 distinct states each. Controls expose overwritten E bodies, current-version
GC reads, stale application reads, stale F values and lost abort undo. A negated
witness reaches abort, crash/recovery, a later committed writer and completed
collection. The other 13 checks cover retained cuts, source/proof retention,
reference provenance and admission progress.

These are finite component models, not a Rust refinement proof, byte-level I/O
proof or guarantee for arbitrary CC/backend combinations. The existing ignored
measurement harness named `MVCC_INTERLEAVING` remains scoped to its historical
MVCC experiments; the feature-neutral regression fixtures provide this new
qualification. Cross-build store reopening, additional engines and the broader
component/performance matrix remain backlog work.

The [component contracts](2026-11-09-transaction-component-contracts.md),
[selection guide](2026-11-09-transaction-component-selection.md) and
[interactive map](2026-11-09-transaction-component-map.html) now separate
application MVCC from the collector's retained-view capability.
