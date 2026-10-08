# Transaction caller frames and tail boundaries

## Scope and environment

- Date: 2026-10-04.
- Platform: Linux 7.0.0-30-generic, x86_64 GNU/Linux.
- Base commit: `aec3e5725f6027ac50db5c0064ee7363e45980f9`.
- Working tree: existing dirty `transaction` branch, not pristine upstream.
- Agent: Codex; exact model identifier is not exposed in this environment.
- Requested work: test caller-only identities, call/tail variants, owner versus
  joined execution, commit/abort, and permissions; fix demonstrated gaps.

These are correctness findings in the transactional prototype, not assertions
of upstream security vulnerabilities. Reproductions instantiate and execute
Wasm through the public Wasmtime API, including the compiler's Wasm lowering.
They are not standalone Cranelift IR backend reproductions. No external issue,
pull request, review, or commit is created.

Tests: `tests/transaction_call_frames.rs`. Logs and earlier failing executions:
`reports/findings/transaction-call-frames/`.

## Reproduced and fixed defects

### Joined transactional tail rejected the active transaction

Before fix, an ordinary helper executing `return_tcall` while its caller owned
an active transaction failed with:

```text
transactional tail target is already active
```

Evidence: `default-first.log`; regression:
`caller_frames_preserve_volatile_graphs_and_transaction_authority`.

`TransactionState::request_tfunc_tail_start` incorrectly required no active
transaction. It now rejects an already pending transition, requests `Start`
only if inactive, and otherwise joins without taking ownership or leaving a
pending claim. The unit test
`transaction_tail_start_joins_without_stealing_or_leaving_pending_ownership`
checks this state machine, including single ownership claim and abort cleanup.

### Ordinary tail target lost finalization responsibility

Before fix, a `tfunc` dispatched through an ordinary tail call discarded its
owning frame without finalizing or handing ownership to the target. Subsequent
caller execution joined the leaked transaction; read/write locals remained
nonnull when the caller expected its owning boundary to clear them.

Evidence: `owner-first.log`, route `tail_direct`, transactional dispatch,
joined scenario, commit. Expected cleanup flag 1, observed 0.

Fix in `crates/cranelift/src/func_environ.rs`:

- Direct, indirect, and reference ordinary tails transfer active ownership.
- Ordinary defined Wasm functions claim a pending handoff on entry and use the
  existing owner-only typed-return finalization path.
- Transactional tails distinguish owning handoff from nonowning start/join.
- Ordinary functions with no native declarations also claim ownership: another
  module may tail-call them from an owning transactional function.
- Joined entries claim nothing and do not finalize the caller's workspace.

The cross-module regression uses a plain scalar target and a native object
root in the caller. A later independent abort cannot undo the first commit.
It is memory-only: checked storage's module-fingerprint restriction is not
silently relaxed. A separate mixed native/ordinary chain executes 10,000 real
tail calls with a 32 KiB Wasm stack, owning and joined, on both collectors and
both supported storage configurations.

### Host tail results discarded fresh joined allocations

Before fix, a host tail target reentered a joined Wasm `tfunc`, allocated an
object, and returned its reference. Finalization did not register the host
result, discarding the object before the surviving caller could use it:

```text
wasm trap: cast failure
```

Evidence: `host-results-before.log`; regression:
`host_tail_results_retain_fresh_joined_allocations`.

The common `HostFunc::array_call_trampoline` now registers typed native
parameters before callback execution and initialized successful results after
execution, while a transaction is active and before leaving the host GC root
scope. The shared helper handles native-any identities and exact external
wrappers, not arbitrary integer words or opaque host data. No results are read
when the callback fails. Typed and dynamic host APIs both have result coverage;
the shared unchecked path is not separately tested by this new matrix.

## Matrix and assertions

`caller_frames_preserve_volatile_graphs_and_transaction_authority` covers:

- Twelve ordinary/transactional direct, indirect, reference, and tail routes.
- Ordinary or transactional dispatch frames; owning or joined execution.
- Both collectors and memory/checked-file storage: 96 configurations.
- Two actual transactional-table routes with both dispatch kinds and
  collectors, memory-only: eight further configurations.
- Four repeated inputs per owned/joined export: 832 scenario calls per profile.
- Caller-only fresh local and operand values, argument rollback, returned
  shared/cyclic struct-and-array graphs, GC, owner cleanup, and reacquisition.
