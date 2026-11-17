# Transactional Kotlin on Wasmtime: First-Cut Persistence Design

Date: 2026-09-10

Status: Working design after the September 9 discussion with Eliot Moss

Current priority (2026-10-04): correctness closure against the meeting examples,
not further performance work. The requirement-to-test map, explicit gaps, and
next correctness items are in `docs/shisoft/2026-10-04-meeting-correctness-coverage.md`.

The current implementation of handles, aliases, escape retention, permission
cleanup, and reopen is documented in
[Object identity and lifetimes](transaction-object-identity-and-lifetimes.md).

## Purpose

### Implemented Kotlin Global Syntax (2026-10-02)

New Kotlin source declares persistent roots as initialized top-level properties:

```kotlin
import twasm.TxnClass
import twasm.TxnPersistent
import twasm.transaction

@TxnClass
class Account(var balance: Long)

@TxnClass
class Bank(var alice: Account, var bob: Account, var note: String = "initial")

@TxnPersistent
var bank: Bank = Bank(Account(1_000L), Account(200L))

val balance: Long = transaction { bank.alice.balance }
val alice: Account = transaction { bank.alice }
```

`@TxnPersistent` takes no arguments. The Kotlin PSI frontend generates distinct
bindings for each declaration, removes the ordinary backing field, and emits
typed accessors. The Wasm rewriter replaces those accessors with `tglobal.get`
and `tglobal.set`; two roots of the same Kotlin type remain independent.

Each initializer runs in its own transaction during Kotlin startup. A committed
non-null slot skips subsequent initialization without evaluating the expression.
An explicit abort rolls back the new root and its objects and fails startup.
Assignments to the property inside a transaction also roll back on abort.

This first version requires a top-level, non-extension `var`, an explicit
non-null persistent-class type, and an initializer. Custom accessors, delegates,
nullable roots, scalar roots, and generic root types are rejected.

Supported references now cross persistent boundaries implicitly: callers do not
need `make_txn_ref(value).get()` for strings, approved copyable objects, or
persistent objects. This applies to constructor arguments, field and array
assignments, root publication, and arguments passed through transactional
helpers. Captured variables, ordinary globals, typed function results, and
control-flow joins are accepted when their concrete GC type is supported.

The conversion is a lowering policy, not an eager clone or a new WebAssembly
instruction. Native reference lowering and existing commit-time graph promotion
preserve identity and aliases. Permission acquisition remains scoped to
transactions. Concrete-type checks, declared copyable layouts, denied-type
checks, and runtime graph validation still apply; untyped or unsupported
references are not made safe merely by assignment. The explicit helper remains
available but is no longer required at supported boundaries.

```kotlin
val note = "transfer"
transaction {
    bank.note = note
}
val retained = transaction { bank.note }
check(retained === note)
```

The end-to-end bank test also captures a `TransferNote` object declared copyable in
the sidecar, passes its string through a transaction helper, checks alias
identity across commit, and verifies that abort restores the previous field.

The generated sidecar is `bank/build/txnGlobals/twasm.kotlin.json`, not the
hand-written input `bank/twasm.kotlin.json`. Build with a complete JDK (including
`javac`) and Gradle:

```sh
cd examples/transaction-kotlin
gradle :bank:compileDevelopmentExecutableKotlinWasmWasi
```

Generated slots are module-local, not a schema compatibility mechanism. There
is no `@TGlobal` alias or migration promise across declaration reordering,
renaming, or module rebuilds. The checked single-module path now rebinds recovered
roots into a live module before startup. Unchecked recovery still leaves slots
unbound; reads and writes of those slots fail closed, including in another store
attached to the recovered region.

Coverage includes frontend rejection tests, distinct same-type slots, actual
Kotlin/Wasm startup success and zero-code initializer abort, repeat-initializer
guards, assignment rollback with identity preservation, and durable root records.

### Checked Live Reopen (2026-10-02)

The first reopen milestone now has public research-branch host methods:
`Store::create_transaction_storage` and `Store::open_transaction_storage`.
The original internal checked-storage helpers delegate to these methods for
tests. Embeddings do not need those helpers or a caller-computed fingerprint.
The host compiles the rewritten module with `Config::retain_wasm_bytecode(true)`
so its exact input bytecode is retained without guest-debug instrumentation.

The startup sequence is:

1. Fresh creation refuses to overwrite existing memory/log files. It writes and
   syncs a versioned `<log-path>.module` manifest containing the exact rewritten
   Wasm bytes before creating storage.
2. Reopen compares the manifest with those exact bytes before recovering storage.
   Missing, truncated, corrupt, and changed-module manifests are rejected. The
   comparison is stronger than relying on the existing 64-bit namespace hash.
3. Struct and array layout IDs come from stable module type positions, not
   process-local Engine type indices or shape-only deduplication. Their canonical
   durable fields/elements use 16-byte ABI slots. Recovery binds these IDs to
   the current Engine's registered types.
4. Standard instantiation derives the namespace from the checked module bytes.
   An explicitly supplied namespace must still match. It installs recovered
   `tglobal` roots, including committed null roots, before constant initializers
   and the start function. Runtime startup setters cannot overwrite those roots.
5. The generated Kotlin initializer's null guard skips an existing bank. Explicit
   program transactions can still change roots; arbitrary user start functions
   are not suppressed. In particular, user code that intentionally initializes
   a null root can still do so.

Root rebinding reconstructs native handles while retaining the durable object
IDs. Subsequent transactions acquire fresh permissions; no prior transaction's
read/write permission survives restart. Aliases and cycles refer to the same
recovered objects rather than independent copies.

Constant-initializer objects needed an additional publication step: being in the
native persistent object table does not mean an object already has a committed
record in the file-backed log. Commit now stages the unpublished reachable
initializer graph, including Kotlin runtime metadata, with its root. Otherwise
a bank could read correctly after restart but fail when a later write revisited
a missing metadata edge. Checked recovery also rejects missing durable graph
objects instead of exposing an incomplete graph.

The executable example is
`examples/transaction-kotlin/reopen-test/src/wasmWasiMain/kotlin/Main.kt`:
`prepareReopen` persists balances, an account alias, a two-node cycle, and a
string. A new Engine/Store reopens the bank, `continueAfterReopen` verifies abort
rollback and commits another transfer through the alias, and a third Engine/Store
verifies that commit. Repeating the generated initializer does not reset balances.
Core WAT tests additionally cover persistent array roots and nested constant
objects with same-shaped but differently typed layouts.

This path deliberately supports one checked module instance per Store, defined
transactional object-root globals, and the same instance topology on reopen.
Imported transactional roots, scalar transactional roots, recovered persistent
tables, module upgrades, root-slot migration, and general multi-module rebinding
are not supported. Existing unchecked storage helpers do not gain this contract
automatically. Initialization of the manifest and storage files is not an atomic
multi-file operation; an interrupted/failed fresh creation may require cleanup.
The manifest is a compatibility guard, not a cryptographic authenticity check.

Validation commands, with a complete JDK and Gradle on the environment:

```sh
cargo test --offline --features transaction --test transaction_storage --test transaction_reference_boundaries --test transaction_reopen --test transaction_kotlin_toolset --test transaction_persistence_wast
cargo test --offline --features transaction,transaction-mvcc --test transaction_storage --test transaction_reference_boundaries --test transaction_reopen --test transaction_kotlin_toolset --test transaction_persistence_wast
```

