# Quiescent identity normalization during moving GC

**Conditional GO for the modeled normalization.** The minimal retained set is
one authenticated current version per application-live identity plus each
physical version still needed by frozen E. At a quiescent physical-move boundary,
copy those versions, normalize all application raw aliases/edges to the current
copies, and set their effective predecessor words to zero. E-only copies may be
detached roots with predecessor zero; they do not need to be threaded into the
new application chain. E reads exact selected inventory by cached logical child
identity, never the normalized raw child word as a version selector.

This is a new checked refinement of the original conservative retention design,
not permission to move with active application snapshots. It requires the same
complete root/carrier certification as existing quiescent movement. It changes
GC normalization, not the ordinary-commit rule that leaves old aliases intact.

## Modeled case and protocol

Old child words V1/V2/V3 have scalar values 10/20/30. Current application authority
selects V3; E selects V1. One unchanged parent P, shared by E and the application,
contains raw child word V1 with cached logical child identity C. Two application
RAM aliases contain V1 and V2. V2 has **no copy authority**. V1 has retained-E
source authority and V3 has current source authority.

1. Close physical-move admission with no active/suspended application transaction
   or registered application snapshot. Freeze the selected current-head view and
   retain the E capture/rebind checkpoint.
2. Copy authenticated V3 to C_F, authenticated E V1 to C_E, and P to P'. P' has
   the same logical fields/scalars but its raw child word is C_F. Both E and F
   can use P': application projection follows C_F, while E projection resolves
   cached identity C through E's explicit inventory to C_E.
3. Normalize both RAM aliases V1/V2 to C_F. Inspect/pin the old raw sources to
   validate their generations and identities, but do **not** pretend that V2's
   routing payload has an ordinary copy certificate. The copied value is V3's
   authenticated value. Normalization by identity is a temporary GC operation,
   not a live ObjectId-to-address directory.
4. Persist all copies (immutable bundles plus fresh auxiliary cells), then one
   selected GC checkpoint covering current roots/anchors, E rebind, provenance,
   and replacement topology. Install RAM roots and E bindings under exclusion.
5. Retire the old sources only after the checkpoint and required RAM fixes. A
   pre-seal crash recovers the old authority; a post-seal crash reconstructs the
   new roots and E inventory, including before RAM installation completed.
6. A later application update extends C_F. C_E remains a separate frozen physical
   source; the model witnesses both this update and recovery without changing E.
   Reuse of the old V2 slot at a different generation does not revive word V2.

Actual reclamation still requires the existing allocator/source-pin admission.
The model removes old records as one action after proof closure; it does not
replace the native chunk/lease checks.

## Concrete native bindings

- Maintain separate selected **current** and **E** version roles. Do not collapse
  the retained set by ObjectId. Deduplicate identical physical sources where
  appropriate, so the unchanged shared parent can have one replacement.
- An E-only identity absent from the current live graph needs an E-authorized
  copy. Its stored raw edge can target an appropriate retained copy when no
  current target exists. That generalized case is a native obligation beyond
  the single shared-parent model; E still uses its explicit inventory.
- Replacement own identity, object version, scalar payload, layout, original
  timestamp and publication key/outcome must be preserved. Recompute physical
  bundle integrity after rewriting raw edges/predecessor metadata.
- `direct_move_graph.rs::digest_with_catalog` currently includes child version
  and predecessor topology. Its exact-version rule cannot validate this transform
  unchanged. Introduce an explicitly versioned chain-normalization validation
  mode: preserve logical child IDs and source node semantics; separately prove
  quiescence, complete alias rewriting, current-head selection and allowed
  predecessor cuts. Do not silently weaken the old digest's meaning or omit
  predecessor checks without selected checkpoint authority.
- GC source/reference CRC covers the complete immutable bundle; auxiliary mutable
  eight-byte cells remain excluded. Reserve a fresh auxiliary cell with every
  copied bundle, and rebuild links before admission.
- Ordinary/selected-GC membership for each copied source remains mandatory.
  Retained-E authority can support an E copy after its original LP retired.
  Routing-only aliases do not become copy sources merely because they have an
  ObjectId or appear in a root. Never forge an ordinary copy origin for them.
- The selected checkpoint must distinguish detached E history from application
  anchors. Rebuild ordinary successors from authenticated physical predecessor
  words plus selected topology; do not join nodes just because ObjectIds match.
- Preserve the floor-rebase contract from [recovery-floor](../recovery-floor/README.md):
  retain object stamps, include E copies in the reconstructed maximum, kill old
  application snapshots, and rebase nonobject current state coherently. E must
  not use an old numeric cut to query the new live chain.
