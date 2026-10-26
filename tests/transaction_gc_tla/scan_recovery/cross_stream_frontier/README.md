# Cross-stream captured frontier and flat proof carriers

This separate finite gate covers custom transactional/persistent GC. It changes
no runtime, native Wasmtime/WasmGC collector, accepted model, root runner, Cargo
input or storage format. There is no cache, radix, spill, legacy reader or
serialized ObjectId-to-location lookup index.

## Protocol and composition gap

Copy18 checks canonical copy eligibility and abstract retirement permissions;
graph21 assumes latest committed metadata remains available; prefix79 checks
one application stream and class discharge tokens. Their separate passing
results do not prove that removing the last v2 proof cannot expose an older v1
in another stream. This gate joins fixed semantic snapshots, cumulative cuts,
flat certificate carriers and exact suffix replay to exercise that gap. It is
not a product/refinement proof of those other modules or of Rust.

Two application streams A/B have closed positions 0, 2 and 4. Position 1 is
inside a mixed transaction. A/2 published object1/v1 and object17/v1. B/2
published object1/v2 together with keyed global G, keyed table T's **empty**
value and linear size/version 2. An old GC proof for v1 remains stored.
Control seal 1 carries cuts A/2, B/0; seal 2 carries A/2, B/2 and GC-proof cut 1.
The unchanged A cut must survive replacement even if A's physical LPs remain.
Old ordinary LPs **and** old GC proofs below the selected cuts are ineligible.
Absence of a cut defaults to zero in the reader; it is not a hidden reader
oracle proving that the writer captured all existing streams.

Each seal binds scope, serial, capture nonce, cuts, GC cut, scalar total,
per-class counts and a carrier digest. Carrier records are scanned flat:
`{serial, nonce, ordinal, class, payload}`. The old batch has 6 records (two
proofs, global, table, size, floors); the new batch has 5 (one proof and one of
each other class). Proof payloads represent intrinsic GCRL2 evidence with ID,
version, canonical original publication, kind, layout, content and destination.
Canonical certificate/predecessor validity is an immutable input assumption
from the copy protocol, not reconstructed from an ObjectId address table.
This module does not reprove every GCRL2 field/chain validation rule.

In particular, **all proof carriers here assume actual previously verified,
committed GCRL2 copy publications**. An ordinary, unrelocated runtime candidate
does not acquire a certificate merely by being included in a capture. Its
original committed LP must remain protected until an actual verified copy
publication supplies replacement authority. Repacking an existing certificate
preserves that evidence; minting a same-address locator record does not create
it. Runtime must not use this abstraction to introduce another list of current
IDs/locations, an object-keyed root, or a lookup/directory checkpoint. Only
essential committed publication/copy evidence and semantic nonobject records
belong in the flat compaction stream. The model assumes this eligibility
precondition; it does not prove a conversion of ordinary records into copies.

Seal discovery selects the highest committed serial **before** envelope,
carrier or body reads. It then validates that seal's envelope, enumerates only
its serial/nonce records, checks unique contiguous ordinals, total, class counts
and digest, and only then constructs candidates. Missing/corrupt latest data
cannot select an older readable control or proof. An abandoned serial-2 capture
uses nonce 20 with stale payloads; its retry uses nonce 21. Both may remain in
storage. A missing retry ordinal cannot be supplied by the abandoned capture.

`Digest` is an **ideal collision-free set abstraction** of ordinal/class/payload
tuples; contiguous unique ordinals give each tuple its ordered position. This
is not a CRC/hash implementation proof. Runtime integrity must bind the ordered
ordinal/class/payload sequence together with nonce, serial, scope and seal
metadata. Counts alone do not establish writer snapshot completeness.

After closure, replay includes precisely committed uncovered application/GC
metadata. An optional B/4 mixed transaction supplies v3, a root update and
size/version 3; an uncommitted variant supplies none of them. Highest version
metadata is reduced before any selected body read. A missing/generation-wrong
v3 is an error even with a readable v2. Root clearing yields an empty resident
table; older object17 candidates never make it live. This fixture has no object
edges; general graph closure is the separate graph21 obligation.