Validation results, rerun with independent bytecode retention on 2026-10-04:

| Suite | Default single-version | MVCC |
| --- | --- | --- |
| Library | 1,211 passed, 8 existing ignored | 1,342 passed, 8 existing ignored |
| Kotlin toolset, including live bank reopen and table inspection | 13 passed | 13 passed |
| Persistence WAST integration | 4 passed | 4 passed |
| Checked live reopen | 9 passed | 9 passed |
| Public host storage API | 9 passed | 9 passed |
| Mixed-reference boundaries, including both collectors | 7 passed | 7 passed |
| Transaction corpus | 173 passed | 173 passed with the labelled MVCC conflict fixture |

The complete transaction-tools suite also passed during the previous table audit, including 79 Kotlin rewrite
tests and 3 Wasm shape-inspection tests. The ordinary GC integration selection
passed all 114 tests during the boundary audit. Targeted
Rust formatting checks and `git diff --check` passed.

The Kotlin builds and execution tests ran with a complete JDK and Gradle; they
were not environment-skipped. The corpus qualifications from the permission
audit still apply: the MVCC-adapted trial is not unmodified proposal conformance.

The subprocess test commits a graph and exits without running Store destructors;
the parent reopens it and commits another change. This exercises recovery after
process exit, not interrupted-commit or physical power-loss certification.

### Public Host Storage API (2026-10-04)

The checked path is now usable without test-only host calls:

```rust
store.create_transaction_storage(&module, "bank.memory", "bank.log", 64)?;
let instance = linker.instantiate(&mut store, &module)?;
```

In a later process, compile the exact same rewritten Wasm, create a new Store,
and open rather than create:

```rust
store.open_transaction_storage(&module, "bank.memory", "bank.log")?;
let instance = linker.instantiate(&mut store, &module)?;
```

`Instance::new`, ordinary `Linker::instantiate`, and ordinary
`InstancePre::instantiate` all use automatic namespace binding on this path.
Lower-level explicit-namespace methods remain available and reject a mismatched
namespace. Imported host functions can still be supplied through the linker.
For Kotlin/WASI, the host separately invokes the exported `_start` after
instantiation, as the executable Kotlin reopen test does; this is not an
automatic call to a WASI command export.

Configuration must precede allocating instances, including host table/memory
instances, and must not replace already configured transactional storage. The
parent directories must exist. File paths are normalized to absolute paths;
empty paths, aliases through parent-path spellings, and symbolic links at the
storage filenames are rejected. The memory, log, and `<log-path>.module` paths
must be distinct. The memory file is allocated lazily when transactional linear
memory is used; native object-only examples need only the log and manifest.
`tx_log_blocks` specifies the initial log capacity in 512 KiB blocks, so 64 blocks
is 32 MiB. The prototype does not automatically grow that region.

Setup has two error categories:

- **Preflight failure:** unsupported/cross-engine module, bad paths, an existing
  image on create, or missing/corrupt/changed manifest on open. No backend recovery
  runs, and the same Store can retry with corrected inputs.
- **Incomplete backend setup:** once filesystem/backend setup starts, any error
  leaves instantiation blocked. Discard that Store and inspect partial files
  before retrying. A failed create can leave a manifest; opening a corrupt log
  must not silently instantiate a fresh bank or overwrite committed state.

These are research-branch Rust APIs, not an upstream Wasmtime API or a new
WebAssembly instruction. They retain the single-module, same-topology,
exact-byte contract and require retained bytecode, normally enabled with
`Config::retain_wasm_bytecode(true)`. Neither the crate's `debug` feature nor
guest-debug instrumentation is required. A concurrency-control feature must
also be selected when disabling default features. There is no schema migration, cross-process
locking, recoverable table support, persistent linear-memory certification,
automatic retry of arbitrary guest/host effects, or physical power-loss guarantee.
Callers must provide exclusive access to the storage files.

The executable native-Wasm bank host is `examples/transaction_storage.rs` with
`examples/transaction_storage.wat`. Run once with a fresh directory, then reopen:

```sh
cargo run --offline --features transaction --example transaction_storage -- create /tmp/twasm-bank-demo
cargo run --offline --features transaction --example transaction_storage -- open /tmp/twasm-bank-demo
```

The first process prints `balance: 1000 -> 975; abort: 7; aliases: preserved`.
The next prints `balance: 975 -> 950; abort: 7; aliases: preserved`. Each run
commits a withdrawal, aborts another mutation, and verifies shared account
identity. Repeating `create` refuses existing storage. The actual Kotlin reopen
fixture also now uses these public methods and ordinary linker instantiation,
including recovered interface dispatch and retained aliases after GC.

Public-API tests cover three fresh-Engine/Store phases using all three standard
instantiation paths, preflight retry, preservation of existing files, normalized
path collisions, dangling symlinks, configuration order, missing-storage open,
and failed create/recovery blocking guest startup. This expands host usability
without broadening the persistence semantics or certifying crash behavior.

### Debug-free Bytecode Retention (2026-10-04)

Checked storage no longer uses guest debugging to retain the exact rewritten
Wasm input. Configure the engine before compiling the module:

```rust
let mut config = Config::new();
config.wasm_gc(true).retain_wasm_bytecode(true);
let engine = Engine::new(&config)?;
```

`Module::wasm_bytecode()` returns the retained binary input. For WAT input this
is the parsed binary, not the source text. Retention is disabled by default;
checked create/open rejects missing bytes before writing or recovering storage.
The manifest bytes and durable namespace calculation are unchanged. A bank
created with guest debugging can therefore reopen with separately retained
bytecode and no guest-debug instrumentation.

Retention writes the original bytes into the compiled artifact, rather than
trusting a separate caller-supplied byte buffer. Serialization, precompilation,
and compilation-cache hits preserve that association. The retention setting
participates in the compilation cache key. Deserialization uses the bytes
already in the artifact regardless of the receiving engine's retention setting;
enabling retention cannot restore bytes that were omitted at compilation.
Nested component core modules are retained separately, not as an entire
component binary. Recompile Wasmtime artifacts after branch metadata changes;
this is not a schema-migration feature.

`guest_debug(true)` still retains bytecode independently. Retaining bytes alone
does not enable debugger access, per-step VM instrumentation, breakpoint code
copies, or debug-specific compiler settings. It increases artifact size and
retained metadata footprint, not guest execution instrumentation. The native
bank example and Kotlin live-reopen test now use independent retention. The
native and Kotlin suites verify commit/abort, fresh permissions, stable aliases,
GC, root recovery, and recovered dispatch without guest debugging, in both
single-version and MVCC builds.

This removes a confounding debugging cost before performance measurement.
The first release-mode native-object baseline now covers transaction boundaries,
reads/writes, abort, publication, and checked recovery. The existing granule
contention harness supplies a separate companion matrix. Methodology, initial
local results, and limitations are recorded in
`docs/shisoft/2026-10-04-native-object-benchmark.md`; these are short exploratory
runs, not production performance claims. Further profiling and optimization are
deferred in favor of the meeting-driven correctness coverage map.

Additional retention validation: three integration tests cover the retention /
guest-debug configuration matrix, serialization/precompilation across opposite
retention settings, and cache-key separation. The library component test checks
both nested core-module byte ranges after serialization and precompilation.
Debugger regression tests pass (30 passed, 25 existing ignored), including
denying debugger access with bytecode retention alone. A standalone host with
only `transaction-cc-lockbased`, `cranelift`, `gc-copying`, and `wat` features
creates and reopens the example in separate processes; its feature graph has
no `debug` feature. Minimal transaction and transaction-disabled library checks,
targeted formatting, and `git diff --check` also pass.

