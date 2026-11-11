# GO: reuse the full inventory within retirement preparation

**GO for the two-line substitution below inside the existing synchronous
`prepare_control_retirement`.** It removes the second complete physical
inventory scan for each region. Keep the full initial semantic selection and
the later per-poll `read_selected` unchanged. No new cross-call cache or native
mutation restriction is required for this lexical, write-free interval.

Replace the existing independent scan and its validation at
`transaction/persist/control_retirement.rs:157`:

```rust
let inventory = selected.inventory(scope)?;
selected.validate_inventory(view, inventory)?;
```

The remaining `for (&stream, physical) in &inventory.streams` loop works with
this borrowed inventory unchanged. `selected` remains an owned
`Arc<ValidatedControlBundle>` in the cursor after its temporary borrow ends.
This is a proposed adapter, not an applied or compiled runtime edit.

The source proof is specific:

1. `read_selected` performs a **complete** `PhysicalInventory::scan` for every
   mapped region (`semantic.rs:389`), checks scope against the contract, then
   stores those exact inventories in the bundle. The earlier log-only attempt
   bootstrap is separate and is not the inventory returned by `inventory`.
2. The stored inventory is not mutated by subsequent semantic validation,
   moving validation, uncovered-dependency traversal or candidate preparation.
   The accessor (`semantic.rs:563`) returns an immutable reference by exact
   `ControlScope`. It rejects an absent scope.
3. Between that scan and the proposed reuse, `ProtectedUncoveredLps::read`
   allocates only local RAM indexes and reads inventory/log metadata. Resident
   enumeration (`region_runtime.rs:1281`) locks the directory and clones an
   entry. `describe_gc_resident_object_extent` resolves physical identity and
   calls the read-only `describe_extent_in_region`; the shared-storage lock
   wrapper performs identity checking, not storage refresh. The range-identity
   checks and copy/move replacement enumeration are also reads.
4. The same `GcPageReader`, primary `&mut TxDurableLog` call and owned preparation
   exclusion span this entire synchronous interval. There is no user callback,
   poll boundary, allocation/retirement backend operation or control publication
   between the initial scan and reuse. Alias writes and user mutation remain
   excluded. The generic-primary capability issue across calls therefore does
   not create an intervening write in this specific function body.
5. On the unchanged image, a second invocation of the same full inventory
   builder would return the same complete scope/stream descriptors. The fresh
   candidate metadata reads, contract predicates and protection set are
   unchanged, so they produce the same ordered candidate vector.

Keep all existing checks: initial `read_selected`, complete selected carrier
and seal protection, `ProtectedUncoveredLps`, selected copy/move replacements,
resident/host sources and their physical identity, scope construction from the
current view, `validate_inventory`, candidate block/header reads, generation
and floor checks, logs-before-data ordering, and final `preparation.validate`.
Keep every later retirement poll and pending-token behavior unchanged.

`validate_inventory(view, inventory)` compares the supplied index against the
selected index. With this substitution those index comparisons are reflexive;
its fresh storage-incarnation and `validate_log_snapshot` checks still run.
It does **not** freshly enumerate data extents or discover newly added streams.
The absence of writes in this exact synchronous interval is the reason the
omitted full scan is redundant. Reusing this inventory after any write, after
returning to the caller, or after actual retirement is outside this GO. Adding
a future mutating helper here invalidates the argument.

Failures from asynchronous hardware corruption or a new transient read failure
on an otherwise redundant second scan need not be identical. No exact error
message, I/O-failure-detection timing, O(1) preparation, bounded RAM, or measured
performance claim is made. The existing preparation already depends on stable
mapped views. Custom backends with mutating read/identity operations would need
separate analysis; the inspected native file/DAX and region-routing paths read.

## Finite model

[PreparationInventory.tla](PreparationInventory.tla) models an initial complete
scan, two read-only probe phases, then legacy rescan versus reused inventory.
It exhaustively enumerates two and three metadata slots, Free/Retired/Log/Data/
Bad classes, both scope identities and all protected subsets. `Equivalent`
checks acceptance and candidate-log/body equality. Filtering represents the
same deterministic downstream logic on both sides; it is not a reimplementation
of native coverage floors, CRCs or whole-extent validation.

Seven final cases pass their expected outcomes:

- Two safe cases: 784 and 7,072 distinct states, respectively; queues drained.
- Three fault counterexamples: an intervening data allocation/corruption in a
  previously inactive slot; bypassing the scope lookup; substituting a log-only
  index for the complete physical inventory. The write fault leaves retained
  logs unchanged, so real retained log revalidation would not discover it.
- Two witnesses: successful reuse with both unprotected log and body candidates,
  and rejection by the mandatory initial scan.

The full [56-case final report](evidence-final/report.json) includes these seven
cases and the 49 retirement-authority cases. Astra independently reviewed the
source chain and this model. This narrower GO avoids the unproven cross-poll
primary-write restriction; it does not establish that broader optimization.
