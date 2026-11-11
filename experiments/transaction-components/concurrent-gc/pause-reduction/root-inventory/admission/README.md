# Fail-closed mapped-root normalization under GC admission

GO for this narrow native refinement. TLC: 14/14 matched (3 safe, 5 faults,
6 witnesses). Source audit found no ordinary native-GC root contamination in
supported transactional inventories. No runtime edit, Cargo run or commit by
this lane. Parent qualification of success-only memoization is separate.

## Native producer/consumer contract

In state.rs::durable_persistent_gc_with_collector, select the existing admission
mode before normalization; move the whole collector_handles/success-set loop
into with_persistent_gc_admission's operation closure, immediately after the
existing close_retained_gc_admission call. The helper has already acquired the
real shared GC permit and MVCC barrier where applicable. Keep local-quiescence
checks, admission-mode eligibility, rebase ordering and root freshness unchanged.

Under transaction-address-offset, classify with the existing full-width
DirectRef codec. An Ok(DirectRef::Persistent(reference)) MUST require the actual
shared runtime and permit, construct durable_log.direct_address_space(runtime),
and resolve(reference, DirectSourceAdmission::Gc(permit)) to obtain identity.
Propagate every missing-runtime/permit, storage setup, lease, physical metadata,
framing, generation and extent failure with ?. Never call the best-effort known
helper or otherwise turn a persistent failure into None. Context may improve
diagnostics but must not weaken the error.

For all other decoded/nonpersistent inputs retain the existing known-helper
filter; null, i31, extern, malformed nonpersistent and unknown volatile words
remain omitted. Do not make a global decode? introduce new failures for those
inputs. Table-address ABI stays on the existing known-helper route. The normal
canonical object-handle conversion remains fallible and errors propagate.

Keep the call-local BTreeSet<TransactionRefBits>, original input order, and
insert only after successful lookup AND canonical conversion. It stores no
source lease or permission and survives no call. Do not touch actual root cells,
registry entries, repair logic, slot multiplicity or codec representation.

All normalization must complete before taking/advancing the paged cycle,
starting a new capture, Handoff, install or reclamation. For an already pending
OpenTrace cycle, close_retained_gc_admission latches retained admission closed
before a root error. On a fresh cycle with pending=false, this helper creates no
pending state: a pre-capture error leaves user admission open after permit drop.
The earlier handoff overstated this guarantee. The corrected native regression
now checks fresh admission preserved and separately checks a pending-cycle error
leaves admission closed. No synchronization change is required. The separate
latch/ proof checks this distinction in seven cases without altering the original
fourteen-case evidence. Existing RAII releases ephemeral GC/MVCC permits.
A later invocation must collect fresh required roots;
no failed partial vector or success set survives. MVCC full rebase and existing
undo cleanup may already have happened in the helper; the claim is no collector
advancement, not zero process-local maintenance on failure.

## Source-derived admissibility

* store/gc.rs obtains this vector only from the transactional host root set,
  transactional globals/tables, and marked passive segments. It first checks
  quiescent guest execution and exclusive Store ownership.
* externals/global.rs::transaction_root_handle and table.rs::transaction_root_handles
  require transactional references with heap top Any. PassiveElementSegment's
  needs_transaction_rooting uses the same type test; instance.rs consumes only
  segments with that flag.
* gc/enabled/rooting.rs maintains separate transactional registrations rather
  than enumerating ordinary VMGcRef roots. Raw-buffer registration explicitly
  requires initialized transactional-any slots; func.rs::set_types selects only
  the corresponding typed entries, including parameter/result mask changes.
  Ordinary native-GC slots with a coincidental low tag 2 do not enter this vector.
  The unsafe registration contract is an actual obligation, not runtime codec
  recognition of arbitrary untyped memory. Host transactional object cells come
  from the transaction-reference path; extern cells use explicit Extern coding.
* DirectRef::decode classifies low tag 2 before high tags, preserving persistent
  generations that occupy both high tag bits. Do not classify high tags first
  or truncate to u32. The codec cannot distinguish an untyped native word with
  low tag 2; correctness depends on the typed producer guarantees above.
* region_runtime.rs::acquire_direct_source_lease_for_gc validates permit/runtime
  identity, gc_active, one attached Store and zero active users. It explicitly
  permits reads while retained graph protection exists. This supported native
  API handles closed-ready F, where user admission is deliberately unavailable.
* persist/direct_address.rs validates backing/incarnation and pins/revalidates
  generation/framing/extent through the ordinary Gc admission route. Do not add
  a new authority or reinterpret an object-table identity cache as physical proof.
* Moving normalization after full rebase is admissible: the existing helper
  validates current payloads (already allowing directory refresh), then clears
  MVCC histories; it does not rewrite root words or move physical sources.
  Canonicalization can refresh a slot and allocate an internal handle as before.

Assumptions remain sole-Store alternating host calls, no live guest execution,
normal runtime/storage ownership and source-generation protection. This change
adds no simultaneous Store execution, moving-offset support or new collector.
The old .ok() omission of persistent resolution errors is no longer acceptable
for this path; best-effort volatile/table filtering is deliberately unchanged.

## Checked abstraction and limits

The model nondeterministically selects frozen input sequences up to length three,
with two persistent identities, distinct raw aliases, volatile/unknown values,
null/scalar/extern, and a foreign native-GC collision representative. Typed
inventory removes the foreign value; a negative case removes that producer guard.
Persistent resolution and canonicalization are separate fallible actions.
Persistent errors abort; no collector advancement follows any such error.
Successful canonicalization alone populates the exact-key memo set.

Safe cases cover open/closed offset admission and unchanged table filtering.
Faults detect swallowing persistent errors, normalization before real admission,
using user admission at closed F, foreign native roots entering classification,
and memo insertion before canonicalization. Witnesses reach valid closed-F
completion, persistent-error abort, duplicate skipping, nonobject omission,
distinct raw keys/roots, and canonicalization-error abort.

The model assumes GC/MVCC permit acquisition and physical identity/source proof;
actual enforcement was checked against source. Permit RAII, native I/O details,
MVCC rebase internals, error recovery/liveness and exact machine bit arithmetic
are not modeled. ForeignInventory is a typed-producer obligation, not a claim
that bits alone distinguish native GC from transaction refs. No latency or
identical I/O error-trace equivalence is claimed. This addresses only supplied
persistent root handles, not completeness of every other root source.

Suggested native qualification: an offset host-only persistent root at closed
Handoff remains covered; a stale/corrupt or faulting persistent source makes GC
return Err before advancement (an existing pending cycle stays closed); null/scalar/extern
and unknown volatile inputs keep prior behavior; same-low32 distinct full words
remain independent; both collectors and table/offset plus MVCC remain qualified.
The parent owns these runtime tests and post-change benchmarks.

Frozen inputs, tooling/JAR identity, exact commands and compressed full logs are
in evidence. Reproduce with:

    python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output

No previous frozen114 evidence, dedup proof, qualification logs or benchmark
traces were changed. Source receipt and Astra findings accompany this proof.

Astra additionally notes that SuccessCache checks rooted identity rather than
per-raw canonical-success provenance; the safe Normalize action enforces the
insertion ordering directly. The table case preserves existing optional lookup
semantics and does not establish stronger table-root completeness. Abort is
terminal only for this modeled invocation; native latching, RAII and later retry
behavior still require source/integration review.