This document explains the conceptual design of the transactional Kotlin and
transactional WebAssembly prototype implemented in the Wasmtime research
branch. It focuses on the programming model and observable semantics rather
than Rust implementation details.

The main questions are:

1. Which state is transactional, and which transactional state is durable?
2. How does an ordinary Kotlin/WasmGC object become persistent?
3. What happens to object identity, aliases, and reference equality during
   promotion?
4. How are persistent roots represented in WebAssembly?
5. What must commit, abort, crash, and recovery mean independently of the
   runtime implementation?
6. Which parts of the Wasmtime design should transfer to Wizard?

The current prototype answers some of these questions operationally, but not
all of its behavior should automatically become the language semantics. This
document distinguishes the agreed first-cut profile, current implementation
behavior, and deliberately deferred work.

## Decision Summary

The first prototype has a deliberately narrow persistence profile:

- Existing transactional globals (`tglobal`) are persistent roots.
- Persistence is dynamic: an object becomes durable when it is reachable from
  a committed persistent root, not merely because of its Kotlin class.
- Commit traces only the modified persistent roots and modified persistent
  objects, then follows references into the transaction-local graph.
- `pglobal` is not part of the current WebAssembly proposal or test suite and
  is not an implementation goal for this prototype.
- Persistent linear memory, persistent tables, module/schema evolution, and
  shared-everything integration are deferred.

This profile intentionally does not expose a source-level category for
transactional-but-nondurable roots. Such a category may be useful later, but
it is not needed to validate reachability-based persistence.

## System Context

The intended compilation and execution path is:

```text
Kotlin source
    |
    | @TxnClass classes, @TxnFunc functions, transaction blocks, roots
    v
Kotlin/Wasm compiler
    |
    | ordinary core Wasm with WasmGC objects
    v
transactional lowering
    |
    | transaction boundaries and transactional object operations
    v
transactional WebAssembly module
    |
    v
Wasmtime transaction runtime
    |
    +-- concurrency control and optional MVCC
    +-- transactional memory and object state
    +-- durable log and object records
    +-- recovery and persistent garbage collection
```

Wasmtime is currently the complete reference implementation and experimental
platform. Wizard is expected to use different internal data structures and
execution techniques. The two engines should nevertheless implement the same
language-level behavior.

## Kotlin Programming Model

The intended source-level model is approximately:

```kotlin
@TxnClass
class Account(var balance: Long)

@TxnClass
class Bank(
    var alice: Account,
    var bob: Account,
)

@TxnFunc
fun transfer(bank: Bank, amount: Long) {
    bank.alice.balance -= amount
    bank.bob.balance += amount
}

fun handleRequest() {
    transaction {
        val bank = root<Bank>("bank")
        transfer(bank, 100)
    }
}
```

The intended meaning of the source constructs is:

- `@TxnClass` says that instances of the class have a durable layout and are
  eligible to become persistent. It does not necessarily require every
  instance to be allocated durably.
- `@TxnFunc` says that accesses performed by the function participate in the
  current transaction.
- `transaction { ... }` establishes an atomic execution boundary.
- `root<T>(name)` identifies a durable entry point into a persistent object
  graph.

An object of an `@TxnClass` class may remain temporary. It becomes relevant
to durable state only if it is published through a persistent root or through
an object already reachable from a persistent root.

## Kinds of State

The runtime has several implementation storage classes. The first source-level
profile exposes only ordinary state and transactional durable state:

| State category | Concurrent access controlled | Survives successful commit | Survives process restart |
| --- | --- | --- | --- |
| Ordinary volatile | No transactional guarantee | Immediately visible | No |
| Transactional durable | Yes | Yes | Yes |

Transaction-local objects are an execution mechanism for constructing
transactional durable state. They can be read and written within a transaction
but survive neither abort nor restart unless commit makes them reachable from a
persistent root.

At the hardware level there may be only volatile and non-volatile storage.
These language-level categories describe semantics, not necessarily separate
physical heaps. An implementation may place them in one address space or move
an object between storage areas while preserving the required behavior.

### Current prototype

The Wasmtime prototype contains distinctions corresponding roughly to:

- ordinary WasmGC objects managed by the existing Wasmtime collector;
- transaction-local objects owned by an active transaction;
- shared volatile transactional objects;
- persistent objects represented by durable `ObjectId` values and durable
  object records.

These are useful implementation states. Shared volatile transactional objects
remain an implementation experiment, not a required source-language feature
of this milestone.

## Persistent Roots

Persistence by reachability requires durable starting points. A persistent
root associates a stable logical name or module location with either null or a
persistent object identity. At recovery, the runtime begins from these roots,
traces durable object references, and reconstructs the reachable graph.

### Current prototype behavior

The prototype treats committed transactional global references as persistent
roots. A transaction stages changes to transactional globals. During commit,
the runtime derives a root delta, publishes root records through the durable
log, and applies the root delta only as part of successful commit. Recovery
reinstalls the committed root state before persistent garbage collection.

For this prototype, this is the specified behavior: every used `tglobal` is a
persistent root. A root holds either null or a reference into the durable
object graph. Its runtime identity is the module instance and transactional
global index; the Kotlin root name is lowering-time metadata used to select
that global.

The Kotlin SDK's `root<T>("bank")` and `setRoot` markers lower to the matching
transactional global get and set operations. The user-visible string is not a
durable object key and must resolve unambiguously during lowering. A module
with several roots of the same type therefore needs explicit root-selection
metadata rather than type-only inference.

### Deferred root distinction

An explicit persistent-global feature, sometimes called `pglobal` in design
discussion, would allow a transactional global that does not survive restart.
It is not in the transactional WebAssembly proposal presently used for parser,
encoder, and runtime testing. We will not add it to the Wasmtime prototype
until it is specified. The current `tglobal`-as-root rule is the practical
first-cut contract.

### Questions beyond globals

Persistent tables may eventually be necessary if Kotlin output mutates tables
that affect recoverable state. Persistent linear memories may be useful for C,
C++, Rust, or other non-GC source languages. Neither is required to settle the
first Kotlin object semantics. Kotlin output should be inspected before table
support is designed; absent such a need, both features remain deferred.

## Object Lifecycle

The central lifecycle is allocation, publication, commit, and recovery.

```text
ordinary or transaction-local allocation
                 |
                 | stored into a persistent field/root
                 v
       reachability/promotion closure
                 |
                 | commit succeeds
                 v
      durable object records + root records
                 |
                 | crash and restart
                 v
       recovered persistent object graph
```

### Allocation

An `@TxnClass` class describes a layout that can be persisted. It does not
mean that every new instance immediately consumes durable storage. During a
transaction, Kotlin may allocate many temporary objects while processing a
request. Objects that never become reachable from persistent state should die
without durable writes.

The current implementation supports transaction-local allocation for this
purpose. A transaction-local object can participate in transactional reads and
writes, preserve aliases and cycles within the transaction, and disappear
entirely on abort.

### Becoming persistent

Promotion is a commit-time reachability operation. It begins only from entries
already present in the transaction write set:

1. Modified reference-valued `tglobal` roots.
2. Modified persistent structs.
3. Modified persistent reference arrays.

