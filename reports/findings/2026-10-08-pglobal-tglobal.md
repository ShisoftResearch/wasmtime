# Persistent and volatile transactional globals: verification ledger

Checkpoint: 2026-10-08. Scope: the experimental `pglobal`/`tglobal` split in
Wasmtime, the sibling `wasm-tools-transaction` toolchain, and the Kotlin frontend.
Existing unrelated working-tree changes are preserved.

## Implemented contract

- `tglobal` is transactional, Store-local, and nonpersistent; committing its
  value does not publish a durable root.
- `pglobal` is transactional and publishes supported reachable object graphs
  as persistent roots. Immutable and mutable slots are supported.
- Both categories share transactional-global indexing and `tglobal.get/set`.
- Global flags are `0x40/0x41` for `tglobal`, `0x50/0x51` for `pglobal`;
  import/export kinds are `0x43` and `0x53`, respectively.
- Kotlin `@TxnPersistent` emits `pglobal`; the distinct `@TxnGlobal` annotation
  emits volatile `tglobal`. Cross-category import/export matches are rejected.

The implementation and limitations are described in
[`transactional-globals.md`](../../docs/shisoft/transactional-globals.md).
These are local experimental encodings, not a standardized WebAssembly extension.

## Focused coverage

`tests/transaction_globals.rs` contains nine cases, all passing under the default
and MVCC transaction profiles: 18 focused test executions. Graph tests exercise
both Copying and DeferredReferenceCounting ordinary collectors.

| Configuration | Verified behavior |
| --- | --- |
| Volatile-only | Commit/abort, cyclic graphs, live-root retention, reclamation after clearing roots, no durable publication, initializer reset on reopen |
| Persistent-only | Immutable and mutable initialized roots, committed object updates, aborted updates, checked storage reopen |
| Mixed | Stable identity during promotion, volatile aliases to persistent objects, durable writes through aliases, aborted promotion, reference/scalar rollback, cycles, durable root deletion, recovery of only persistent globals |
| Encoding and type checks | Binary flags, roundtrip printing/reencoding, serialized metadata, imports/provider slots, invalid flags, category mismatches, transaction/permission restrictions |
| Shared region | Identically indexed volatile reference globals remain independent across Stores; retained graphs survive native collection |

The native concurrency controls run with persistent and volatile aliases to a
shared persistent object. A separate overlapping-transaction test verifies that
Store-local scalar `tglobal`s do not conflict. Both profiles and both collectors
pass. These controls are included in the integration totals below.

The compiled Kotlin reopen workload mixes `@TxnPersistent` bank state with
`@TxnGlobal` scratch references. Persistent balances recover while volatile
initializers rerun; a volatile alias can reference a persistent account.

Testing exposed and fixed two related MVCC assumptions: volatile references
must not be normalized into persistent identities, and volatile global authority
and histories need a Store-local domain to prevent cross-Store conflicts.

## Final verification ledger

Counts are passing test executions, not unique cases across feature profiles.
Repeated intermediate runs are excluded.

| Suite | Default | MVCC | Other | Result |
| --- | ---: | ---: | ---: | --- |
| Wasmtime transaction units | 603 | 691 | - | Passed |
| Selected native and compiled Kotlin integrations | 70 | 70 | - | Passed; one full external Deuce workload intentionally ignored per profile |
| Transaction tools | - | - | 147 | Passed |
| Kotlin frontend JVM tests | - | - | 8 | Passed |
| Patched toolchain library tests | - | - | 248 | Passed with one existing parser assertion filtered |
| Existing transaction proposal WAST cases | 173 | 173 | - | Passed |
| Total | 846 | 934 | 403 | 2,183 passing executions |

The selected integrations are call frames (7), Deuce concurrency (6), GC (10),
the global matrix (9), Kotlin toolset (14), lifetime stress (3), meeting contract
(3), reference boundaries (9), and checked reopen (9), per profile.

Default Wasmtime, transaction-enabled Wasmtime, transaction-plus-MVCC, and
auxiliary `wasm-mutate`/`wasm-smith` build checks pass. `git diff --check` passes
in both repositories. Existing compiler warnings remain.

### Known baseline test mismatch

The unfiltered sibling parser run still fails
`validator::tests::transactional_global_const_expr_uses_transactional_context`.
That assertion expects an ordinary-global initializer using a transactional
constructor to be rejected. The preexisting working-tree initializer policy
deliberately permits it when the expected reference has transactional identity.
This task preserves that policy and does not change the unrelated assertion.
The final toolchain run excludes exactly that assertion: encoder 34, parser 105,
printer 9, and WAT parser 100 passing tests. This is not an all-green unfiltered
toolchain claim.

## Reproduction

Run transaction units and the selected integrations with `cargo test --offline
--release`, using `--features transaction` and then
`--features transaction,transaction-mvcc`. Unit selection is
`-p wasmtime --lib runtime::transaction::tests`; integration names match the
ledger above and the corresponding `tests/transaction_*.rs` files.

Run `cargo test --offline --release -p transaction-tools` for the Rust tools,
and `gradle --offline --no-daemon -p examples/transaction-kotlin/buildSrc test`
with the installed test JDK/Gradle configuration for frontend tests. Kotlin
integration tests also require that JDK/Gradle configuration.

In the sibling toolchain repository, run:

```sh
cargo test --offline --release \
  -p wasm-encoder@0.258.0 -p wasmparser@0.258.0 \
  -p wast@258.0.0 -p wasmprinter@0.258.0 --lib -- \
  --skip validator::tests::transactional_global_const_expr_uses_transactional_context
```

## Compatibility and boundaries

Rebuild modules and compiled artifacts and create fresh checked storage. The
manifest/fingerprint and serialized artifact versions changed; old `tglobal`
roots are not silently reinterpreted as persistent.

Checked recovery supports transactional any-hierarchy object roots, not scalar
`pglobal` durability, transactional tables, or imported transactional globals.
Scalar commit/abort tests establish in-memory semantics only. The OCaml oracle
was not extended with this branch-specific `pglobal` encoding.
