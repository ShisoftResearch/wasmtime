# Post-seal application-stream birth

This is a separate finite extension proposal to the accepted 105-check
`scan_capture_inventory` gate. That gate and all runtime inputs remain unchanged.
The existing reader rejects every physical stream absent from its selected
contract. This extension specifies normal future application names without a
per-name birth LP, durable object lookup mapping, cache, or radix directory.
Original Wasmtime/WasmGC collectors are outside this work.

## Required runtime changes, not existing guarantees

The following seams were reviewed read-only before writing this model:

| Seam | Current behavior | Required boundary before activation |
| --- | --- | --- |
| `transaction/region_runtime.rs`: `DurableLogSegmentRegistry`, `acquire_log_segment`, release/reclaim | Counter starts at `0x20000000`; free names can be reused. It is not seeded from `ControlFloors`. | Capture the allocator and all issued leases under the same capture barrier. Restore the fresh-name counter from the selected global floor and all observed names. Reusing a known scoped name must preserve that name's captured replay/allocation state. |
| `transaction/state.rs`: `durable_publication_ids` | Retains a segment lease; without shared runtime, stream ID equals txid. | Resolve or rebind an uncaptured old lease **before** publishing any data/undo LP or performing an in-place mutation. Durable fallback paths must obey the same name policy; transaction IDs alone are not a birth proof. |
| `transaction/persist_region_set.rs`: `selected_region_index`, append methods | Region selection is pinned: appends go to the selected region, region 0 in production (`select_region_for_test` moves it in tests), independent of numeric stream ID. Thread-owned NUMA placement was removed on 2026-11-24. | An old name's first use in another uncaptured region gets a fresh global name, or an explicitly sealed genesis descriptor first. An ID's presence in another region grants no local cut. |
| `recovery/control/semantic.rs`: physical-inventory loop, `validate_floor_bounds`, `replay_start` | Rejects absent physical keys; checks scoped floors exceed captured IDs, but does not bind those floors to allocator issuance. | Validate selected seal and closure first, then classify the union of captured and physical keys into exact known starts and eligible untrimmed births. Use the **maximum of all selected scoped name floors** for the global name domain. |
| Semantic ordinary-origin prepass and `recovery/nonobject_metadata.rs::scan_region` | Ordinary metadata consumers obtain starts from the selected contract. | Enumerate eligible born physical streams as well as captured streams in every object/root/size/undo consumer. A born stream uses the ordinary sequence-zero cursor, never a fabricated `CertifiedStreamStart` or unchecked skip-gap flag. |
| Backend stream cursors and allocator installation | Ordinary reopen reconstructs physical sequence counters. | Before admission, restore known captured log/object/undo floors, and observed born-stream counters. Install the fresh-name allocator above selected floors and observed names across **all** regions, with checked exhaustion. |
| Replacement capture and history retirement | Previous contract and physical inventory are separate inputs. | New inventory is their union. Unknown streams have no prefix-trim authority until a later complete capture closes them. Preserve born keys after their bytes disappear under that later authority. |

A derived RAM replay plan can distinguish `Known(captured descriptor)` from
`BornUntrimmed(observed identity)`. Birth does not change the serialized old
contract, create cut authority, or weaken newest-committed-seal failure policy.
An unknown maintenance namespace or region remains an error.

## Writer and reader contract

Let `F` be the maximum selected scoped `next_stream_id` value, in a single global
application-name domain. The trusted writer's capture barrier must establish
that **every name issued before capture is below F**, including unused leases
and names with no current physical header. Captured scoped floors can differ;
the maximum is the sealed global high-water authority. Merely computing one plus
the maximum captured/visible ID does not establish this issuance obligation.
The reader cannot inspect erased allocator history or unrecorded old leases.
Capture completeness, allocator highwater, and pre-capture retention are writer
obligations, not hidden reader oracles. In particular, a reader cannot detect an
illegal deletion of every trace of an un-enrolled committed stream; this model
catches that as `NoUncapturedPrefixTrim`, not as magical reader detectability.

An unused old lease below F that has no captured descriptor must be rebound
before durable use. The same applies to an existing name first routed to a
region where it has no captured descriptor. Fresh durable name issuance uses
one shared monotonic allocator at or above F. The old known scoped name can
continue through its exact captured descriptor and independent sequence floors;
physical reuse does not make it a new logical stream.