For each such modified value, the runtime follows a reference only when it
enters the transaction-local allocation area. It then recursively follows
references inside that transaction-local graph. Existing persistent references
need not be rescanned, and scalar fields and scalar arrays can be skipped.
This is a small, transaction-local tracing pass rather than a scan of all
globals or the entire persistent heap.

If the closure contains an unsupported object without durable layout or
identity metadata, the transaction must fail before durable commit.

The closure must preserve graph structure:

- two references to the same source object must still alias;
- a cycle must remain a cycle;
- null must remain null;
- every published durable reference must name a published or previously
  persistent object;
- no durable record may contain a process-local Wasmtime GC handle.

### Commit

Conceptually, commit performs these steps:

1. Validate that the transaction is permitted to commit under the selected
   concurrency-control policy.
2. Find and promote newly reachable persistent object graphs.
3. Finalize staged transactional memory, global, table, and object updates.
4. Append durable object, root, and memory records.
5. Flush the records required by the durability backend.
6. Publish one final commit marker, which is the durable linearization point.
7. Make the committed state visible and release transaction resources.

If failure occurs before the durable commit marker, recovery must treat the
new records as uncommitted loose ends. If the marker is durable, recovery must
observe the entire transaction. The implementation may perform visibility and
cleanup work after the marker, but that work must be recoverable and
idempotent.

### Abort and trap

Abort discards staged updates and transaction-local objects. It must not
change persistent roots or publish new persistent objects. A trap escaping a
transaction should have a specified relationship to abort; the simplest first
rule is that an uncaught trap aborts the transaction.

No reference to an aborted transaction-local object may later resolve to a
persistent object accidentally. Reusing internal slots or handles must not make
such a stale reference valid.

### Crash and recovery

Recovery reads committed durable records, chooses the committed winning
version for each durable object and root, restores their stable identities,
and ignores records without a corresponding commit marker. It then computes
reachability from persistent roots so unreachable durable records can be
excluded or reclaimed.

Recovery should satisfy:

- **failure atomicity:** either all or none of a transaction survives;
- **idempotence:** repeating recovery produces the same state;
- **identity stability:** a previously committed persistent object keeps its
  durable identity;
- **referential integrity:** every recovered reference is null or resolves to
  an object of a compatible recovered layout;
- **configuration independence:** backend and concurrency-control choices do
  not change recovered program-visible state.

### Reopen compatibility

The first prototype does not support module or schema evolution. Reopening a
store assumes compatible module type definitions, imports, and function
identity. Before recovery, the runtime should compare a stored fingerprint of
the rewritten module with the module being loaded and reject a mismatch.

An exact whole-module fingerprint is an adequate first implementation. A more
selective compatibility scheme may later allow changes that cannot affect
durable layout or durable function references, but must not silently accept an
incompatible store.

### New store versus reopened store

The Kotlin application needs an explicit lifecycle convention. A fresh store
must initialize its roots exactly once; a reopened store must recover roots and
must not overwrite them with initial values. The API may use separate startup
and recovery functions, or one entry point with a mode parameter. The choice
is open, but its observable behavior must be tested.

## Object Identity and Promotion

Object identity is the main unresolved semantic issue.

There are at least three relevant identities in the current implementation:

- a process-local Wasmtime `VMGcRef` for an ordinary live WasmGC object;
- a transaction-local or shared volatile `ObjectId` used by transactional
  object machinery;
- a persistent `ObjectId` stored in durable records and reconstructed after
  restart.

Internal identities may differ, but the source language needs a rule for what
programs can observe through aliases and reference equality.

### Strategy A: copy promotion with identity translation

Under this strategy, new objects are allocated in a transaction-local area.
At commit, the runtime copies only the reachable objects into persistent
storage and allocates persistent identities for them. Every reference in the
published closure is rewritten through a source-to-persistent identity map.

Advantages:

- temporary objects produce no persistent allocation or garbage;
- abort can discard the entire local allocation area cheaply;
- commit cost is proportional to the surviving graph rather than all
  allocations.

Risks:

- copying can produce a new internal object identity;
- all aliases, roots, staged fields, stack references, and returned references
  must be translated consistently;
- reference equality around the commit boundary is difficult to define if a
  source reference remains live;
- copying large surviving graphs increases commit latency.

The current Wasmtime promotion path mostly follows this model for
transaction-local objects: it reserves a persistent `ObjectId`, records the
source-to-promoted mapping, rewrites payload references, and stages the copied
payload.

### Strategy B: identity-preserving publication

Under this strategy, an object receives a logical identity when it first enters
the transactional object domain. Promotion changes its storage status or
durable location but not that logical identity. Physical object bytes may
still move; the stable identity is resolved through an object table or
directory.

Advantages:

- aliases and reference equality have a simple rule;
- references held across commit do not require a visible identity change;
- object relocation and recovery can remain hidden behind indirection.

Risks:

- identities may be consumed by objects that later abort or die;
- publishing an identity safely across stores and concurrent transactions may
  require reservation and namespace rules;
- object-table lookup and maintenance may add steady-state overhead;
- durable and volatile objects may need compatible identity domains.

The current implementation already performs in-place promotion for some shared
volatile transactional objects. Their `ObjectId` and concurrency granule can
remain stable while their classification becomes persistent. Transaction-local
objects can still be mapped to newly reserved persistent identities, so the
prototype currently contains elements of both strategies.

### Proposed language-level invariant

The preferred semantic requirement is:

> Promotion must preserve logical reference identity and aliasing, regardless
> of whether the implementation copies bytes or changes its internal object
> identifier.

This does not require every internal numeric handle to remain unchanged. It
requires all program-observable references to behave as references to the same
logical object. In particular:

1. If `a === b` before promotion, both references remain equal afterward.
2. If `a !== b` before promotion, promotion must not merge them.
3. A self-reference remains a self-reference after commit and recovery.
4. Returning or retaining a promotable reference across a transaction boundary
   must either preserve its meaning or be statically/dynamically forbidden.
5. After restart, references reached from durable roots preserve equality and
   inequality relationships from the committed graph.

The current work item is to test this invariant at the Wasm level: aliases,
cycles, `ref.eq`, locals, stack values, and returned references must either
continue to resolve correctly across commit or be rejected by an explicit,
documented rule. The prototype must not rely on accidental handle stability.

## Transactional Access and Concurrency

### Reference permissions and transaction boundaries

The September 16 discussion separates object identity from access authority.
An outer local such as `x: Transactional<Foo>` has nullable `tref none Foo`
type. It can retain an object reference across transactions. Reading a mutable
field requires `tref.cast_read`, and writing requires `tref.cast_write`; these
instructions acquire access in the current transaction. Permission is part of
the static type, not the runtime reference value. The subtyping relation is
`write <: read <: none`.

Allocation produces a writable reference. A compiler can retain it in a
nullable write local while assigning the same value to an outer none local:

```wasm
tstruct.new $Foo
local.tee $tmp
local.set $x
```

Here `$tmp` has write permission and `$x` has none permission. Reversing the
two local indices is invalid: `local.tee $x` leaves a value of `$x`'s declared
none type on the operand stack, which cannot be assigned to a write local.

At successful completion of the owning transaction, read and write locals are
set to null. This applies to fallthrough, direct branches, conditional branches,
branch tables, nonlocal branches, and returns. A nested block that joins the
same transaction does not clear the outer transaction's permissions. None
locals remain references and contribute escape roots for retention before
commit, not durable roots. Persistently reachable objects are promoted; other
escaping objects become volatile runtime-owned objects. The stable handle
resolves to the selected backing object without changing the local's value.