- Abort-only host witnesses: newly allocated captured objects reject later
  access with `unknown transaction object reference handle`.
- Empty checked durable object/root records: volatile retention is not
  persistence. Successful graph cases have no incidental host capture roots.

`structured_frame_exits_preserve_results_and_clear_authority` covers eight
exit forms across both collectors/backends and repeated commit/abort inputs.
Returned identities survive subsequent transactions and GC. Live permissioned
locals are checked at surviving exits; dead return frames are not roots.

The permission-results regression checks rejected writable-result widening
for direct/reference/ordinary-table
indirect calls, joined helper permission parameters, owner cleanup, later
acquisition, stale nullable read/write traps, and recovery after trapping.
This is not an exhaustive proof of all tail-result validation permutations.

The host result matrix covers all twelve dispatch routes, typed/dynamic APIs,
both collectors, and both backends: 96 cases per profile. Each fresh reference
comes from joined reentrant allocation, crosses GC and terminal finalization,
and remains readable afterward without durable publication.

## Approach: no frame rewriting added

Stack slots carry stable handles; finalization rebinds their backing storage,
not the stack slots. Root availability is a separate obligation:

- Joined callees leave their caller's active workspace intact.
- Owning structured exits register none locals and typed results.
- Live structured-exit operands are carried as typed block/branch results.
- Eliminated tail frames have no surviving locals; arguments, results,
  containers, and registered escapes carry surviving identities.
- Host boundaries register native parameters and successful results.
- Read/write authority is cleared at an owning boundary and reacquired through
  a none identity in the next transaction.

No stack-frame identification, general stack walker, ordinary GC pointer-map
reuse, or persistence of every allocation is introduced. This is evidence for
the covered synchronous paths, not a proof for every possible live location.

## Compiled-artifact compatibility

Transaction-enabled engine serialization metadata is version 1 instead of 0;
the version is also hashed into compile-cache compatibility keys. Old compiled
code without ordinary-entry ownership claims must not be accepted silently.
The new serialization unit test modifies only a trusted precompiled module's
engine version byte and verifies rejection. Recompile old artifacts/caches.
Feature-off version/hash behavior and durable storage format are unchanged.

## Validation

All commands use `--offline`. Default profile enables `transaction`; MVCC
enables `transaction,transaction-mvcc`.

- Full Wasmtime library tests: 1,214 / 1,345 passing; eight ignored each.
- Filtered transaction library tests: 788 / 917 passing; three ignored each.
- Selected integration suites: 54 / 54 passing. Test targets: call frames,
  reference boundaries, meeting contract, storage, reopen, Kotlin toolset,
  persistence WAST. Expanded final call-frame rerun: six / six passing.
- Proposal WAST corpus: 173 / 173 passing configurations; existing MVCC
  conflict-fixture adaptation still applies.
- Standard cross-module tail-call WAST corpus: two / two passing.
- Feature-off `std,runtime,cranelift` cargo check: succeeds with warnings.
- Targeted rustfmt and `git diff --check`: pass.

Reproduce the new regression suite:

```sh
cargo test --offline --features transaction --test transaction_call_frames
cargo test --offline --features transaction,transaction-mvcc \
  --test transaction_call_frames
```

Full logs include `default-full-lib.log`, `mvcc-full-lib.log`,
`default-integration.log`, `mvcc-integration.log`, `default-corpus.log`,
`mvcc-corpus.log`, `default-tail-corpus.log`, `mvcc-tail-corpus.log`,
`default-matrix-final.log`, `mvcc-matrix-final.log`, and `feature-off.log`.

## Limits / remaining work

Ordinary tables of native aggregate references still have the previously
identified compiler panic and need fail-closed handling. Checked durable
transactional-table storage is unsupported. Ordinary function tables inside a
statically transactional context require an ordinary bridge or an actual
transactional table; the tests respect that validation contract.

Host-created/imported global enumeration, selected host commit while Wasm
frames are live, exceptional payload handoff, and suspended continuations
remain qualified audit gaps. This work does not establish a Kotlin async or
exception contract, arbitrary host-effect rollback, or checked cross-module
storage interoperability. No new proposal instruction or persistent-global
extension is introduced.
