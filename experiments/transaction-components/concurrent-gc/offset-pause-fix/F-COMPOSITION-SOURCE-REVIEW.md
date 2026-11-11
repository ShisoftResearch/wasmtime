# F preparation: source review checkpoint

2026-11-11. **GO for native qualification**, conditional on the source and
integration requirements below. This is not a native test pass, a measured
latency result, or a claim that selected-C preparation is fully sliced. No native
code, Cargo commands, remote commands or commits were made by this review lane.
The companion JSON records the reviewed source hashes.

## Model and audit authority

The generic tie correction remains the separately authorized semantic change in
`generic-ties/GO.md`. Its actual TLC evidence has 13/13 expected outcomes: four
safe cases, five intentional faults and four witnesses. The exhaustive run
covers 1,332 assignments and all six input orders, with 29,304 distinct states.
All five artifacts hashed by `generic-ties/go.json` were rechecked unchanged.
GO was sent directly to Popper before implementation and reconfirmed afterward.

`F-VALIDATION-GATES.md` and its stream-eligibility addendum remain the exact old
source prerequisites. This checkpoint documents their composition in the new
helpers; it does not replace the earlier audit or relax its rejection gates.

## Reviewed composition

- `RetainedSnapshotCursor` completes selected authority and physical inventories,
  joins all object versions and certificate chains, admits every relevant
  publication, then completes nonobject, undo and PGC validation before encoding
  and exposing the result. `finish` rejects incomplete or poisoned preparation.
- `RetainedStreamCursor` preserves the no-C replay skip list, including replay
  of GC_COPY and `0x1fff_fffe`. Only application streams mint typed ordinary
  object origins. All replayed publications feed the generic gate; application
  cuts remain application-only. Last-entry role determines application counts.
- Opaque GC validation checks the existing wrapper/header, complete CRC and
  chunk framing, discarding body ranges. It accepts empty and multi-entry
  application GC payloads. It does not parse DGC payload semantics or apply
  relocation singleton rules to application GC. Identity duplicates are checked
  within streams and across the cohort.
- Relocation records retain singleton final-LP, full GCRL2 CRC/framing,
  serial/epoch order, scope and chain validation. `step_join` preserves the
  all-version candidates until publication binding finishes.
- Nonobjects preserve regional all-version generic checks independently of the
  stricter app-only typed root/size join. The new global generic gate considers
  only regional latest candidates and compares checked rebased addresses by
  `(raw logical ID, version)` before any latest reduction. Selected ordinary
  root/size payloads and offset-target prefixes are validated; opaque carried
  facts require the same complete selected bundle. No-C generic fallback checks
  every present eligible header and rejects missing regional newest values.
- Undo admission computes cohort-wide committed floors before pending selection.
  Its own raw scan finds abandoned entries. Required pending records must exist;
  retained committed records validate role/identity/kind/tail, while legitimately
  retired/reused committed bodies remain permitted. This copies no undo payload
  and does not replace final-C rollback reconciliation.
- PGC validation preserves no-C physical-block ordering, selected replay plans,
  singleton/supersession checks, regional latest root CRC/identity/GCM1 checks and
  cross-region reduction. Required moving trace anchors remain a prerequisite
  established by the complete selected bundle's `direct_move` validation.
  The suffix gate cannot substitute for that selected-authority check.

## Raw generic metadata composition argument

The new nonobject gate returns validation only. For every no-C typed object
publication, the outer coordinator first calls `replay_candidate(region, entry)`
at the completed all-version `JoinReady` state. That requires the exact regional
application ordinary entry, including for reserved-stream replays. An orphan
reserved entry therefore cannot manufacture an origin.

Under this prerequisite and the completed global origin/chain join, raw equality
is sufficient for the validation-only generic gate. Distinct raw origins already
conflict with the old retained-original-origin comparison; equal raw entries
have the same deterministic validated redirect. Cross-region typed equal-version
origins already conflict in the canonical join. Nonobject domains do not redirect.
Actual object locations come exclusively from canonical object candidates.

This argument does **not** authorize returning raw generic winners as hydrated
object locations, skipping the exact replay binding, or reducing versions before
the complete typed join. Selected-C generic replay already used raw winners.

## Found defect and correction

The original snapshot Selection loop could consume its byte budget while work
remained, reenter Selection, and fail its positive-byte check. This poisoned valid
`bytes=1, work=128` calls. Boyle changed the inner exhausted-byte path to yield;
the explicit API-entry zero-byte rule remains separate. Source review confirmed
the correction in snapshot hash `8bc1534d1fb5047b916f133d1e02d42fa3ae199abd64dfe905c3ca8597f22577`.
The new test exercises three successive one-byte calls; the full genesis/cohort
differential budget matrix also includes this asymmetric budget. Tests were
read, not executed by this lane.

## Fresh layout inputs

`RetainedLayoutInputsCursor` avoids the old recovered-graph constructor. It reads
the existing 48-byte regional header, 32-byte descriptor, four-byte payload length
and declared payload with byte accounting, then decodes one capped layout record
per work unit into a fresh regional registry. It preserves magic/incarnation,
block geometry, exact descriptor-table shape, shared descriptor validation,
declared payload capacity, existing record codec and registry conflict checks.
The previous loader ignored unused payload capacity and had no layout-body CRC;
reading only declared bytes removes no such validation.

One record is limited by the existing 64-KiB/4096-field schema. Each completed
registry moves into its input; no global cached registry substitutes for fresh
regional proof. The previous region's payload allocation is at most the fixed
512-KiB metadata block. This is a schema-bound operation, not a claim that one
work unit has constant wall-clock cost.

## Qualification limits and remaining integration obligations

The outer owner must keep the source pinned and check the full preparation stamp
before every slice and handoff, including selected-bundle reuse and layout inputs.
The two-retry closed fallback must use the same cooperative cursor. A source
change invalidates private observations; no partial bundle or raw replay cut can
grant authority. Final-C reconciliation and durable authority remain unchanged.

Successful map draining and result-owner transfer are explicit. Allocator costs,
tree-node operations, vector growth and error/cancellation destruction are not
hard real-time bounds. Complete selected-C construction, including moving/rebind
validation, is a separate dependency still being implemented. Shared physical
and raw transaction cursor internals retain their own qualification obligations.

Native differential, corruption, offset/table, MVCC, budget-one and recovery tests
must run before claiming runtime completion. The old recovery oracle applies
except for the explicitly approved generic tie strengthening. Benchmark both
individual GC calls and aggregate closed-host windows; slicing alone does not
prove the former 2.4-second aggregate window has been eliminated.