In `z = x.next; x.next = null`, the reference value is copied into `z`.
Clearing the field does not clear `z`; `z` retains the referenced object across
successful commit. This requires preservation of local roots even when the
object is no longer reachable through a transactional global.

### Escape retention is not durable publication (2026-10-04)

The boundary helper previously promoted surviving none locals and results
using the persistent graph-promotion path. A checked file-backed regression
showed the error directly: a local-only cyclic graph added two durable object
records even though the persistent root did not reference it. Identity tests
alone had not caught this distinction.

The helper now records escape roots in the active transaction workspace. Commit
first handles persistent reachability through transactional roots and changed
persistent owners. Finalization then follows escape roots and staged volatile
owners transitively, using the staged payloads. It materializes only reachable
transaction-local objects that were not already promoted, as volatile shared
objects. It remaps heap edges and rebinds native handles; it does not rewrite
stack slots or persist objects merely because a local contains a reference.

Both closures share the persistent promotion mapping, so a graph reachable
from both kinds of roots has one identity. Later persistent attachment promotes
the volatile graph in place, keeping its handles and shared `ObjectId`s.
Prepared volatile allocations participate in object-aware abort cleanup, and
escape roots are carried through workspace suspension/materialization. This is
not a new general-purpose collector for escaped objects after their last use.

The MVCC path must not take its no-update fast path when volatile payloads are
staged. Volatile objects continue to use the existing unversioned authority
rules; persistent objects use MVCC snapshots. Tests distinguish these cases
explicitly instead of assuming that returning an object makes it persistent.
Exact transactional external wrappers in persistent globals still contribute
their inner native reference to persistent reachability.

`meeting_local_only_escape_is_volatile_until_root_attachment` checks no extra
durable records during local retention, volatile mutation/growth, and abort,
then verifies publication and live reopen. The compiled Kotlin detach test
also checks that repeated local-only graphs add no durable object winners.
Unit coverage checks selective struct/array retention, aliases/cycles, stable
later promotion, and cleanup of prepared allocations on abort/failure.

The proposal's Locals section requires nulling permissioned locals on success
and permits either restoration or retention of local values on failure.
Wasmtime currently restores `tblock` entry values on abort. Kotlin now chooses
the stronger source-language rule: successful `transaction { ... }` blocks
publish assignments to outer scalar and reference locals; an explicit abort
restores their entry values. Surviving reference locals retain identity, not
read or write permission. Another transaction must acquire fresh access before
reading or writing their fields.

The Kotlin SDK uses inline begin/end/abort imports as compiler markers. The
rewriter removes those imports and emits a `tblock` in the enclosing function,
with local snapshots before entry and explicit restoration in its failure
handler. This makes local rollback independent of which local-failure behavior
a proposal-conforming runtime chooses. Transactional object writes roll back
with the transaction; ordinary heap, host, and external side effects are not
covered by the local-assignment guarantee.

The bank example expresses the intended contract: read `withdraw_amount` inside
one transaction, retain the same account reference in `x` and `z` across later
transactions, and verify that abort restores `withdraw_amount` and `x`. The
lowering contract is tested with a Kotlin-shaped Wasm fixture and the actual
Kotlin-compiled bank running in Wasmtime, including file-backed root recovery.
Whole-module native GC lowering preserves recursive callable types, native
constant initializers, and Kotlin's bulk-array operations. WASI imports retain
their ordinary host ABI. Ordinary globals holding native references are also
promotion roots at commit; otherwise Kotlin runtime caches retain discarded
transaction-local handles. This does not make ordinary global assignments
transactional or give them rollback semantics.

The Kotlin integration passes with both single-version and MVCC runtimes.
MVCC commits that only promote escaping objects still publish their payloads;
an empty transactional write set does not make such a commit read-only.
At that milestone the broader MVCC runtime suite still had 28 failures. The
subsequent combined permission/identity audit below resolved them; this is
historical context, not the current suite status.

### Combined Permission and Identity Verification (2026-10-02)

The runtime now has `transaction_permission_identity_lifecycle_matrix`: 36
combinations repeated three times, covering memory and file-backed stores,
commit and abort codes zero/seven, ordinary completion, direct/conditional/table
branches, an outer-block branch, and joined transaction blocks. Every run checks
shared struct/array aliases, cyclic back-references, root replacement, field and
array rollback, restoration of escaping none-permission locals, clearing of
read/write locals, and fresh write acquisition after a read transaction.
The test forces ordinary GC with newly allocated, unrooted extern references
between transactions. File-backed cases decode recovered payloads and check
the same shared identities, cycle edges, scalar values, and rollback state.

The actual Kotlin `permissionIdentityGraphExample` returns a cyclic graph,
captures its child in an outer local, stores shared aliases in an array, aborts
field/array/reference/scalar changes with code zero, and subsequently writes
through an alias and reads through the array. Startup checks it, and the host
calls it three additional times. Negative validation covers eleven invalid
struct/array accesses and attempts to widen none/read references into write
locals without acquisition.

Verification results:

| Scope | Result |
| --- | --- |
| Complete default Wasmtime library unit suite | 1,210 passed, 0 failed, 8 ignored |
| Complete MVCC Wasmtime library unit suite | 1,341 passed, 0 failed, 8 ignored |
| Kotlin integration, default and MVCC | 11 passed in each mode |
| Kotlin frontend | 4 passed |
| Kotlin lowering | 77 passed; complete transaction-tools suite also passed |
| Combined lifecycle matrix and permission rejection | Passed under default, MVCC, strict-2PL, and optimistic validation; 108 lifecycle runs per profile |
| File-backed persistence WAST integration, default | 4 passed |
| File-backed persistence WAST integration, MVCC | 4 passed |
| Default proposal WAST corpus, upstream spec diagnostic policy | 173 passed |
| MVCC WAST corpus with explicitly adapted conflict expectations | 173 passed; original conflict fixture retained for single-version testing |
| WAST harness and discovery regressions | 8 and 14 passed respectively |

The initial audit reproduced 28 MVCC unit failures. Follow-up fixes addressed
both runtime defects and obsolete test setup:

- Commit preparation now permits a null or ordinary externref predecessor when
  replacing it with an externalized transactional reference. It captures the
  predecessor's actual representation rather than assuming the staged value's
  wrapper kind. The operand-stack, GC-barrier, and snapshot-root tests all pass.
- MVCC snapshot reads remain nonblocking for versioned persistent objects.
  Unversioned volatile/workspace-shared objects and data/element segments instead
  retain ordinary conflict acquisition and read validation. Shared object write
  generations advance on completion/abort, and native MVCC commits validate
  unversioned reads before publishing. A new regression rejects stale segment
  readers at commit even when they do not repeat the read.
- Snapshot and fault-injection fixtures now use transactional functions, tref
  globals, and the separate transactional host-export APIs required by the
  current proposal. A mixed ordinary/transactional table fixture uses the
  runtime table index for its injected history and keeps its historical GC
  reference rooted rather than assuming a raw GC number is stable.
- The owning-block regression checks both modes: a competing write acquisition
  reaches the failure handler, while an MVCC persistent snapshot reader may
  observe the predecessor without conflicting with a staged writer.
- An expanded MVCC corpus run uncovered stale imported-table startup writes:
  direct physical initialization did not publish an MVCC version. Startup
  libcalls now receive an explicit imported-table flag from Cranelift and
  publish those writes through the transaction commit path. The regression
  checks latest reads, an untouched sibling, and an older snapshot with and
  without pre-existing version history. The full `telem.wast` now passes under
  MVCC, including clearing an imported transactional externref table element.