- This shared physical maintenance contract applies across collector policies;
  do not disable moving with retained E or turn the whole tracing cycle into a
  stop-the-world interval. Existing interleaved E tracing and quiescent physical
  movement/rebind remain distinct phases.

Nonmoving collection's live-ID retention of physical versions protects routing
ancestry only while **all** other retirement paths retain equivalent source and
recovery authority. LP/control retirement must not silently drop orphan ancestry
or required membership. Normalization offers a certified way to remove that
ancestry; retaining everything forever is not the requested pruning solution.

## Actual bounded TLC results

One parent, one child identity with three old versions, two old RAM aliases,
three independently prepared copies, one GC seal, one optional later application
update, one crash/recovery, and one optional reused old slot. Active application
snapshots are absent in the safe configuration. All twelve expected outcomes
matched; the safe search exhausted its queue.

| Case | Exit | Generated | Distinct | Queue | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| [mutant-E-follows-raw](mutant-E-follows-raw.log) | 12 | 89 | 39 | 4 | EObservations |
| [mutant-active-old-reader](mutant-active-old-reader.log) | 12 | 89 | 39 | 4 | OldSnapshot |
| [mutant-current-from-E](mutant-current-from-E.log) | 12 | 47 | 26 | 9 | SavedAuthoritySemantics |
| [mutant-omit-E-seal](mutant-omit-E-seal.log) | 12 | 88 | 38 | 3 | SavedAuthorityLive |
| [mutant-omit-RAM-alias](mutant-omit-RAM-alias.log) | 12 | 98 | 43 | 4 | AppObservations |
| [mutant-parent-old-edge](mutant-parent-old-edge.log) | 12 | 88 | 38 | 3 | SavedAuthorityLive |
| [mutant-retire-before-seal](mutant-retire-before-seal.log) | 12 | 48 | 27 | 10 | SavedAuthorityLive |
| [safe](safe.log) | 0 | 160 | 64 | 0 | exhausted safety |
| [witness-append-recover-E](witness-append-recover-E.log) | 12 | 138 | 61 | 6 | WitnessAbsent |
| [witness-retire-recover](witness-retire-recover.log) | 12 | 118 | 54 | 8 | WitnessAbsent |
| [witness-reuse-normalized-alias](witness-reuse-normalized-alias.log) | 12 | 112 | 51 | 7 | WitnessAbsent |
| [witness-shared-parent-different-child](witness-shared-parent-different-child.log) | 12 | 98 | 43 | 4 | WitnessAbsent |

The negative traces reject following the shared parent's raw child as E's version,
selecting an E version as current, omitting a RAM alias or stored-edge rewrite,
omitting E from durable rebind authority, and retirement before the GC seal.
The active-old-reader mutant fails after installation/resume before any crash:
a snapshot at timestamp 1 cannot read from the normalized timestamp-3 anchor
whose predecessor is now zero. This is why existing transaction quiescence is
required and cannot be replaced merely by a moment with no executing reads.

`python3 run.py` reproduces the suite. [receipt.json](receipt.json) contains exact
commands, counts and input/log/jar hashes. Earlier model receipts are unchanged.
No runtime source was edited by this reviewer.

Scope: this is a fixed finite graph and abstract authority protocol, not a proof
of graph-wide alias discovery, bytes/checksums, arbitrary cyclic application
graphs, multiple simultaneous E cuts, complete collector composition, or native
memory ordering. Copy-source authentication, full carrier inventory and physical
source pinning are premises; the missing-fixup and missing-authority mutants
show why they matter. Publication/forward-cell ordering is supplied by the prior
models, not re-proved by this atomic later-update action.

## Owned application-publication gate review

The proposed owned guard plus `UserTransactionRegionPermit` matches the original
single publication gate. Retain it through all member registration/linking,
LP decision and shared outcome/watermark publication; no `gc_state` mutex needs
to remain held across I/O. Promotion-only ownership of the old sole-Store
relocation guard is consistent with unchanged persistent aliases on other
commits. Revalidate classification if preparation discovers new promotion.

Certification after gate acquisition is safe only with a consistent wait order:
no owner may wait for a certification/granule permit held by a transaction that
is itself waiting for the gate. Include nonobject-only commit paths and terminal
cleanup in that audit; use nonblocking conflict/retry if the order cannot be
established. Partial-install/uncertain-publication failure must retain terminal
ownership or quarantine before admission reopens. Old source pins captured
before gate acquisition do not establish the tail: refresh/admit every hop after
acquisition. Cross-mapping cell reads/writes still need common synchronization
as recorded in [mapping-lock](../mapping-lock/README.md).
