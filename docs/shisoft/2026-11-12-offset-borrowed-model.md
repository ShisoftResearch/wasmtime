# Borrowed offset reads and atomic chain publication

Base: `f9eb82b768d4b36d18ffcb7e01e884abe8a94c2a`. This workstream owns only
`tests/transaction_gc_tla/offset_borrowed_view/` and this design/model record.
No production gate is implied by models that have not completed their checks.

## Paper scope and chosen transfer

Alaska, *Getting a Handle on Unmanaged Memory*, DOI
[10.1145/3620666.3651326](https://users.cs.northwestern.edu/~simonec/files/Research/papers/MODERN_AR_2024.pdf),
is the primary source considered here. Its compiler hoists translations,
tracks interval-local pins in stack-map-visible sets, and coordinates movement
at safepoints. Its flat handle-table indirection is not adopted. The transfer is
amortizing reference/lifetime work over a bounded interval; the paper proves
neither this runtime's persistence/MVCC semantics nor a CAS version chain.
Immobility, transaction permission and version selection remain distinct facts.

## Minimal borrowed payload API

Keep the segment's owned guard and cold construction. Add a private
`DirectBorrowedView` owning selected immutable facts and an optional mapping pin
only when cold selection proves a terminal committed body. On a warm hit borrow
the view, actual guard and collective binding; do not clone Arcs, reconstruct an
Arc session, export/copy facts, allocate a field buffer or lock the cache.

Access the cache via exclusive `&mut State` and `Mutex::get_mut`. Detach only its
segment/receiver storage; retain enabled/suppressed flags, nonce, transaction
identity and workspace revision in the owner. A closure receives `&mut State`
and `&mut Cache` without a cache lock. Restore only if the authoritative owner
context still matches and mode remains enabled. Error/trap discards facts;
panic drops the local guard/cache and leaves the owner empty until boundary
cleanup. Never restore detached counters over a newer owner revision. Existing
`&self` helpers remain cold; mutable cast/equality paths may use the cache.

The payload mapping capability must be distinct from the writer's remappable
mapping. A separately cached MAP_SHARED mapping generation remains alive while
its segment/view owns the cold-acquired pin; replacing the cache cannot unmap
an old pinned generation. It exposes only certified committed immutable payload
ranges through an internal, non-reentrant decoder. It exposes no whole-map slice,
headers, forward cells or mutable decisions. The decoder returns owned values,
not a mapped borrow/pointer. Field alignment is bytewise/unaligned decoding,
never an assumed aligned Rust reference. User admission additionally protects
the backing from retirement/reuse/truncation; an mmap Arc alone does not.

Retain strict fallback for unsupported backends, pending sources, missing/newly
touched range proofs, bulk reads and bounded-walk exhaustion. Existing cold
source authentication, four-block facts, object bounds, pre/post CC validation,
local-write shadowing, E identity and recovery contracts remain required.
The existing getter's ABI Vec allocation must also be removed/reused before
claiming no per-field allocation; eliminating its source buffer alone does not
eliminate result marshalling.

## Admission and CC mutex replacement

The source-admission mirror is process-local and atomic, not durable authority.
All recovery/pending/retained-phase gates must publish closure before their
canonical closing mutation under the GC mutex, and reopening only after repair
and existing quiescence. A fresh Acquire load on each operation replaces the
hot GC-state lock; an operation sampled before closure may finish, matching the
existing entry check. Poison must fail closed through `is_poisoned()` or an
equivalent latch-on-unwind protocol. Clean-intent entry remains once per segment.

**A Drop-only mirror is not covered by this contract.** Publishing at unlock
instead could be modeled as a different linearization point only after auditing
that no closure-dependent effect escapes earlier. The current negative control
intentionally catches late closure publication.

For single-version reads use a conservative global authority epoch around every
central authority guard. Publish odd before exposing a guard that can access
authority, and its precomputed next even value on release. Cold POST validation
checks the actual semantic version and policy read authority under one guard;
it returns that guard's future even epoch. Never load a newer epoch after unlock
and attach it to an older selected body. Warm use checks nonzero matching even
epoch before and after decode. A changed/odd epoch takes cold validation; a
semantically unchanged body may then receive a new properly validated witness.
Overflow disables warm witnesses with sticky zero, never wraps into an old tag.

Every ownership, version, abort and recovery mutation must use the stamped
authority path. Writer ownership must persist through terminal publication, or
the pending-to-terminal decision itself must invalidate the epoch. Otherwise a
pending old selection can become stale without changing its witness. This is a
native audit obligation as well as a modeled negative control. MVCC pure
persistent reads may use fixed-snapshot selection without current-directory
version polling only under the existing serialized publication/snapshot-floor
contract, unchanged local workspace and actual read permission.

## Atomic direct-chain addition (user steering)

Preserve the direct-reference chain and immutable backward history. A new
`TXCHAIN2` auxiliary frame with payload length 56 occupies 80 bytes: 64 immutable
metadata bytes plus a 16-byte forwarding area. With unchanged 4-byte object
alignment, use `align_up(aux_base + 64, 8)` for the eight-byte cell. Reject old
magic/72-byte frames before any atomic reference or load. Header/allocator,
recovery, capture, copy and checksum helpers must agree on this exact extent.
Any builtin/native-layout ABI change also requires a distinct serialized fence.

Use Acquire cell loads and AcqRel-success/Acquire-failure CAS for append and
shortening. Keep the existing publication gate and certification protocol first;
this is not a claim of lock-free multi-object transaction publication. Two
writers can prepare against the same observed tail; the loser must chase again
and allocate/reprepare a fresh immutable predecessor frame. Never edit a
published node's immutable predecessor. Registration must authenticate only a
canonical append, not a same-ID sibling. The target's body and exact membership
must be initialized before the release publication can expose it.

Atomic word loads alone do not make a multi-node version walk an atomic
snapshot. Lifetime protection, backward history, fresh decisions and TM
validation still define the semantic read point. Shortening is a nonzero
expected-value CAS to an authenticated descendant; it never deletes history or
compresses a null tail cell. Forward cells remain rebuildable and need no
shortcut-specific persistence flush. LP/dependency ordering and recovery decide
commitment, and recovery ignores saved cell bytes.

Atomic cells require a **writable** allocation/mapping capability even for an
accessor exposing only loads; do not call AtomicU64::from_ptr blindly on the
read-only payload mapping. Keep the mapped cell allocation alive independently
of writer remaps and keep actual source lifetime protection through the entire
walk/CAS. No generation wrap may turn an old raw word into a new source.

All live cell writes must be atomic. Atomic CAS writers use shared backing
access exclusion; broad non-atomic scans/copies take exclusive exclusion or
obtain each live cell through atomic-aware copying. Lock-free atomic loads may
coexist with read-only broad scans only if non-atomic cell writes are impossible
under their live guard. Initialization is before publication; repair/byte writes
are quiescent. Raw-pointer accessors must not construct broad Rust references
that overlap concurrently modified atomic cells. This complete access audit is
a required native gate, not a consequence of alignment or a pinned address.

## Models and status

`Borrowed.tla` checks detached exclusive ownership, borrowed context stamps,
non-reentrant decode, no mapped escape and conditional restoration on error,
panic and invalidation. `Admission.tla` checks the three canonical source gates,
fresh sampling, poison, repair exclusion and safe completion of prior operations.
`PinnedPayload.tla` checks independent mapping lifetime, growth, committed-only
ranges, four-byte field alignment, reuse exclusion and immutable payloads.
`Authority.tla` checks the cold future-epoch witness, pre/post warm sampling,
unrelated invalidation, pending-decision ownership, fixed snapshots and overflow.
`AtomicChain.tla`, `AtomicAccess.tla` and `AtomicRecovery.tla` add the bounded
publication, byte-access exclusion and recovery obligations described below.

These are separate finite obligations. They do not prove a composed runtime,
all CC policies, compiler/Rust/OS memory semantics, physical PMEM traffic, or
an unbounded concurrent GC. Existing bounded segments, no-ref polls, host/wait
invalidation, and the absence of new poll GC service remain inherited duties.

## Partial implementation gate: borrowed domains

The completed initial receipt `evidence/borrowed-checks.json` records **57/57
expected outcomes**, with unchanged frozen inputs: 14 exhaustive safe checks,
26 exact negative controls and 17 reachability witnesses. This authorizes implementation
of the four checked domains under the contracts above, independently of the
still-pending atomic-chain gate. The safe state counts and individual exact
counterexamples are in the receipt and bound logs. The earlier failed smoke
receipt is historical and superseded; its pinned-model parser error was fixed.

GO: exclusive borrowed cache ownership; independently pinned committed-only
payload decoding; explicit close-before-mutation admission setters and fresh
sampling/poison rejection; and cold-under-lock future-even CC witnesses with
warm pre/post checks and sticky-zero overflow. No Drop-only closure, mutable
payload, unstamped authority mutation or ownership release before terminal
publication is approved. Native audits must establish the stated authority,
source/mapping, permission, decoder non-reentry and boundary assumptions. These
models do not establish Rust weak-memory correctness or eliminate those audits.

The exact original initial inputs, including the pre-extension runner, are in
`evidence/borrowed-inputs/`. Its individual bound logs remain in `evidence/`.
The initial category split was previously reported as 25 negatives/18 witnesses;
that classified `authority_bad_late_witness` by substring instead of its role.
The correct split is 26/17. All 57 expected outcomes are unchanged.

## Final atomic implementation gate

**GO to implement the specified atomic-chain protocol**, retaining the native
obligations below. `evidence/atomic-checks.json` binds **50/50 expected outcomes**:
11 exhaustive safe checks, 22 exact negative controls and 17 nonvacuity witnesses.
Safe distinct-state counts are:

| Scenario | Distinct states |
| --- | ---: |
| Publication, including separate failure stages | 129 |
| Combined reader/shorteners, old snapshot | 17,859 |
| Combined reader/shorteners, later snapshot | 18,317 |
| Reader, old snapshot | 1,011 |
| Reader, later snapshot | 1,049 |
| Shortening | 1,425 |
| Four-aligned auxiliary base | 132 |
| Eight-aligned auxiliary base | 132 |
| Old-format rejection | 84 |
| Readonly atomic-storage rejection | 84 |
| Recovery | 58 |

Every safe check finished with zero queued states. Every control/witness exited
12 for its configured invariant. No timeout or parser failure was counted as a
pass. This final atomic receipt has unchanged source/config/runner hashes;
all bound logs were independently hash checked. The four initially checked model
sources are unchanged. `evidence/gate-report.json` binds both component receipts:
**107 expected outcomes: 25 safe, 48 negative, 34 witnesses**. These are two
component runs, not a claim of one composed 107-case runtime model.

Receipt SHA-256 values:

- Initial 57: `91c0fb2efdcb63381a6482cf69b633b84e990d9946404274cafd0377b9ae931c`.
- Final atomic 50: `1afa96430f00136c1b0fac658d297f8aa059f20c662da999875c1611eec5cfc8`.
- Combined gate binding: `91db3304d7fa645062b55aeb77e30dc7a6c8746a5327825fe860dce76a1d000a`.

### Minimum native implementation contract

1. Keep the publication gate and exact current-member certificates. Preparation,
   canonical rank registration, expected-null CAS installation, LP and outcome
   publication are distinct stages. A stale prepared predecessor gets no new
   certificate; chase/reprepare a fresh immutable frame. Failure before
   registration discards the candidate. Failure after registration closes live
   admission and quarantines the topology until existing authenticated recovery;
   do not decrement issued ranks or continue with an unpublished rank gap.
2. Initialize the complete body/immutable metadata and install its exact
   certificate before release publication. Use Acquire forward loads and strong
   expected-value CAS with AcqRel success/Acquire failure. A CAS establishes only
   the link publication point. It does not remove the transaction publication
   gate or make the entire version traversal atomic. Idempotent retries must
   preserve the same exact certified member; they cannot issue a second rank.
3. Private atomic-cell accessors must obtain writable, eight-aligned native
   storage and actual physical-generation protection. A stable RW mapping alias
   may have a load-only public API; it is distinct from the RO immutable-payload
   view. Pin mappings cold/at segment entry and borrow on hot loads. A raw cell
   or `&AtomicU64` must not escape its mapping/protection interval. Retain strict
   host-escaping pins and never accept a reused generation under an old guard.
4. Use the exact TXCHAIN2/AUX80 layout above and reject old magic/length before
   atomic access. Audit all append, forwarding, capture, whole-record/chunk copy,
   normalization and recovery accesses. Every live cell write is atomic.
   Overlapping non-atomic byte scans need common backing-wide exclusion from CAS
   writers across all aliases, or an atomic-aware copy. Shared-writer/exclusive-
   broad-reader exclusion is acceptable. Non-atomic initialization/repair is only
   unpublished or quiescent. Existing broad readers retain their own source/GC
   authority; the access model is not a replacement for that lifetime protocol.
5. Shorten only an observed nonzero cell using expected-value CAS to a proven
   current descendant. Preserve immutable backward history and E-only exclusion.
   Never shortcut a null tail or use ID/stamp equality as descendant evidence.
   A failed shortening CAS leaves the newer link intact.
6. Recovery ignores saved cells, validates the selected canonical topology and
   durable dependency/LP closure, rebuilds cells under existing quiescence, and
   opens admission afterward. Keep existing retained-E, normalization, roots,
   epoch replacement and generation rules. The small fixed recovery prefix is
   an added obligation, not a replacement for those earlier proofs.
7. Preserve snapshot and CC checks, read-own-writes, bounded segment invalidation,
   strict fallbacks and existing moving/nonmoving admission. Retain the current
   no-new-GC-service poll contract. All earlier pending/abort, source-intent,
   remap and publication assumptions still require the native seam audits.

Proposed internal seams are a protection-bound `load_forward()` and
`compare_exchange_forward(expected, replacement)` over a writable stable cell
capability; a gated `register_successor(validated_predecessor, candidate)`; and
fail-closed quarantine on post-registration installation error. They are design
interfaces, not claims that these named APIs exist in production. Decoder/cache
APIs may be implemented independently under the partial gate above.

The release/acquire visibility bit in the model states the intended publication
contract. These checks are not an instruction-level Rust/OS weak-memory proof,
proof of mmap alias semantics, a complete CC-policy theorem, or native regression
qualification. There is no new runtime implementation or speedup result in this
workstream. No PMEM durability, table parity, wait-free publication, or whole-chain
snapshot claim follows from passing these models.