The alternate concurrency-control builds select exactly one control feature:
they disable default features, restore the usual Wasmtime features except
`transaction-cc-lockbased`, and enable either `transaction-cc-strict-2pl` or
`transaction-cc-optimistic-validation`. These runs exercise the combined matrix
and negative validators, not their entire feature-specific runtime suites.

The main regression commands are:

```sh
cargo test --offline -p wasmtime --lib
cargo test --offline -p wasmtime --features transaction-mvcc --lib
cargo test --offline -p wasmtime-transaction-tools
cargo test --offline --features transaction --test transaction_kotlin_toolset --test transaction_persistence_wast
cargo test --offline --features transaction,transaction-mvcc --test transaction_kotlin_toolset --test transaction_persistence_wast
WASMTIME_TEST_TRANSACTION_WAST=1 cargo test --offline --features transaction --test wast transaction-proposal
```

Kotlin integration requires Gradle on `PATH` and a complete JDK selected with
`JAVA_HOME`. Frontend tests run with `gradle test --rerun-tasks` in
`examples/transaction-kotlin/buildSrc`.

The loose-end recovery tests now assert each mode's actual pre-LP physical
contract: single-version installation leaves dirty bytes for undo recovery,
whereas MVCC leaves the committed predecessor in the backing file when the
injected failure occurs before installation. Both modes run the complete
recovery and subsequent-commit assertions, including a nonzero predecessor.

The 21 proposal diagnostic failures were wording differences, not acceptance or
execution failures. Proposal fixtures now carry the same `spec_test` setting as
the upstream Wasm corpus: invalid/malformed modules must still be rejected and
return/trap assertions must still succeed, but interpreter-specific error text
is not required to match. All 173 default-profile files now execute to
completion. A dedicated
harness regression proves that ignoring diagnostic wording does not accept a
valid module in `assert_invalid` or a wrong value in `assert_return`; permission
rejection unit tests also continue checking their compiler error category.
This is semantic corpus coverage, not strict diagnostic-text conformance.

The MVCC conflict fixture now uses explicit fixed-snapshot expectations.
When another selected transaction commits a global change from 10 to 100,
the existing driver reads 10 without aborting. An added fresh transaction reads
100. The subsequent change to 200 likewise leaves the existing driver reading
100, while a fresh transaction reads 200. Runtime snapshot and conflict rules
are unchanged.

`tests/transaction-mvcc/tconflict-basic.wast` contains the MVCC assertion
fragment. The harness combines it with the original proposal module, and checks
that all original invocations, arguments, assertion kinds, and ordering are
preserved, with only the two fresh-snapshot checks added. All 85 general
conflict-matrix cases still execute. Read-only transactions are not aborted
by competing versioned writes; readers see committed predecessors rather than
uncommitted writes. Write/write acquisition conflicts remain tested, as does
commit-time certification rejecting stale read/write dependencies, including
the cross-global write-skew cases.

The adapted trial is labelled `transaction-mvcc/simple-transactions/tconflict-basic.wast`,
not proposal conformance. The original proposal fixture remains unchanged and
passes in the default single-version profile. Both profiles now pass all 173
corpus files, using the existing upstream diagnostic-wording policy. The MVCC
result is profile-specific coverage, not a claim that the unmodified proposal
requires fixed-snapshot reads.

The transaction subset still has three ignored tests requiring real fsdax PMEM
or an explicitly requested release benchmark; the full library has eight
existing ignored tests. The checked live-reopen milestone described above now
adds end-to-end recovered-root rebinding coverage. Passing these suites does not
certify physical crash behavior, every optional feature combination, or general
multi-module/schema-upgrade recovery.

Module-defined function identities must be registered before constant
initializers run. Hosts use
`instantiate_with_transaction_module_namespace` with a stable, caller-supplied
namespace and reuse it when reopening durable state; simultaneously live
instances need distinct namespaces. Function pointers are
never serialized as durable identities. Ordinary exception throws in native
helpers remain ordinary throws, as the proposal allows; this is not a claim
that arbitrary Kotlin exception paths implement source-level local rollback.
Native object references in exception payloads are raw handles, not GC pointers.
This identity guarantee covers
the current invocation; durable reachability after restart still requires a
transactional root.

### Transaction expression results and explicit abort

The Kotlin API is `inline fun <T> transaction(block: () -> T): T`.
The block's last expression supplies its result, and blocks without a meaningful
result still return `Unit`. The result is published only after successful commit:

```kotlin
val withdrawAmount: Long = transaction {
    root<Bank>("bank").alice.balance
}

val account: Account = transaction { Account(42) }
val balance: Long = transaction { account.balance }

try {
    transaction<Long> {
        abortTransaction()
        123L
    }
} catch (_: TransactionAbortedException) {
}
```

An explicit `abortTransaction(code)` fails the owning block, restores its entry
locals, and causes `transaction` to throw `TransactionAbortedException` after
the failure handler completes. This now applies to `Unit` blocks too: callers
that previously continued after abort must catch the exception. No default,
partially computed, or rolled-back result is returned. The checked `end_result`
marker produces a success flag independently of the abort code, so abort code
zero is still failure. The old void `end` marker remains supported for existing
Wasm fixtures; the current SDK uses the checked marker.

The exception carries the code (`TransactionAbortedException.code`, added
2026-11-17). On failure the rewriter keeps the code in a function local, and
the `abort_code` marker reads it after the block ends. The SDK's inline
`transaction` reads it in the same function, right after `end_result`, so no
global state is involved. `examples/transaction-kotlin/accounts` uses it to
report the same abort codes as the Rust accounts guest.

Field reads between transaction blocks (2026-11-17). A function holding
transaction blocks is ordinary code between them. The production Kotlin
build inlines field getters there, for example `aborted.code` in the catch
handler, and a native field read is only valid inside a transaction. The
rewriter now routes each such read through a generated accessor transaction
function, as it already did for boxed scalars. That is what the development
build's getter call does anyway. The production (pre-Binaryen) build of
`examples/transaction-kotlin/accounts` now rewrites and passes the same
scenario as the development build. Binaryen-optimized output still cannot be
rewritten, because it strips the type names the rewriter maps by.

Scalar results are copied values. Returned native references are none-permission
identities preserved by local-root promotion at commit. Reading or writing
mutable object fields still requires another transaction; returning a reference
does not export read or write authority. Durable reachability after restart
still requires a transactional root.

Kotlin's generic ABI boxes scalar values. Compiler-generated reads and
construction of built-in scalar boxes outside the owning block are lowered to
small native helper functions with their own transaction boundaries. Packed
boxes retain signed/unsigned extraction. This does not make arbitrary mutable
field reads outside transactions legal. End-to-end tests cover scalar types,
nullable references, account identity, strings, arrays, `Unit`, and explicit
abort with restored locals. Arbitrary ordinary heap or host side effects still
do not gain rollback semantics.

The inline lowering rejects lexical nesting,
branches or returns that escape the transaction, and exception handling inside
the block. Nonlocal returns are rejected by the Wasm rewriter even though the
Kotlin inline API permits their syntax. Trap unwinding discards exited frames;
it does not resume execution
with restored locals. Joined transactional helper calls are not independent
commit boundaries, and an abort in them fails the owning block.

