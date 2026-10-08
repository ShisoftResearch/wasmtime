# Transactional globals and persistent roots

This research branch distinguishes transactional state from durable state.
`tglobal` participates in commit and abort but does not make its value a
persistent root. `pglobal` participates in the same transaction and publishes
the supported object graph reachable from its committed value.

## Encoding and access

| Declaration | Immutable flags | Mutable flags | Import and export kind |
| --- | --- | --- | --- |
| `global` | `0x00` | `0x01` | `0x03` |
| `tglobal` | `0x40` | `0x41` | `0x43` |
| `pglobal` | `0x50` | `0x51` | `0x53` |

`0x40` selects the transactional namespace; `0x10` adds persistence.
The existing shared flag `0x02` is orthogonal. Persistence without the
transactional bit is malformed. These are experimental branch allocations,
not standardized WebAssembly encodings. Identical bytes in other grammar
positions, such as subtype constructors, do not select a global.

Both declarations share the transactional-global index space and the existing
`tglobal.get` and `tglobal.set` instructions. No new access opcodes or
`pglobal.get`/`pglobal.set` aliases are introduced. Ordinary globals remain in
their separate index space.

```wat
(tglobal $scratch (mut (tref null $Node)) (tref.null $Node))
(pglobal $bank (mut (tref null $Node)) (tref.null $Node))
(tfunc $publish
  (tglobal.set $bank (tglobal.get $scratch)))
```

Imports and exports must match the declaration's persistence category.
A `pglobal` cannot satisfy a `tglobal` import or vice versa, even with identical
value types. Imported access resolves to the provider's owning slot.

## Identity and lifetime

Assignments to either category acquire transactional global authority and
commit or roll back normally. Reading a reference grants no object-field
permission: callers still need `tref.cast_read` or `tref.cast_write`.
Retaining a reference never extends its transaction-scoped permission.

A committed `tglobal` retains an otherwise unrooted graph in the native
transactional volatile heap. Transactional GC treats live global values as
roots, including cycles and aliases. Clearing the last live root allows
volatile storage to be reclaimed. Assigning to `tglobal` neither promotes
that graph nor publishes a durable root.

Volatile global authority and MVCC histories include a Store-local domain,
so identically indexed `tglobal`s in different Stores remain independent even
when they share a persistent region. Persistent globals keep the shared
region's canonical object identities in their MVCC snapshots.

Assigning the same object to `pglobal` promotes the reachable graph without
changing its handle or identity. Existing volatile-global, local, and host
aliases remain valid. Updating an already persistent object through a
`tglobal` alias still updates that persistent object; it does not demote it.
Aborted assignments and object mutations are not published.

Supported non-null `pglobal` object initializers are published after successful
instance startup if no binding has already been published. This includes
immutable slots with mutable object fields. Recovered bindings are installed
before startup and are not replaced by initializers.

## Kotlin declarations

```kotlin
@TxnClass
class Account(var balance: Long)

@TxnPersistent
var bank: Account = Account(1_000L)

@TxnGlobal
var scratch: Account = Account(10L)

fun publishScratch() {
    transaction { bank = scratch }
    transaction {
        check(bank === scratch)
        scratch.balance += 1L
    }
}
```

The frontend emits `pglobal` for `@TxnPersistent` and `tglobal` for `@TxnGlobal`.
Each declaration gets its own binding and guarded transactional initializer.
Imports, aliases, wildcard imports, and fully qualified annotation names are
supported. Applying both annotations to one property is rejected.
Both annotations currently require top-level, explicitly typed, non-null
reference `var` properties with initializers, without custom accessors or
delegates. Scalar properties are not supported.

## Recovery and compatibility

Checked storage recovers `pglobal` object bindings, not `tglobal` values.
Volatile values reset to module initializers, including scalar `tglobal`s,
even when their former targets were reachable through a persistent root.
Kotlin volatile property initializers run again in a fresh instance.

Checked storage accepts transactional any-hierarchy object references as
persistent global roots. Scalar `pglobal` values, transactional tables, and
imported transactional globals are not supported by checked recovery.
In-memory scalar `pglobal` commit and abort do not imply scalar durability.

This is a breaking change. Rebuild modules and compiled artifacts and create
fresh checked storage; old `tglobal` storage is not silently reinterpreted.
The checked manifest and fingerprint domain are version 2. Serialized artifact
version bytes are 2 with transaction support and 3 without it, preventing older
metadata from silently losing the persistence bit.

## Verification

`tests/transaction_globals.rs` covers volatile-only, persistent-only, and mixed
modules, both collectors, mutable and immutable initializers, rollback, cycles,
promotion aliases, reopen, flags, import/export mismatches, permissions, and
serialization. The Kotlin reopen workload checks volatile reinitialization
alongside bank recovery. Native concurrency controls exercise persistent and
volatile aliases to a shared persistent object.

The proposal WAST harness also generates `transaction-pglobal` mirrors for every
global-bearing original script, without editing the OCaml reference corpus.
Mirroring changes declarations and import/export kinds, not `tglobal.get/set`
instructions, identifiers, export names, or assertion diagnostics. Quoted
modules and transactional global encodings inside binary fixtures are covered.
Native global tests use named `tglobal`/`pglobal` variants of a shared test body;
durability-specific scenarios remain `pglobal`-only and check real storage reopen.
The complete follow-up ledger is in
[`global-test-mirrors`](../../reports/findings/2026-10-08-global-test-mirrors.md).
