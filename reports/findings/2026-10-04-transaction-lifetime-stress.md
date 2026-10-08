# Additional lifetime and identity verification

## Environment and scope

- Date: 2026-10-04; Linux 7.0.0-30-generic, x86_64 GNU/Linux.
- Base commit: `aec3e5725f6027ac50db5c0064ee7363e45980f9`.
- Existing dirty transaction branch; earlier runtime changes are preserved.
- Agent: Codex; exact model identifier is not exposed in this environment.
- User request: additional lifetime/identity tests and verification.

Four new public-API regressions extend the previous call-frame work. This
follow-up changes tests and documentation only, not runtime semantics. Earlier
findings and their logs are not overwritten. New logs are under
`reports/findings/transaction-lifetime-stress/`.

## Seeded graph histories

Test: `seeded_graph_histories_preserve_identity_through_gc_rollback_and_reopen`
in `tests/transaction_lifetime_stress.rs`.

The guest has six tagged native structs, each with a four-element native
reference array. An independent Rust model tracks values, edges, and the root.
Eight fixed seeds generate 64 operations per history: value/edge mutation,
array fill, array copy, and root publication/replacement/removal. Each operation
can commit or abort. Assertions require every operation kind to have both
outcomes in each seed, not just somewhere in the aggregate run.

After every operation, GC runs and the model checks every node's tag/value,
every array edge, the current root, and every pairwise object identity. This
covers duplicate aliases, self/shared references, arbitrary cycles, detached
host-held graphs, and transitions between volatile and persistent storage.
Array-copy expectations use a source snapshot, including self-copy, rather
than accidentally implementing forward-only copy in the model.

Both collectors, memory/checked-file storage, and Cranelift `None`, `Speed`, and
`SpeedAndSize` settings run each seed: 96 histories and 6,144 generated
operations per transaction feature profile. Initial host-held objects must
produce no durable root or object records before publication.

Each checked history finishes with an explicitly connected six-node cycle.
Two fresh-engine reopen rounds reconstruct aliases from durable roots, verify
the full model, reject an old Store's reference, abort a mutation, and then
commit a valid mutation. Root backing identities stay unchanged. An unrelated
ordinary GC type is compiled before reopening to vary engine type registration.
There are 96 fresh-engine reopen rounds per profile. This checks recovered
identity relationships, not equality of live handle numbers across Stores.

## Aborted-handle churn

Test: `aborted_graph_handles_never_resurrect_during_allocation_churn`.

An existing persistent root is mutated and temporarily replaced by a fresh
self-cyclic graph. A host callback captures the fresh reference and runs GC.
The transaction then explicitly fails with code zero, explicitly fails with
code seven, or traps on `unreachable`.

Across both collectors/backends, 64 rounds per configuration create 768
aborted captured identities per profile. Each abort is followed by a successful
fresh allocation and GC. The first and newest stale handles must still be
rejected; all captured stale handles are rechecked at the end. Original root
identity/value and durable record counts must remain unchanged. Checked files
contain only the original struct and its reference array, not aborted or
merely host-returned graphs.

Typed host calls validate transactional identities before entering Wasm.
Therefore supplying a stale identity even to `tref.eq` is rejected with
`unknown transaction object reference handle`, rather than returning false.
That is the current supported host-boundary behavior; the test does not relax
it to make an invalid reference usable. Reopened old-Store references are
rejected as cross-Store values, a different failure reason.

## Wide caller frames / operand stacks

Test: `wide_caller_frames_and_operand_stacks_keep_aliases_across_promotion`.

A guest frame allocates 96 fresh self-cyclic objects and keeps 192 none aliases
plus 96 read and 96 write locals. It places all 96 references on the operand
stack before a helper commits or aborts publication of one object. Host GC runs
inside the helper and again before a 96-argument transactional call consumes
the operands. Results check field values, each original/alias identity, every
self-cycle, and all 192 permission-local cleanup outcomes.

Both collectors/backends and all three optimization settings execute one
commit followed by two aborts: 36 wide-frame scenarios per profile. Checked
storage must contain exactly the one successfully published object; the other
95 objects per run remain volatile, and failed root replacements add nothing.
This exercises a wide ABI and spill pressure without claiming that any
particular machine register assignment was inspected.

## Failed call / tail targets

Test: `failed_call_and_tail_targets_abort_graphs_and_clear_pending_ownership`
in `tests/transaction_call_frames.rs`.

All twelve ordinary/transactional call and tail routes are tested with a target
that mutates an existing object, captures a fresh object, and traps. Applicable
indirect/reference routes also test null targets; indirect routes test wrong
signatures and out-of-bounds slots. Assertions match the exact expected trap,
not just any failure.

There are 28 route/failure combinations, both collectors/backends, and four
repeated owned/joined attempts: 448 failed-call scenarios per profile. Each
attempt verifies root and existing-field rollback, invalidation of a captured
new identity when the target ran, and absence of target execution otherwise.
A subsequent independent transaction must commit successfully, proving that
pending handoff/ownership did not leak into the next call. Checked object/root
records must not acquire the aborted temporary objects.

## Validation and reproduction

Debug/default-feature runs pass in both default transaction and MVCC profiles:
seven call-frame tests and three lifetime-stress tests. The complete selected
transaction integration group now has 58 passing tests per profile, including
reference-boundary, meeting, storage, reopen, Kotlin, and persistence fixtures.

The same ten call-frame/stress tests pass in release builds for both profiles,
using a narrower feature set: `cranelift,wat,gc-copying,gc-drc` plus transaction
features. Guest histories explicitly cover all three optimization settings in
both debug and release runs. Targeted rustfmt and `git diff --check` pass.

```sh
cargo test --offline --features transaction \
  --test transaction_lifetime_stress --test transaction_call_frames
cargo test --offline --features transaction,transaction-mvcc \
  --test transaction_lifetime_stress --test transaction_call_frames
cargo test --offline --release --no-default-features \
  --features transaction,cranelift,wat,gc-copying,gc-drc \
  --test transaction_lifetime_stress --test transaction_call_frames
cargo test --offline --release --no-default-features \
  --features transaction,transaction-mvcc,cranelift,wat,gc-copying,gc-drc \
  --test transaction_lifetime_stress --test transaction_call_frames
```

Final logs: `default-integration.log`, `mvcc-integration.log`,
`default-release-verified.log`, and `mvcc-release-verified.log`. Earlier logs
include fixture syntax and overly specific error-message expectations during
test development; these were test defects, not newly reproduced runtime bugs.
No additional runtime defect is demonstrated by this follow-up.

## Qualifications

Passing deterministic histories is stronger scenario evidence, not a universal
proof. These tests do not add or certify exceptional payload semantics,
suspended frames, imported host global enumeration, selected host commits,
mixed ordinary/native heaps, or unsupported ordinary aggregate tables. GC here
checks reference validity, not last-use reclamation of retained native objects.
No stack-frame rewriting, general stack walker, new proposal instruction, or
durable format change is introduced.