The reference interpreter currently omits permission cleanup for a direct
branch to the owning `tblock`. The Wasmtime permission milestone follows the
proposal's successful-exit rule and records this discrepancy rather than
treating the branch exception as part of the language contract.

For the first compiler implementation, emit casts at each mutable-field access.
Retaining permissioned temporary locals and removing redundant casts are later
optimizations. The immediate runtime tests cover successful-exit cleanup,
preservation of aliases, copying and detaching a field reference, abort
restoration, and validation failures for accesses with insufficient permission.

Each transactional operation records access to a logical granule. Granules may
represent memory ranges, globals, table elements, table sizes, or objects. A
selected concurrency-control policy determines whether an access proceeds,
waits, retries, or aborts. Optional MVCC changes version visibility but should
not change the language-level transaction contract.

The implementation currently supports multiple compile-time-selected
concurrency-control policies and multiple storage backends. These alternatives
should refine one common model with at least these properties:

- committed transactions have atomic visibility;
- inconsistent intermediate state is not exposed;
- aborted transactions have no committed effects;
- a crash exposes only transactions whose durable commit point was reached;
- recovery does not invent an ordering that violates the concurrency-control
  history;
- persistent roots and object graphs update atomically with other transaction
  state.

The benchmark matrix is useful for comparing mechanisms, but throughput is not
a correctness criterion. Every benchmark result should be accepted only after
its execution satisfies the relevant invariant or model-derived history.

## Host Effects

The runtime can roll back its own transactional state but cannot automatically
undo arbitrary host effects such as file writes, network sends, clock reads,
randomness, or mutation of host-owned resources.

The first semantic model should use a conservative rule: ordinary effectful
imports are not allowed inside a transaction unless explicitly classified. A
future design can distinguish:

- pure and repeatable effects;
- resources enrolled in the same transaction;
- effects deferred until after commit;
- compensatable effects;
- irrevocable effects that are rejected or force an explicit boundary.

Host effects are important to a complete WebAssembly design, but they need not
block the first object-identity and persistence model.

## Ordinary WasmGC References

Ordinary Wasmtime GC objects, transaction-local objects, and persistent
objects have different liveness mechanisms. A persistent object must never
hold a reference to an ordinary WasmGC object: such a reference cannot survive
process restart. The inverse direction needs a separate policy as well. If an
ordinary WasmGC object is the only holder of a transactional reference, a
transactional collector that does not scan the ordinary heap could reclaim a
live object incorrectly.

### Implemented Boundary Audit (2026-10-03)

The initial safety restriction is now enforced. This is a Wasmtime prototype
limitation, not a change to the transactional WebAssembly proposal: the proposal
permits reference storage that this implementation does not yet safely support.

The audit reproduced two concrete failures. A transaction returned an ordinary
GC struct containing a freshly allocated native `tref`; reading the field in a
later transaction failed with `unknown transaction object ref handle`. Native
references are deliberately excluded from ordinary GC pointer tracing, and
retained-result handling did not discover the handle embedded in that struct.
Separately, the host `StructRef::new` API could accept a transactional field type
and panic while initializing it. Neither case should be silently accepted.

| Boundary | Initial implementation contract |
| --- | --- |
| Ordinary WasmGC struct/array field containing a raw `tref` | Module compilation rejects the type, including null-only, unused, mutable, immutable, and recursive declarations. |
| Host ordinary GC allocation with a transactional field/element type | Returns an error before allocation, including empty arrays; unsupported field access returns an error rather than treating a native handle as a GC pointer. |
| Native transactional struct/array containing an ordinary GC object reference | Field operations reject the unsupported declared reference type, including array bulk copy. Type declarations alone remain accepted. Capture the referenced type as well. |
| Native aggregate containing native `tref` fields/elements | Supported; aliases remain shared through commit, abort, subsequent transactions, and checked reopen. |
| Concrete ordinary `i31`/null-only fields and scalar fields in native aggregates | Remain supported; a general `anyref` declaration is not accepted merely because a particular value happens to be null or an `i31`. |
| Native reference retained in a result, local, or opaque host holder | May be used in later transactions in the same Store, with fresh permission acquisition. Retention does not itself publish a durable root. |
| Ordinary external/function reference published durably | Existing durable-identity registration rules still apply; an arbitrary host object is not made persistent by wrapping it. |

The Kotlin rewriter checks the boundary after type remapping. If capturing
`Account` would leave an uncaptured ordinary `Holder` with native reference
fields, rewriting fails with an instruction to capture the containing type too.
An explicitly approved copyable holder, or the fixture's `allModuleGcTypes`
profile, lowers the holder itself to a native transactional aggregate. Thus
source code can retain aliases without creating an untracked mixed-heap edge:

```kotlin
class RetainedAliases(val first: Account, val second: Account)

val retained = transaction { RetainedAliases(bank.alice, bank.alice) }
transaction {
    check(retained.first === bank.alice)
    check(retained.second === bank.alice)
}
```

This example requires the holder to be captured by the lowering profile. It is
not a general conversion of arbitrary ordinary GC objects into persistent ones.
The older ordinary-GC snapshot-promotion test remains a separate path; it does
not establish live checked-reopen support for ordinary-reference roots or
identity equality between an original GC object and its serialized snapshot.

`tests/transaction_reference_boundaries.rs` exercises rejection paths and the
supported native graph through public Wasmtime APIs. With both copying and
deferred-reference-counting collectors, explicit `Store.gc(None)` calls leave
supported aliases intact. Tests also check abort rollback, one durable root
despite multiple aliases, fresh permission requirements, Store ownership, and
checked reopening. An opaque host holder without a `tglobal` root produces no
recovered root. The actual Kotlin reopen fixture retains two aliases, verifies
them in another transaction, aborts a mutation, and runs again after reopening.

This coverage is not certification of a future persistent tracing collector,
exception payloads, asynchronous execution, arbitrary host effects, or physical
power-loss behavior. Supporting raw ordinary-GC/native edges later requires a
coordinated lifetime and rollback design, not merely adding a GC pointer barrier.

## Kotlin-Generated Tables and Dispatch (2026-10-03)

**Decision: defer persistent-table support.** The current executable Kotlin
fixtures do not require recoverable table mutation. This conclusion is scoped
to the tested Kotlin 2.4.0 Wasm/WASI development builds, not every Kotlin program
or future compiler version.

The table inspection covered freshly built `bank`, `initialization-test`, and
`reopen-test` modules, both before and after transactional lowering. All six
artifacts have:

- zero defined or imported ordinary tables and transactional tables;
- zero table reads, writes, initialization, copying, filling, growth, size queries,
  or indirect calls through table indices;
- zero active or passive element segments and zero element-drop operations;
- three declarative function-reference segments, which do not allocate or
  initialize table entries.

Dispatch uses typed function references rather than table slots:

| Fixture | Input `call_ref` operations | Lowered `tcall_ref` operations | Input/lowered tables |
| --- | --- | --- | --- |
| Bank | 569 | 567 | 0 / 0 |
| Initialization | 569 | 567 | 0 / 0 |
| Reopen with interface dispatch | 570 | 568 | 0 / 0 |

Counts include tail-call variants. Marker lowering removes helper bodies, so
operation counts need not stay identical. The three ordinary `elem declare`
segments become transactional declarative segments in these lowered fixtures;
they are function-reference declarations, not a durable dispatch table.