## Writer duties versus reader detection

Writer invariants know the captured A/B inventory and semantic snapshot. They
require all cumulative exact cuts, independent GC coverage, correct keyed
G/T/size payloads, recorded floors, resolved undo and durable complete carrier
dependencies before sealing. A self-consistent but semantically wrong carrier
or omitted stream can satisfy digest closure: recovery cannot independently
infer the omitted history. The model does not grant it such an oracle.

The floor tuple is recorded next-ObjectId 33, object1's recorded version floor,
stream-namespace floor 3 and application count. The latter two version/count
fields advance through 1/2/3 as the fixture commits. Frontier 33 remains above
the maximum live ID and is not recomputed from root tracing. It is assumed
recorded authority, **not** an unrecorded process-local burned reservation or
a newly assumed durable reservation-block guarantee. A layout-7 registry stays
pinned. The undo scenario starts unresolved and an atomic verified-rollback
token resolves it before construction; actual rollback bytes and layout codec
validation are outside this abstraction.

Reader malformed fixtures instead retain a committed latest seal and old
readable authority but remove a carrier, duplicate an ordinal, change a payload,
change a nonce, omit a retry ordinal, remove/corrupt the newest envelope, or
remove/reuse a selected object body. Structural failures prohibit candidate
construction; selected-body failures prohibit admission. Each has positive
safety/termination checks. Controls that bypass closure target
`MetadataAfterValidatedClosure`; newest-readable fallback targets
`NewestCommittedSealSelected`.

`RetireRequiredProof`, `RetireUncoveredTail`, `TrimBeforeCommit` and `ReuseLiveBody`
are **writer-precondition controls**, not evidence that a reader can detect
arbitrary physical deletion of every tail commit LP and all its provenance.
`tailCommitted` is specification history used by properties; the reader sees
only `tailVisible`. Erasing a complete unreceipted suffix may be observationally
indistinguishable from its never committing. Preventing that erasure is required.
Committed-seal identities are assumed discoverable and trustworthy; arbitrary
loss of all newest seals is likewise outside the reader fault model.

## Cost, narrower alternative and bounds

This sufficient checkpoint protocol rewrites a **full current flat proof batch**
plus keyed nonobject carriers and cumulative cuts when publishing a frontier
checkpoint. Metadata write cost is O(current carried proofs + keyed roots/tables +
size/floor facts + stream cuts); unchanged proofs are included. Object bodies
need not be recopied just to carry an existing certificate. This is not claimed
to be a minimal write protocol or a full-live-table-free incremental checkpoint.
It persists log evidence, not a second searchable lookup mapping; recovery
derives its indexes in RAM through a full scan.

Ordinary GC copy publication need not perform this full checkpoint every cycle.
The weaker conservative rule is to retain each required certificate's committed
LP/payload and stream continuity, and retain all undischargeable mixed roles,
until an independent replacement exists. That can avoid batch rewrites at the
cost of pinned history. This gate proves the fixed full-capture replacement,
not general partial cuts with selective proof pinning. Neither an object-only
receipt nor this model alone authorizes arbitrary log trimming. Repeated receipt
and GC-progress rollover, concrete bootstrap/discovery, mixed-layout/undo byte
semantics and integration remain obligations within the overall GC goal.

The exhaustive state space is a fixed trajectory family, **not arbitrary log or
update histories**: two app streams, one old GC-proof stream, two control seals,
two object IDs (1,17), versions 1/2/3 for ID1, one raw orphan v9, G/T/size,
one pinned layout, 6 old + 6 abandoned + 5 retry carrier records, serials 1/2,
nonces 10/20/21 (22 only a malformed fixture), construction pc 0..5, body slots
1/2/3/17/9 at generations 1/2. Retiring both original LPs can reuse v1's body
slot at generation 2 while the v2 proof remains sufficient. The control scope
is the fixed incarnation/region pair 9/7. There is at most one crash and one
possibly rejected or lost-ack new publication. A crash abandons construction,
keeps durable facts, clears volatile replay state and restarts recovery. It
does not model resuming an arbitrary in-progress full GC algorithm.