A physical key absent from the selected contract is eligible only if it is an
ordinary application namespace in an already authenticated region, its name is
at least F, and its retained log chain is empty or complete and contiguous from
sequence zero. Every observed header still needs normal scope/owner/geometry/
generation validation. Generation zero and generation one are both legitimate
first allocations. Header presence alone does not commit application effects:
normal final LPs establish commitment, and pending undo must be correctly rolled
back and fenced before admission. Object-only and undo-only first allocations
contribute physical inventory and allocator recovery, not committed effects.

An eligible birth grants **no covered prefix**. A writer cannot remove its
first or middle log blocks before a cumulative replacement seal covers the
closed prefix. A known closed stream never falls back to genesis: covered LPs
are excluded, even if a sequence-zero block remains readable. Known genesis
anchors retain their exact captured block and generation. Legitimately retained
covered blocks need not be rejected merely for remaining present.

Reopen restores the fresh-name counter to
`max(selected scoped floors, all observed ordinary names + 1)` (and the runtime
allocator's configured base). All namespaces and regions must be included before
any new allocation. Exhaustion returns an explicit allocation failure without
wrapping or changing an old identity. The model's names start at 1, a quotient of
the runtime's allocator range; it does not make runtime names 1 through 7 a cap.

## New-name-only versus explicit birth records

The proposed new-name path adds no per-name durable record, map, or commit round.
Normal allocation headers and application LPs remain the durable evidence for
post-seal streams. It requires the shared allocator/capture barrier, old-lease
rebinding, global recovery floor installation, and retention rules above.
Counter/lease state is RAM; the existing control seal carries the scalar floor
and the already-required scoped inventory. Cumulative inventory storage and
capture/recovery scanning still grow with retained stream names; this is not a
constant-space or minimal-write claim. Existing carrier-batch compaction costs
from the other gates are unchanged and are not measured by this model.

An explicit birth LP could instead bind a new scoped name and initial authority
before its first durable effects, or a replacement seal could pre-enroll it as
`GenesisRetained(None)`. This requires an additional committed publication
(per birth or batch), its flush/fence ordering, recovery scan and retained-proof
rollover obligations. It is useful if old-name reuse or unsynchronized routing
must remain. It is not needed for the stated fresh-name protocol. A seq0 LP by
itself cannot repair a broken captured allocator-highwater guarantee.

This gate does **not** invent durable-before-return reservation blocks. A purely
volatile post-seal lease with no header or later seal is not an across-restart
burn promise: it can disappear on crash. A lease present at capture is protected
by F; a name with a durable post-seal header is protected by the all-region
observed maximum. The model combines fresh binding and its first durable header
in one action; torn physical allocation is assumed repaired or rejected by the
separate retirement/allocation gate. Production must not expose the combination
as a new crash-atomic filesystem primitive.

## Finite model and bounds

`StreamBirth.tla` uses two authenticated regions, names 1 through 7, and sentinel
8 for checked exhaustion. One known key `(region 0, name 1)` is retained in every
honest contract, even when physically absent. Initial scoped floors are 3 and 4,
so F=4; hidden pre-capture issued names are `{1,2,3}`, including unused lease 2.
The exhaustion case uses floors 7 and 8 and also burns name 7. This hidden set
appears only in writer invariants; reader admission uses seal and physical state.

The finite script publishes seal 1, binds/constructs a first physical stream,
commits it or resolves its provisional transaction, publishes cumulative seal 2,
retires only covered birth history, removes seal 1, then recovers. At most one
crash can interrupt any writer stage after seal 1. It discards the volatile
allocator and enters recovery immediately. The reader selects the latest seal
before body validation, checks keys, resolves pending transactions, restores the
allocator, admits eligible effects, and attempts one fresh allocation. That
last probe checks resumed allocation without replaying a whole second history.
There are no arbitrary stream graphs, schedules, transaction sequences, repeated
crashes, mixed object/root payload histories, or byte/flush interleavings here.

The known closed fixture has cut sequence 2 and exact next tail sequence 3. The
known genesis anchor is block 11, sequence 0, generation 0. Births start at name
4, or name 6 in the observed-maximum fixture. Log sets are small explicit
fixtures: `{}`, `{0}`, `{3}`, malformed `{1}` or `{0,2}`. A per-key physical record
aggregates the log chain, block/generation, staged/committed/rolled-back status,
and independent data/undo presence. Actual entry ordinals, byte layouts,
application semantic snapshots, copy certificates and undo contents remain
obligations of the other accepted gates and runtime tests.

The known-reset reader fixture contains a *covered* sequence-zero LP. Its correct
outcome is to skip that LP, not infer genesis or reject all covered remnants.
Below-floor, missing-zero, middle-gap, reused-anchor, maintenance and unknown-scope
fixtures are malformed-reader inputs; their safety/liveness configs check
`ReaderSafety` rather than claim they were produced by the safe writer.
All other positive trajectories check combined writer and reader safety.

Liveness is fair progress to a terminal success or explicit failure with at most
one crash, using weak fairness of the combined finite `Advance` action. It does
not promise application allocation beyond exhaustion or recovery from corrupt
metadata. The provisional fixture checks no admission before rollback and no
uncommitted effects; its rollback is an atomic verified/fenced abstraction.

## Required focused runtime tests before activation

1. Seal, allocate a new host-thread stream, commit roots/objects/sizes, crash
   before any new seal, and recover those effects through normal seq0 replay.
2. Capture an issued but unused old lease; first use after sealing must get a
   fresh eligible name. Exercise a reused/free lease and the no-shared-runtime
   publication path as applicable.
3. Route an old name to another region: rebind or pre-enroll its scoped
   genesis. Recover all region maxima before allocating another global name.
4. First headers at generations 0 and 1; object-only and undo-only construction;
   provisional first transaction with real in-place undo, crash and rollback.
5. Reject unknown names below F, missing first/middle log blocks, reserved
   maintenance IDs and unauthenticated regions. Do not fall back to old seals.
6. Known closed history with readable covered seq0 LPs must ignore those LPs;
   required known tails, generation checks and genesis anchors stay exact.
7. Capture a birth, retire its now-covered history, remove the old head, reopen,
   and check the born key and allocation floors survive in the new contract.
8. Attempt pre-capture prefix retirement and checked name exhaustion; neither
   may reuse an old logical identity. Publication completeness still requires
   real current root/object/copy/undo authority from the companion gates.

## Checks and reproducibility

`checks.json` separates 42 positive checks (21 safety/liveness pairs), 20 unsafe
fault controls with exact named invariants, and 6 reachability witnesses. Witness
counterexamples establish reachable milestones; they are not unsafe controls.
The unsafe controls cover capture highwater, unused/cross-region old leases,
scoped-floor confusion, reader birth conditions, known descriptors, early trim,
cumulative inventory, recovered allocator maxima, rollback/application,
exhaustion and latest-seal selection.

The copied standalone runner reads every executable input exactly once, including
itself and the manifest, freezes those bytes plus the TLC jar outside git, hashes
them, and executes only the frozen copy. It rejects nonempty/reused output and
records exact commands, input/jar/log hashes, exit codes, invariant outcomes and
state counts in `freeze.json` and `report.json`. It does not modify a root driver.
Use a fresh output directory:

```sh
python3 tests/transaction_gc_tla/scan_stream_birth/check.py \
  --jar /home/shisoft/.local/lib/tla2tools.jar --workers 2 --timeout 30 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-stream-birth-reproduce
```

Runtime allocator changes, semantic activation and any new durable birth record
are **not implemented or authorized by this sidecar alone**. The unchanged
105-check gate proves its original fixed-inventory protocol; these new semantics
require this separate extension plus independent review and actual runtime tests.

## Local frozen execution

The final executable snapshot passed all **68/68** expected outcomes at
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-stream-birth-full-1/report.json`,
terminal process exit 0 (session 69535). The exact invocation was:

```sh
python3 tests/transaction_gc_tla/scan_stream_birth/check.py \
  --workers 2 --timeout 30 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-stream-birth-full-1
```

All 42 positive checks exited 0, including fair finite-crash progress. Their
exhaustive distinct-state counts were 16, 24, 36 or 48, depending on trajectory.
Each of 20 fault controls and 6 separately labelled witnesses exited 12 with its
exact manifest invariant. Total TLC subprocess time was 39.163 seconds. These
are small fixed trajectories, not a state-space reduction claim for runtime
histories. `report.json` records `frozen_inputs_unchanged=true` and `matched=true`.
The earlier two-check smoke was a different pre-final snapshot; it is not the
acceptance evidence for this final model. No TLC handle remains live.