The repeatable inspector now reports separate `ordinary_tables` and
`transactional_tables` objects, including imports, element-segment kinds, each
table-operation count, and indirect calls. It also reports ordinary and
transactional typed-reference calls. For example:

```sh
cargo run --offline -p wasmtime-transaction-tools --bin twasm-kotlin -- inspect \
  --metadata examples/transaction-kotlin/reopen-test/build/txnGlobals/twasm.kotlin.json \
  --wasm examples/transaction-kotlin/reopen-test/build/compileSync/wasmWasi/main/developmentExecutable/kotlin/transaction-kotlin-reopen-test.wasm
```

`kotlin_generated_modules_do_not_require_recoverable_tables` is an intentional
regression tripwire: it inspects all three input and lowered artifacts, allows
declarative segments, and rejects any newly introduced table state or segment
mutation. It does not infer whether a future table is semantically persistent;
a changed compiler/workload should trigger another audit rather than automatic
lowering of every table to `ttable`.

The reopen fixture now makes `Account` implement `BalanceView` and calls
`currentBalance()` through an interface helper inside a transaction. The live
test executes this dispatch after explicit GC in three fresh-Engine/Store
phases: initial commit, reopen with a further committed transfer, and a second
reopen. Balances and aliases remain valid. Thus the tested requirement is
recovered object metadata and module-defined function-reference rebinding,
which the existing checked-module path supplies, not durable table slots.

Checked create/open now reject both defined and imported `ttable` declarations
before manifest creation or recovery. Tests verify that rejection creates no
files, leaves an existing log/manifest unchanged, and still allows the supported
bank graph to reopen afterward. This is an explicit checked-storage prototype
restriction; volatile and unchecked transactional-table paths are unchanged.
An ordinary table is not made persistent merely because the module has a
checked manifest.

If a future workload actually requires persistent mutable table state, the
design must cover stable module/table slot identity, recoverable size and
elements, durable function/object/external identities, segment-drop state,
transactional rollback and MVCC visibility, and recovery before startup can
overwrite committed slots. That implementation is not needed for the current
Kotlin fixtures and is not claimed by this milestone.

## Example Execution

Suppose persistent root `bank` initially names a persistent `Bank` object. A
request starts a transaction, loads the root, allocates a new persistent-capable
`AuditEntry`, updates both accounts, attaches the entry to the bank, and
commits.

Before commit:

- existing account and bank updates are staged and not externally visible;
- the audit entry is transaction-local;
- the committed root still names the old committed graph;
- another transaction must not observe the staged balances or entry.

During commit:

- the runtime validates reads and writes;
- reachability from the staged bank graph finds the audit entry;
- the audit entry is promoted exactly once;
- all references to it are translated consistently;
- account, bank, audit-entry, and root records are published before one durable
  commit marker.

After successful commit:

- subsequent transactions observe both balance changes and the audit entry;
- aliases inside the graph remain aliases;
- a crash followed by recovery produces the same committed graph;
- temporary objects not reachable from `bank` do not become durable.

If the transaction aborts or crashes before the commit marker, none of these
changes is recovered.

## Relationship Between Wasmtime and Wizard

The following concepts should transfer to Wizard:

- transaction boundaries and failure behavior;
- transactional operation families and granule identities;
- persistent-root semantics;
- object promotion and logical-identity requirements;
- the durable commit point and recovery rules;
- model-derived litmus tests and expected histories.

The following details should not be assumed to transfer directly:

- Rust type and trait structure;
- Wasmtime `VMGcRef` representation;
- Wasmtime object-table containers and locking choices;
- Cranelift-specific lowering;
- durable-log classes or memory-mapping helpers chosen for the prototype.

Wizard can integrate transaction read/write barriers more directly into its
interpreter and compiler. It can also use monitors to measure operation counts
and barrier costs. Porting should therefore begin from semantic operations and
tests, followed by an engine-native implementation.

## Proposed Comparison

Wasmtime can implement both copy promotion and identity-preserving publication
under the same logical semantics. The comparison should answer:

1. What is the commit-time cost as object survival rises from low to high?
2. How much durable write amplification does each strategy produce?
3. What steady-state lookup or indirection cost is paid for stable identities?
4. How do graph depth, cycles, sharing, and object size affect promotion?
5. How much garbage is produced by direct persistent allocation when most new
   objects die?
6. Do backend latency and concurrency control change the crossover point?
7. Can both strategies pass exactly the same identity, crash, recovery, and
   reachability tests?

This comparison is meaningful only after the shared semantics are fixed. Its
research output should be a set of explanatory design rules, not only a table
of throughput values.

## Proposed Initial Scope

The first semantic and experimental milestone should include:

- one transactional persistent global used as an object root;
- persistent WasmGC structs and arrays;
- primitive fields and persistent object references;
- allocation, read, write, root update, commit, abort, trap, crash, and
  recovery;
- aliases, cycles, and reference equality;
- two concurrent transactions;
- one volatile backend and one durable file-backed backend;
- one simple concurrency-control policy before generalizing to all policies.

Initially defer:

- persistent linear memory;
- persistent tables and function dispatch state;
- a distinct transactional-but-nondurable root category or `pglobal`;
- nested transactions;
- asynchronous execution and cancellation;
- arbitrary host effects;
- persistent external references;
- cross-module schema evolution;
- optimization for every concurrency-control policy.

This scope is large enough to expose the semantic issues while remaining small
enough for an executable reference model and exhaustive bounded schedules.

## Immediate Work Items

These seven entries record the scoped milestones already implemented, not
proof that every feature mentioned in a meeting is complete. The active next
work is the correctness-first continuation in
`docs/shisoft/2026-10-04-meeting-correctness-coverage.md`.

1. Completed: initialized `@TxnPersistent` declarations lower to `tglobal` roots;
   explicit `root<T>` source syntax has been replaced, without backward compatibility.
2. Covered in the current tests: nested, cyclic, shared, unreachable, removed,
   aborted, and recovered object graphs. Physical crash certification remains separate.
3. Covered in the permission/identity audit: `ref.eq`, local aliases, escaping
   references, and transaction results. Live reopen now adds durable alias/cycle checks.
4. Completed for the single-module scope: exact rewritten-module manifest check
   before recovery, stable type rebinding, and live root installation.
5. Completed for the single-module scope: fresh/reopen Kotlin bank startup and
   further transactions after reopening are executable tests.
6. Completed for the initial safety contract: ordinary GC/native mixed edges
   fail closed; host allocation, Kotlin capture, alias/abort/GC/reopen boundaries
   have executable regression tests. General mixed-heap tracing remains deferred.
7. Completed for the current Kotlin 2.4.0 fixtures: input and lowered modules
   use typed-reference dispatch with no tables. Inspection tripwires and
   recovered interface-dispatch tests are in place; persistent tables remain deferred.

## Questions Still Open

1. Which file-log flushes and transaction entry/exit work dominate the first
   release baseline, and which optimizations preserve durable commit ordering,
   reference permissions, and identity?
2. How should schema migration and multi-module root binding extend the current
   exact-module contract without invalidating object identity?
3. Which future Kotlin compiler changes or workloads would require mutable
   tables or element-segment state to be recoverable?
4. When should separate schema compatibility replace the current exact-byte
   module comparison and module-index-based durable type IDs?

The immediate goal is to make this first-cut contract executable in Wasmtime
and testable independently of its Rust data structures. Wizard can then adopt
the same root, promotion, identity, and recovery semantics without inheriting
Wasmtime-specific implementation choices.