Weak fairness of the finite progressing `Step` action yields eventual recovery
admission or explicit error; the crash action can occur at most once. TLC uses
no state/depth constraint, simulation or symmetry reduction. It uses state
fingerprints, not a collision-free mathematical proof. No byte parser, torn
write/flush implementation, concurrent writer, unbounded history or Rust
refinement is established here. Physical prefix discovery and old-block
closure transfer remain the separate prefix79 obligations.

## Reproduction and evidence

`checks.json` names every expected outcome. Witnesses negate desired reachable
states and are distinct from unsafe fault controls. `check.py` snapshots all
executable input bytes once (module, configs, manifest, runner and TLC jar),
hashes them and executes the captured runner against frozen copies. It rejects
nonempty reused output. README is informational, not an executable input.
Reports preserve exact commands, return codes, named invariant outcomes, log
hashes, counts and tool versions. An exit other than 12 with exactly the named
invariant cannot satisfy a negative or witness check.

From the worktree, use a new output directory:

```sh
python3 tests/transaction_gc_tla/scan_recovery/cross_stream_frontier/check.py \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-cross-stream-reproduce
```

JVM `-Xmx512m` and timeout are tool settings, not product working-buffer caps.
Output, frozen inputs, TLC state directories and all logs stay outside git.

## Frozen local result

The authoritative current run is
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-cross-stream-final-2/`:
**78/78 matched: 32 positive checks, 38 fault controls, 8 reachability witnesses**,
48.072 seconds summed TLC runtime. Session 95315 is terminal, exit 0. All 81
executable-input hashes match both the source files and captured inputs; all
78 log hashes, the jar and report-to-freeze binding were verified. Executable
inputs are frozen for parent independent reproduction. README is informational.

| Positive scenario (safety and liveness) | Generated | Distinct |
| --- | ---: | ---: |
| Live / empty / tail / tail-clear / uncommitted-tail / undo | 386 | 300 |
| Missing carrier / duplicate ordinal / bad digest / wrong nonce / retry hole | 16 | 12 |
| Missing / corrupt newest seal body | 10 | 8 |
| Missing object / missing tail / generation-reused object body | 25 | 18 |

Every positive search drained its queue. The normal complete graph has depth
15. Reachability witnesses separately demonstrate recovery after both original
LPs and old control authority disappear with the old v1 body slot reused;
covered old bytes remaining; nonce-isolated retry; committed lost acknowledgement;
rejected publication; a retry hole failing despite an abandoned matching ordinal;
the v3 tail winner; and an empty table after root clearing.

| Artifact | SHA-256 |
| --- | --- |
| CrossStreamFrontier.tla | `01afae70a70b81c2f184b2a8b43a24c0a03356e5d2a7da79d7059e6e55b2fa52` |
| checks.json | `7a8c957bd838ede0329bb1c82d6febd10bfb6b980f736174d25beef602d09fba` |
| check.py | `16ab38eb59ea4890090738b98c6e4d84c590ca2d7bdff61bbb203b6221bb92a4` |
| freeze.json | `20c3a12f7f802a8ec8a2d972e50cf14c3c9940c15f6da3b9ce4419fa897f4cd8` |
| report.json | `99fd21625c6fde00254eb82468808e9e4e60537663c5df1ef54a2646e2abcca3` |

Earlier outputs are preserved, not current evidence: `scan-cross-stream-smoke-1`
passed 4 checks; `scan-cross-stream-full-1` and `scan-cross-stream-final-1` each
passed 74 checks. The latter preceded the generation-1/2 additions and their
four additional checks. Their passing results do not describe the newer input
bytes. The 78-check final-2 snapshot above is authoritative.

Only this new subtree was written: module, 78 named configs, manifest, copied
snapshot runner and README. No runtime edits, Cargo, staging or commits.
