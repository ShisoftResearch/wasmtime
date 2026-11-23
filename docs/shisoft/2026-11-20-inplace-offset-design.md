# In-place object homes on persistent-offset addressing (Undo and Redo)

Status: **implemented, item A complete** (phases 0–5, 2026-11-20; summary
below). Originally a design and model only, on branch
`design/inplace-offset-2026-11-20` from `c5d3538062` (the consolidated
component interfaces, manuals M00–M06); §1–§8 are that design, and the
phase notes from "Phase 0 notes" on record what landed and where it departs.

## Item A complete: the final rules

Undo and Redo logging run on persistent-offset addressing with every
concurrency-control policy, single-version and MVCC visibility, every
collector, and the offset moving epoch. Every rule below is reached through
the shared component interfaces (facts, hooks and associated types of
`LoggingScheme`, `Addressing`/`HomeAddressing`, `VersionStore`,
`Visibility`, `PersistentCollector`); behaviour is selected by facts and
hooks, not by new feature gates in shared code (from phase 2 on the gate
lines grew 2135 → 2142, all test `mod` lines; phase 5 adds none). Manuals: M00 0.3–0.5, M02 2.3–2.5, M03 3.4.7 and 3.9,
M04 4.5, M06.

1. **One home per object (D1).** An object's creation or promotion record
   is its home between moving epochs: a singleton version chain whose
   aux metadata keeps the birth stamp and whose forward cell stays null.
   Every committed write overwrites the object frame in place
   (`PersistentOffset::MUTABLE_HOMES`); the outer header, the aux metadata
   and the cell are never written again, and each overwrite checks them
   (`HomeAddressing::validate_home_frame`). A promoting commit still updates
   existing objects in place; their after-images name the promoted records.
2. **History in the RAM version store, keyed by the home word**
   (`Addressing::HomeKey`, `DirectHomeKey` on offsets). Snapshot reads check
   the home's birth stamp, then ask the store
   (`HOME_OVERLAY`); single-version reads under optimistic validation or
   timestamp ordering take the store's validated read
   (`VALIDATED_HOME_READS`); the offset read caches are off
   (`OFFSET_CACHED_READS`). `SNAPSHOT_HISTORY_IN_RECORDS` is derived
   (`OUT_OF_PLACE_HISTORY_IN_RECORDS && !IN_PLACE_OBJECTS`), so reclamation
   runs beside snapshots at or after E.
3. **Logging and recovery.** Undo logs the before-image, then writes the
   home, then the commit point; Redo logs the image, then the commit point,
   then installs (delayed while a pin or snapshot needs the old home).
   Recovery repairs homes by object identity before any body is read, and
   under a selected seal replays only log entries after the seal's cut
   (M02 2.4).
4. **GC.** The offset control path with frame witnesses (GCIP1 certifies a
   home's frame, `GC_CERTIFIES_PAYLOAD` false); no in-place compaction
   (`IN_PLACE_COMPACTION` false); under Redo every committed image is
   installed before a control seal.
5. **Rule B.** The durable birth of a promotion that never reached its commit
   point is garbage: the abort forgets it from the direct-chain registry,
   recovery drops every orphan birth, the next seal retires its body.
6. **The moving epoch** runs over in-place homes only with the version store
   drained and every image body of this runtime retired; otherwise it is
   skipped after the completed cycle (counted by cause) and the next
   completed cycle tries again. The moving seal's cut is the image floor:
   recovery never replays a pre-move image into a moved home, also a
   leftover of a crashed process. The moving carriers certify each copy's
   frame; reopen validation over in-place homes is frame-only.
7. **Leftover image chunks** of a crashed process stall commit-time
   image-log retirement for the rest of the process that reopens; the next
   completed GC cycle retires them (phase 5).
8. **Matrix** (`T/components/compatibility.rs`): rules 1–5 decide; rule 6
   (no moving epoch over in-place offset homes) is retired by phase 4 and
   rule 7 (offsets staged by phase) by phase 3.

Known limits (M00 0.5): timestamp ordering can starve a writer against tight
reader loops; under Redo + MVCC a control seal waits for a snapshot that
stays open across interleaved marking; under snapshots that never all end
the moving epoch never runs; a scalar corrupted in place is not detected by
reopen validation (R8, frame-only); a leftover image chunk keeps commit-time
image-log retirement off until the next completed cycle (one block per
commit meanwhile).

Models (TLC 2.19, run locally; each with `evidence/checks.json`):

| Model | Cases | Covers |
|---|---:|---|
| `tests/transaction_gc_tla/inplace_offset_homes` | 32 | D1, the store keyed by the home, GC with frame witnesses, interleaved marking, the moving epoch's admission (atomic move) |
| `tests/transaction_gc_tla/aborted_births` | 33 | rule B in Zero, Undo and Redo, crashes between recovery steps, GC, snapshots |
| `tests/transaction_gc_tla/inplace_offset_move` | 20 | the moving epoch in three durable steps with crashes, leftover image bodies, repair by identity, the seal's cut |

Reused unchanged: `inplace_version_store`, `inplace_gc_view`,
`mvcc_snapshot_gc`, `inplace_occ`, and the logging-retirement model
(`docs/shisoft/logging-retirement-model`).

Paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`docs/`, `tests/` or `crates/`. `T/` is `transaction/`. Manual references are
`Mnn x.y` (`docs/shisoft/component-manuals/`).

Binding constraints for this design:

1. **One shared component interface.** In-place homes on offsets come from the
   existing traits (`LoggingScheme`, `VersionStore`, `Addressing` and its
   sub-traits, `PersistentCollector`, `Visibility`) with new facts, hooks and
   associated types. Object-table and offset builds share the in-place code
   paths with static dispatch; there is no offset-specific copy of the in-place
   machinery and no new `cfg` combination in shared code (§5).
2. **Correctness and simplicity first.** Undo/Redo on offsets need not be fast.
   Awkward cases are refused or serialized behind full-barrier steps (§2.10
   lists every simplification).
3. **Zero-offset must not get slower.** Everything new sits behind facts that
   are constant `false` (or hooks that are constant no-ops) for Zero, so the
   Zero-offset code generated today is unchanged (§5.6).

---

## 1. Summary

An offset object gets **one home: the single durable record it was published
in** (its creation or promotion record). Under Undo or Redo every later
committed write overwrites that record's *application frame* (object header and
payload) in place. The record's immutable parts (outer data header, the
TXCHAIN2 auxiliary metadata, the forward cell) are never written again.
Because an existing object is never republished out of place (rule **D1**,
§2.2), its physical version chain always has exactly one member: no forward
cell is ever set, a chain walk is zero hops, and no superseded record holds
history. All history an MVCC snapshot or the GC marker needs lives in the
existing RAM version store, now **keyed by the home's reference word**
(location and generation) instead of `ObjectId`, through a new associated type
`Addressing::HomeKey`.

Consequences:

- **Rule 2** is satisfied honestly: `PersistentOffset::MUTABLE_HOMES = true`,
  with its meaning made precise (the frame is immutable, the payload of a home
  is not).
- `SNAPSHOT_HISTORY_IN_RECORDS` stops being a pure addressing fact: offsets keep
  history in records only for *out-of-place* versions, which in-place schemes
  never create. It becomes a derived constant
  `OUT_OF_PLACE_HISTORY_IN_RECORDS && !IN_PLACE_OBJECTS`, so under Undo/Redo on
  offsets step 7 lets reclamation run beside snapshots at or after E (model
  witness `witness_reclaim_with_pin_*`).
- GC over in-place offset homes keeps the offset postmark path (control
  capture with in-place witnesses, then `ControlRetire`), because offset chain
  recovery needs dead bodies until a topology seal replaces them. The one
  change is the witness: for in-place builds it certifies the home's *frame*
  (identity, layout, length, generation, aux metadata), not the mutable
  payload. In-place compaction never runs (moving a home needs its words
  rewritten).
- The **moving epoch** (`transaction-gc-offset-moving`) is admitted only at full
  quiescence: no commit, no snapshot, no GC E pin, the version store drained
  and every image body retired; its seal makes every earlier image dead for
  recovery. Its certificates must cover the home frame, not the mutable
  payload. Until those certificates exist, a new matrix rule rejects in-place
  homes with a moving epoch (phase 4 lifts it).

Model results (§6): both safe configurations exhaust (Undo 10,985,800 and
Redo 36,829,244 distinct states), both "one guard removed" configurations of
the moving epoch exhaust, all 11 negative controls violate their named
invariant (counterexamples of 5–15 states), and all 10 witnesses are reachable.

Effort: about **5.5 weeks** (range 4.5–7) for the full set, phases 0–5; the
smallest useful subset (Undo and Redo, single-version and MVCC, no moving
epoch) is about **4.25 weeks** (§7). This conflicts with the November thesis code
freeze (memory note "Thesis code freeze"): it is new functionality.

---

## 2. What assumes immutable offset records today, and what replaces it

| # | Assumption (code) | Why it blocks in-place homes | Replacement |
|---|---|---|---|
| A1 | Rule 2: `PersistentOffset::MUTABLE_HOMES = false` (`T/addressing.rs`), "offsets keep version chains" | rejects Undo/Redo | `true`, meaning narrowed (§5.1) |
| A2 | Physical version chain: TXCHAIN2 record = object frame + 80-byte aux (24 header, 40 immutable `VersionMetadata {predecessor, timestamp, publication}`, 16 reserved holding the 8-byte forward cell) (`T/persist/direct_chain_format.rs`, `T/direct_chain.rs`) | an update appends a successor and sets the predecessor's cell; old aliases walk forward | D1: no successors; the home's aux keeps its *birth* metadata (§2.1) |
| A3 | Snapshot reads select a version by walking the chain (`T/state/direct_chain_read.rs`, `DirectSelectionKey`); `SNAPSHOT_HISTORY_IN_RECORDS = true` | history would be overwritten | the version store answers snapshots (§2.4) |
| A4 | Step 7: `RECLAIM_NEEDS_QUIESCENCE = MULTIVERSION && SNAPSHOT_HISTORY_IN_RECORDS` (`T/gc_step.rs`) | — | becomes false for in-place offsets (§2.7) |
| A5 | GCIP1 witness: "complete record identity, framing, physical generation and validated CRC" (`T/direct_gc.rs`); certificates cover object + aux64. Offset builds retire dead bodies only under `ControlRetire`: "Native chain recovery still needs dead bodies to bind the old LP/control inventory during capture" (`advance_paged_postmark`, `T/state.rs`, `WholeDead` arm) | a later in-place write invalidates the CRC; the in-place postmark (`CERTIFIED_COPY_ALLOWED` gate) skips the control capture, which offsets need | offsets keep the control capture under in-place schemes, with a frame-only witness (§2.7) |
| A6 | Moving epoch: copies the live graph, rewrites words, validates semantic digests (`T/persist/direct_move.rs`), keeps record versions | images logged before the move hold old words; certificates checksum payloads | quiescent admission + image floor + frame certificates (§2.8) |
| A7 | In-place compaction (`PagedPostmark::InPlaceCompact`) copies homes and repoints the object table | offsets cannot move a home without rewriting every word that names it | not run under offsets (§2.7) |
| A8 | Table in-place: a commit that promotes an object publishes *every* written object out of place (`commit_object_payloads_with`, `pending_in_place.is_empty()` gate, `T/state.rs`) | under offsets that would create chain successors | promotion commits update homes in place, encoding the reserved offsets (§2.2) |
| A9 | Offset read fast paths (managed, borrowed, hoisted, mutator view; `T/state/direct_chain_read.rs`, `T/state/direct_mutator.rs`) cache or borrow mapped record bytes; currentness is a property of the chain tail | a home's bytes change under the cache while its cell stays null | disabled for in-place builds; token rule if re-enabled (§2.6) |
| A10 | Offset reads never use an `ObjectId`-to-address directory ("addresses come from native record words", `T/direct_chain.rs`) | a store keyed by `ObjectId` that stores `HomeLoc` would be one | the store is keyed by the word (§2.4) |

### 2.1 The home and what an in-place write overwrites

The home of an offset object is the record its creation or promotion
publication wrote, at the reference word `⟨offset, generation⟩` every alias of
the object holds. Layout and mutability:

| Bytes | Content | Under Undo/Redo |
|---|---|---|
| `TxDataRecordHeader` (logical id, record version, kind, role, payload length, type info) | outer frame | immutable; checked by every home write |
| `TxObjectHeader` + payload (`payload_len` bytes) | application frame | **overwritten in place**, whole frame, same length |
| aux 24 + 40 bytes (`VersionMetadata`: predecessor = null, timestamp = birth stamp, publication key) | immutable metadata | immutable; *birth* metadata, never a version stamp |
| aux 16 reserved (forward cell) | rebuildable cell | stays null forever (D1) |

The existing validated overwrite (`overwrite_object_home_in_region`,
`T/persist.rs`) already writes exactly `[record_offset, record_offset +
payload_len)` after checking logical id, record version, role, length, the live
`ObjectData` chunk and the unchanged object header. For offsets it adds one
check through the addressing hook (§5.2): the record carries
`CHAIN_RECORD_FLAG` with a null predecessor and a null cell, i.e. it is a
singleton chain. Fixed-size WasmGC structs and arrays keep the length
invariant ("an in-place object update must keep the record size").

The birth timestamp in aux stays meaningful: a snapshot older than it does not
see the object (the existing "object not visible at transaction snapshot"
result), exactly what the chain selector returns today for a one-member chain.

### 2.2 Rule D1: one record per object between moving epochs

**Under Undo/Redo on offsets an existing persistent object is never published
out of place.** Every committed write of a persistent object becomes an
`ObjectHomeUpdate`, including in a commit that promotes new objects.

Why: an out-of-place version would be a chain successor. Old aliases would
reach it only through the forward cell, the store key (the old word) would no
longer name the home, and the superseded record would hold history again, i.e.
every assumption A2–A4 would return for that object. The table build tolerates
out-of-place versions over a store chain (`register_out_of_place_at`,
`relocate_home`, model `safe_mvcc_register_oop`) because its key is the
identity; offsets do not need that machinery at all.

Promotion commits: the table build goes out of place when a commit promotes
objects, because a home after-image cannot name an object that has no
persistent identity yet (`validate_persistent_payload_refs_with_pending` with an
empty set). Under offsets the publication plan (`prepare_publication_plan`)
already reserves each promoted object's offset before any image is encoded, so
the home after-image encodes the reserved word. Ordering obligation (already
the commit order, M02 2.3.3 steps 7–8): the promoted records' publications are
durable before the first image is logged and before the commit point. Model
control `bad_lp_before_publish_{undo,redo}` shows the dangling word a commit
point ahead of the publication leaves after a crash.

The fallback for logs without in-place homes (`supports_in_place_object_homes()
== false`, which silently publishes out of place, M02 2.2) must not be reachable
for offsets: it would break D1. Offset storage is a single native region;
`validate` refuses in-place offsets on any other log (one `ensure!` reading
the new fact `HOMES_NEED_IN_PLACE_LOG`, §5.1).

The physical-chain machinery (registry, ordinals, shortening, recovery
planner) stays compiled and runs over singleton chains: no successor is ever
appended, shortening never finds a nonzero cell, and a chain walk ends at the
first record. It is not removed; it degenerates.

### 2.3 Logging and recovery of offset homes

Nothing in the logging scheme is addressing-specific: `stage_object_payloads`,
`publish_object_image`, `CommitSequence` and `MvccCommitSequence` work on
`ObjectHomeUpdate`s. The update carries the home's location
(`data_record_offset`), identity (logical id, record version) and the
before/after bytes; under offsets the location is the word's offset and the
key is the word (§5).

| Scheme | Before the commit point | Commit point | After |
|---|---|---|---|
| Undo | publications (promoted records) durable; per home: register the pre-image (shard generation bump), log the before-image (D, F, Fe, L, F, Fe), validated home write (F, Fe) | commit bit | stamp, drop unneeded pre-images, retire undo chunks |
| Redo | publications durable; per home: register the pending after-image (generation bump), log it | commit bit | stamp; install when the pins allow (write and flip under the shard write lock, generation bump); retire image chunks after install |

Recovery (M02 2.4) is unchanged in structure:

1. Scan recovery selects the publication winners. Under D1 each live object has
   exactly one record, so the direct-chain recovery planner reconstructs
   singleton chains; the recovered `homeOf(object)` is that record.
2. Dead bodies are retired only under `ControlRetire`, after a control seal
   that names the surviving homes (frame witnesses) has been selected and
   installed, exactly as for Zero offsets; recovery uses that seal as its
   chain-member authority. Under D1 the seal names one member per live object.
   A home's payload after the seal is the logging scheme's business: home
   repair (step 3) runs on top of the selected seal's frames.
3. Home repair (`repair_object_homes`) runs before any body is read: Undo writes
   the oldest uncommitted before-image over the home it names, after the same
   identity check; Redo replays the newest committed after-image whose body is
   live into the object's *selected* home, skipping images older than the
   selected moving seal (§2.8).

Crash at each step (model `Crash` covers every interleaving of these steps):

| Crash after | Undo recovers | Redo recovers |
|---|---|---|
| promoted record allocated, not durable | record lost; no reference to it is durable | same |
| publications durable, before images | not winners (uncommitted); abandoned | same |
| image logged, before home write | before-image rewritten (identical bytes) | loose image ignored |
| home written, before commit point | before-image restores the home | (no home write before the point) |
| commit point | nothing to repair; committed undo images ignored | newest committed image replayed if its body is live |
| install (Redo), before image retirement | — | image replayed again (idempotent) |
| control seal, before `ControlRetire` | old authority until the seal is selected; then the seal (frames unchanged by later in-place writes) | same |
| `ControlRetire` | dead bodies gone; seal is the authority | same |
| moving seal, before old storage retired | new graph; old records retired by `resume_direct_move_retirement` | new graph; pre-seal images dead (§2.8) |

### 2.4 The version store keyed by the home word

`HomeVersionStore` (`T/home_versions.rs`) becomes generic over a key
`K: HomeKey` (§5.3). Keys:

| Addressing | `HomeKey` | Why |
|---|---|---|
| object table | `ObjectId` (today's key) | references are identities; homes move by repointing the slot (in-place compaction, out-of-place publications) |
| persistent offset | `DirectHomeKey` = the generation-qualified home word (`PersistentDirectRef`) | readers hold the word; the E inventory is physical; recovery images name homes by location; offset reads never resolve an identity to an address (A10) |

The offset key is stable for every chain's lifetime: a home moves only in the
moving epoch, which runs only with the store drained (§2.8); a reclaimed home's
chain is forgotten with it (`forget_collected_object`), and a reused location
has a higher generation, so a stale key never matches a new object. The shard
is `hash(key) % 64`; the per-shard seqlock generation, pins, retention,
install and counters are unchanged.

What each reader asks:

| Reader | Object table today | Offsets |
|---|---|---|
| MVCC snapshot read | `InPlaceStore::select`: store chain vs domains chain | store chain, else the home (if the snapshot is at or after the aux birth stamp), else not visible. No domains chain exists for persistent offset payloads (they never had RAM payload histories); pre-promotion volatile history keeps its own path |
| current read, Redo | `HomeOverlay` in `ObjectHeap::with_record_range` | the same `VersionStore::current_uninstalled_image` hook, called from the direct read path with the word as key |
| GC marker at E | `EHomeReader` (`T/retained_view.rs`) by `ObjectId` | the same reader by inventory word |
| MVCC certification | `latest_committed_timestamp(Object(id))`: max over domains and store | store via `home_key_for_object` (§5.2) |
| collected object | `forget_collected_object(id)` | same, key from the hook |

The store replaces superseded-record history: under Undo a snapshot older than
the newest version reads the pre-image the commit registered before writing the
home; under Redo it reads the committed image, or the installed base under the
shard lock. The retention predicate, the pending = +∞ rule, the newest
committed entry always retained, register-before-write (Undo) and
write-and-flip atomic (Redo) are the rules of
`tests/transaction_gc_tla/inplace_version_store`, unchanged; the new model
checks them again with physical keys, location reuse and relocation.

### 2.5 Direct chains and forward chains

Under D1 there are none: every chain is one record, the forward cell is never
written, and chain shortening has nothing to do. The code stays (shared with
Zero) and degenerates; no new branch is added to it. The out-of-place store
machinery of the table build (`register_out_of_place_at`, `relocate_home`,
`abort_out_of_place`, the domains-baseline rule) is unreachable under offsets;
the commit classification hook (§5.2) guarantees it, and a debug assertion in
the store records it.

### 2.6 Reads of a home, and composition with item C

- **Single-version Undo.** Lock-based CC (rule 3, `READS_EXCLUDE_COMMITTER`)
  keeps a reader and a committer of the same object apart; the reader reads the
  home directly, as in the table build.
- **Redo.** Every current read consults the store first
  (`current_uninstalled_image`), keyed by the word.
- **MVCC.** Snapshot reads go through the store (§2.4).
- **Offset fast paths (A9).** Managed/borrowed/hoisted/mutator-view reads cache
  record bytes or borrow mapped ranges and treat a record as current while it
  is the chain tail. A home is always the tail, yet its bytes change. The
  model's control `bad_cache_validates_by_cell_*` shows a cache validated by
  "cell still null" returning a stale value after one in-place commit.
  **Simplification:** for in-place builds these fast paths are switched off by
  a derived constant (`OFFSET_CACHED_READS = KIND == PersistentOffset &&
  !IN_PLACE_OBJECTS`, §5.4); every read takes the checked path. If they are
  re-enabled later, a cached home read is valid only while the shard
  generation it observed is unchanged (`CachedReadFresh` holds with that token
  in both safe runs), which is the table build's borrow rule.
- **Item C** (validated/seqlock home read under optimistic and
  timestamp-ordering policies) changes *how* a home is read, not where. This
  design routes every offset home read through the same two hooks the table
  build uses (`VersionStore::current_uninstalled_image` and the store's
  `read_home_checked` seqlock) with the key from `HomeAddressing`, so item C's
  validated read applies to offsets by implementing it once, generically over
  `K`. The token is the same shard generation this design's cache rule uses.
  Rule 3 is not changed here.

### 2.7 Persistent GC over offset homes

Post-mark maintenance (M03 3.4.7) for in-place offsets is the offset path:

```
Control (in-place witnesses, frame only) → ControlRetire → ForgetControl → Complete
(no WholeDead step, no Mixed cleaner, no InPlaceCompact)
```

- **Why the offset path and not the table in-place path.** The table in-place
  path (`WholeDead → InPlaceCompact/Complete`) skips the control capture because
  a GCRL2 capture *copies* survivors under a payload checksum. Offsets do not
  copy: GCIP1 witnesses each survivor where it lies. And offset recovery needs
  dead bodies until a selected topology seal replaces them, which is why the
  offset `WholeDead` arm goes straight to `Control` today. So the in-place
  offset build keeps the offset path; the existing `in_place` gate becomes a
  fact combination (`CONTROL_CAPTURE_RUNS = GC_CONTROL_CAPTURE ||
  GC_WITNESSES_SURVIVORS`, §5.4).
- **Frame witness.** The GCIP1 witness checksums the payload (A5), which a
  later in-place commit changes. For in-place builds the witness certifies the
  home frame: outer header (logical id, record version, role, length), object
  header, layout, physical generation and aux64; the payload bytes are excluded
  (`GC_CERTIFIES_PAYLOAD = CERTIFIED_COPY_ALLOWED`, false for Undo/Redo). This
  is a durable format change: a new certificate magic for offset + in-place
  (§5.1).
- **Admission.** The control capture runs under the existing exclusive cleaner
  admission (`ensure_quiescent_cleaner_admission`: one attached Store, no user
  commit, no active transaction); under MVCC it is a `Reclaim` step (step 7).
  A commit after the seal overwrites a payload the witness does not cover.
- **What `ControlRetire` must not retire.** Image chunks (`LinearUndo`,
  `RedoLog`) and image log blocks stay under the logging scheme's own
  retirement (`image_chunks_outstanding`, `redo_groups_retained`, M02 2.5.4);
  a committed Redo image not yet installed must survive until its install.
  Step 7 rule 7 (install what the pins allow before the first reclaiming step)
  already installs every image stamped at or before E; images committed after
  the capture cut are outside the seal's coverage.
- **Install before the control seal** (added in phase 2, extended to MVCC in
  phase 3). Recovery replays only log entries after the selected seal's cut:
  `control_activation` skips the streams the seal discharges and starts
  replay at the plan cursor. A committed Redo image whose log entry lies
  before the cut and whose home does not hold it yet would therefore be lost
  by a crash after the seal is selected: recovery neither replays it nor
  finds it in the home. So every `PagedPostmark::Control` slice of a
  delayed-install build (`DEFERRED_INSTALLS`) first installs what the pins
  allow and seals only when the store holds no uninstalled image. No commit
  runs during a slice (the exclusive cleaner admission; under MVCC a trace
  admission keeps commits out for the call), so no image entry can land
  between that check and the seal's cut. Single-version: the cycle's E pin
  ended at `Finalized` and nothing else holds an install, so an image left
  is an error ("a control seal requires every committed in-place image
  installed"). MVCC trace admission: an open snapshot older than a commit
  holds that commit's image; the slice reports itself blocked, the call
  returns incomplete, and a later call retries, so the seal waits until those
  snapshots end. Liveness: no commit runs during the post-mark slices (they
  are exclusive: no transaction enters in any Store, M03 3.9), so the wait
  ends when the snapshots that hold the images end, which their holders can
  always do. Cost: a commit made during marking under a snapshot that stays
  open keeps the region closed to transactions from the control step until
  that snapshot ends (test `in_place_offset_tests::mvcc::redo`). Undo writes
  its homes before the commit point and has nothing to install.
- **No in-place compaction**: moving a home needs every word naming it
  rewritten, which only the moving epoch does. New derived constant
  `IN_PLACE_COMPACTION = IN_PLACE_OBJECTS && HOMES_RELOCATE_BY_IDENTITY`
  (table true, offsets false). Without the moving feature, `Compacting` and
  `NonMoving` cycles behave the same under in-place offsets: mixed chunks stay
  (as for Zero offsets). In practice fewer chunks stay than under Zero
  offsets: a chunk is kept for a live *home*, not for any version of a live
  object, since there are no superseded versions.
- **Interleaved marking** (RetainedGraph, ParallelSnapshot): the marker reads E
  through the store keyed by the inventory's words (rule 4, unchanged); PostE
  is unchanged (in-place writes do not change record versions; new objects
  are born after E).
- **Step 7**: `SNAPSHOT_HISTORY_IN_RECORDS` (derived) is false, so
  `RECLAIM_NEEDS_QUIESCENCE` is false: reclamation waits only for snapshots
  older than E (rule 4 of step 7), as for in-place table builds. Rule 7 (install
  every image the pins allow before the first reclaiming step) and the
  collected-history rule apply unchanged. Model: `witness_reclaim_with_pin_*`
  (reachable), `bad_reclaim_ignores_pins_*` (violates `PinnedReadCorrect`).
- **Recovery of an unfinished cycle**: unchanged in-place rule (abandon and
  recapture an unfinished interleaved cycle; closing resumes from durable E
  marks).

### 2.8 The moving epoch with in-place homes

`transaction-gc-offset-moving` + RetainedGraph copies the live graph and
rewrites its words at the end of a cycle. With in-place homes three new hazards
exist, each with a model control:

| Hazard | Control (violates) | Rule |
|---|---|---|
| an uninstalled Redo image (or an Undo pre-image) is keyed by the old word; after the move the current read of the new home misses it | `bad_move_undrained_redo` (`CurrentReadCorrect`), `bad_move_undrained_undo` (`StoreKeysAreHomes`) | the store is drained at admission: Redo installs everything, Undo pre-images drop; otherwise the epoch defers |
| an open snapshot or GC E pin holds old words and reads retired storage after the move | `bad_move_with_pin_{undo,redo}` (`PinnedReadCorrect`) | no snapshot and no E pin at admission (full barrier, `GcStep::Quiescent`) |
| recovery after the seal replays a Redo image logged before the move into the moved home: its payload holds pre-move words, which dangle once the old locations are retired | `bad_move_replays_old_image_redo` (`CurrentReadCorrect`; 7 steps: commit, install, move, crash) | the seal makes every earlier image dead: (a) admission requires every image body retired (`redo_groups_retained == 0`, no leftover image chunks), and (b) recovery skips images older than the selected seal. Either alone suffices in the model (`redundant_move_*` configurations exhaust); both are required, as defence in depth |

Rule (b) has two implementations; prefer the first: write the copies with
`record version + 1`, as `InPlaceCompact` does, so the existing home-repair rule
"skip an image whose object-header version is older than the selected home"
applies unchanged; if the moving evidence must keep record versions (A6; the
offset moving design preserves them), record an image floor (the highest
transaction id at the seal) in the moving control and filter on it.

**Certificates.** The moving seal's carriers and any reopen-time validation
of them must not checksum a home's payload: later commits overwrite it. They
use the frame coverage of §2.7 (`GC_CERTIFIES_PAYLOAD`); the epoch's own
in-process digest check of the copies (`validate_epoch`) may keep the payload,
since nothing commits during the epoch.

**Never relocate a home with pinned or uninstalled versions.** The simplest
correct choice is taken: the epoch is a `GcStep::Quiescent` step that defers
the call (cycle intact) while any version is held. Relocating store chains
with the move (rekeying under every shard write lock) is not designed.

**One-Store limit.** Unchanged and not widened. The moving epoch rewrites the
words held by the one attached Store's roots, which is why it needs exactly
one; in-place commits do not relocate anything (homes do not move on update),
so ordinary in-place commits work with several attached Stores, as Zero
updates do. Promotion still relocates the promoting Store's volatile handles
and keeps its existing one-Store requirement.

**Phase gate.** Until the moving-epoch admission, image rule and frame
carriers exist (phase 4), a new matrix rule 6 rejects in-place homes together
with a moving epoch (`IN_PLACE_OBJECTS && GC_MOVING_EPOCH`): "in-place homes
are not supported with the offset moving epoch yet". It is a build check (both
facts are build constants).

### 2.9 MVCC specifics

- Stamps: under offsets the coordinator already reserves the commit stamp
  before durable publication (forward-chain step 2); the store's entries use
  the transaction's shared `CommitRecord`, as in the table build.
- Registration happens in `MvccPrepareGuard::register_in_place_homes` (under
  the domains lock), keyed by `HomeAddressing::home_key_for_object`.
  *As implemented (phase 3):* the store derives the location key at
  registration and keeps its identity index (phase 0 notes), so the MVCC
  code passes identities and needs no `home_key_for_object`.
- No full rebase while a GC E pin is held (step 7 rule 6) and the
  `DRAINED_AT_FULL_REBASE` behaviour are unchanged.
- The two-source composition of 6a/6b (domains vs store, baseline stamps)
  reduces to one source for persistent offset payloads; the domains-baseline
  rules are not exercised by offsets.
- **Snapshot read order (phase 3).** A snapshot read of a word
  (`direct_chain_read::read_selected_direct_request`) first selects the
  record visible at the snapshot: for a singleton chain that is the home if
  its birth (the home's commit outcome, which equals the aux timestamp) is
  at or before the snapshot. Only then is the store asked
  (`Visibility::read_home_version`, under the domains lock that registration
  takes): its version at the snapshot, else the home. A home born after the
  snapshot reads the RAM history only (`Visibility::read_object_history`),
  which holds the object's volatile period before its first promotion, and is
  otherwise "not visible". The birth must come first: the RAM domains hold no
  version of a persistent offset payload, so the first pre-image a chain
  registers is stamped with the coordinator baseline
  (`register_in_place_homes`: the maximum of the baseline, the domains chain
  and the store chain) and covers every snapshot down to the baseline,
  including those older than the object's birth. Asking the store first would hand that pre-image to a snapshot
  older than the object. Model: with that low lower stamp, asking the store
  first violates `PinnedReadCorrect` (`bad_store_first_low_predecessor_undo`)
  and checking the birth first is safe (`safe_low_predecessor_undo`); with an
  exact lower stamp the order does not matter (`redundant_store_first_undo`
  exhausts); a read that never checks the birth is wrong under both schemes
  (`bad_no_birth_check_{undo,redo}`); `witness_invisible_read_*` reach the
  read of a word born after the snapshot.
- **Certification** reads `latest_committed_timestamp`: the newest stamp of
  the domains (none for a persistent offset payload) and of the store's chain.
  A collapsed chain (one committed entry in the home) is released once its
  stamp is at or below the snapshot horizon and no domains chain describes the
  object (`release_collapsed_in_place_chains`). On offsets the second
  condition always holds, so a release (for example after a Redo install)
  drops the chain at once, where the table build keeps it until a full rebase;
  certification then answers the coordinator baseline, which every snapshot at
  or above the horizon reads as "no conflict", the same answer as the
  released stamp.
- **Commit.** The MVCC terminal commit turns the staged in-place updates into
  durable home images once the publications are appended and before any image
  is logged (`finalize_mvcc_home_images`, calling the phase 1 hook
  `HomeAddressing::finalize_home_updates`). Under Redo the draft after-image
  registered at prepare is replaced while still pending
  (`HomeVersionStore::replace_pending_after_image`, same length); no reader
  sees a pending entry, so nothing read the draft.
- **Current reads** of a single-version build that does not exclude a
  committer (`VALIDATED_HOME_READS`, item C) take
  `VersionStore::current_read` over a copy of the home frame, which the store
  validates against its generation; Redo lock-based builds take the
  uninstalled image (phase 2). `read_in_place_home` chooses among these by
  derived constants; the store is consulted only where `HOME_OVERLAY` holds.

### 2.10 Simplifications chosen (correctness over speed)

1. D1: never republish an existing object out of place (no forward chains, no
   out-of-place store registration under offsets).
2. Offset read fast paths are disabled in in-place builds.
3. No in-place compaction on offsets; dead homes are reclaimed by the offset
   control path (`ControlRetire`) and, with the moving feature, mixed chunks by
   the moving epoch only.
4. The moving epoch admits only full quiescence with a drained store and
   retired image bodies; it defers otherwise.
5. In-place + moving epoch is rejected until phase 4.
6. Rule 3 (lock-based CC) is kept; item C may relax it later through the same
   hooks.
7. Recovery abandons an unfinished interleaved cycle (as for table in-place).
8. One home store per region, coarse 64-shard locks, unchanged.

---

## 3. Recovery and GC invariants checked by the model

The model (`tests/transaction_gc_tla/inplace_offset_homes/InPlaceOffsetHomes.tla`)
covers exactly what is new relative to the existing in-place models: physical
words as references and store keys, promotion in the same commit as an
in-place update, location reuse at a higher generation, the moving epoch, and
crashes before and after each of them.

| Invariant | Statement |
|---|---|
| `CurrentReadCorrect` | with no commit in flight, every live object's home word resolves to its own record, a current read (Redo: store first) returns its newest committed value, and every reference word in it resolves to the referenced object's current home |
| `PinnedReadCorrect` | a read at a pin's stamp (MVCC snapshot or GC E pin) returns the committed value at that stamp, through the store keyed by the reader's word |
| `CachedReadFresh` | a cached home read reused after validation is still the newest committed value |
| `StoreKeysAreHomes` | every version-store chain is keyed by a live object's current home word |
| `TypeOK` | types |

Abstractions and non-claims are in the suite README (one writer at a time; the
moving epoch is one step, its own crash points being the existing moving-epoch
model's; recovery's identification of each object's home is the ghost
`homeOf`; one reader pin; one store shard).

---

## 4. Cost model against Zero-offset

Per updated object of record length R (payload plus object header), one
commit, no readers pinned. Zero-offset numbers are from the implementation
(M02 2.3.4, `docs/shisoft/2026-11-11-offset-forward-chain-implementation.md`);
the Undo/Redo columns are the table build's sequences applied to offsets.

| Cost | Zero-offset | Undo-offset | Redo-offset |
|---|---|---|---|
| durable bytes appended | R + 24 (outer) + 64 aux (+16 reserved) + 32 log entry | R + 24 before-image + 32 entry | R + 24 after-image + 32 entry |
| in-place writes | 8-byte forward cell on the predecessor (no flush) | R (home) | R (home, at install) |
| fence groups per object | shared batch: data F/Fe, log F (one batch per commit) | 3 (image, entry, home) | 2 (image, entry) + 1 at install |
| reads from an old alias | walk to the tail (hops; shortening amortises) | 0 hops | 0 hops + store probe |
| snapshot read of an old version | walk back along the chain, mapped bytes | store `Bytes` (RAM) | store `Bytes` (RAM) |
| space for history | superseded records until a control capture retires them; nonmoving GC keeps any chunk holding a version of a live object (measured 2.56× occupancy after repeated updates, `docs/shisoft/2026-11-14-nonmoving-offset-vs-moving-table-gc.md`) | none in records; pre-images in RAM while pinned | none in records; images and redo chunks while pinned or uninstalled |
| GC per cycle | control capture with GCIP1 witnesses (payload CRC), ControlRetire | same path, frame witnesses (no payload hashing) | same, after installs |
| fast read paths | yes | disabled (simplification) | disabled |

Expected shape: Undo/Redo-offset pay more fences per update (as the table
in-place builds do) and lose the cached read fast paths; they gain zero-hop
alias reads, no superseded-record growth, and a cheaper GC (no control
capture). The thesis measurement is the occupancy-versus-update-latency trade,
with the existing counters (`HomeStoreCounters`, `MvccGcSnapshotCounters`,
report `unreclaimed_mixed_*`).

---

## 5. Interface changes: facts, hooks, associated types

Everything below is a trait item or a derived constant. No shared code gains a
`cfg` combination; offset-specific behaviour lives in the `impl Addressing for
PersistentOffset` (offset-gated as today) or in the offset modules that already
type-check in every build.

### 5.1 `Addressing` (facts and associated type)

| Item | Object table | Offset | Change |
|---|---|---|---|
| `MUTABLE_HOMES` | true | **true** | doc: "a published record may be one object's home, whose application frame commits overwrite in place; its outer frame and metadata stay immutable" |
| `SNAPSHOT_HISTORY_IN_RECORDS` | false | true | **renamed `OUT_OF_PLACE_HISTORY_IN_RECORDS`**: "an out-of-place version keeps the previous one as a superseded record that snapshots read". The old name becomes the derived constant of §5.4 |
| `HOMES_RELOCATE_BY_IDENTITY` (new) | true | false | a home can move without rewriting references (in-place compaction allowed) |
| `HOMES_NEED_IN_PLACE_LOG` (new) | false | true | the store must refuse the publication fallback of logs without in-place homes (D1) |
| `type HomeKey: HomeKey` (new) | `ObjectId` | `DirectHomeKey` | version-store key |
| `GC_SELECTION_MAGIC`, `GC_CERTIFICATE_MAGIC`, `GC_CLOSURE_TAG` | unchanged | gain a frame-witness variant chosen by `GC_CERTIFIES_PAYLOAD` (phase 1); the manifest's recovery format code follows, so a Zero-offset store never opens in an in-place build (already guaranteed by the logging bits) | format |

Enum mirrors on `TransactionAddressingMode` for each new fact, pinned by const
asserts, as for `MUTABLE_HOMES` today.

### 5.2 New sub-trait `HomeAddressing: Addressing`

Implemented by both modes; statically dispatched through `SelectedAddressing`.

```rust
pub(crate) trait HomeAddressing: Addressing {
    /// The key of `object`'s home, if it has one (persistent, mapped).
    /// Table: `Some(object)`. Offset: the generation-qualified word of its record.
    fn home_key_for_object(state: &TransactionStateG<Self>, objects: &ObjectTable,
                           object: ObjectId) -> Result<Option<Self::HomeKey>>;
    /// The key a reference word names, for readers that hold only the word.
    /// Table: never called (`None`). Offset: the word itself, normalised.
    fn home_key_for_ref(raw: u64) -> Option<Self::HomeKey>;
    /// Classify one staged write of a committed persistent object: a home
    /// update, or an out-of-place publication. Table: today's rule (out of
    /// place when the commit promotes objects). Offset: always a home update
    /// (D1), encoding promoted targets from the publication plan.
    fn home_update(state: &TransactionStateG<Self>, objects: &ObjectTable, object: ObjectId,
                   payload: &ObjectPayload, plan: Option<&Self::PublicationPlan>)
        -> Result<HomeWrite<Self::HomeKey>>;     // InPlace(ObjectHomeUpdate<K>) | OutOfPlace
    /// Extra identity checks of a validated home overwrite, beyond the shared
    /// header checks. Table: none. Offset: singleton chain (null predecessor,
    /// null cell), aux frame untouched.
    fn validate_home_frame(view: &dyn RegionView, home: &HomeLoc) -> Result<()>;
}
```

`RecoveryAddressing` gains one hook, `home_image_floor(recovered) -> u64`
(table: 0; offset: the selected moving seal's floor, or 0 when copies bump the
record version, §2.8). `CommitAddressing::prepare_commit` is unchanged; the
classification above is called from the shared `commit_object_payloads_with`.

### 5.3 Version store generic over the key

| Item | Change |
|---|---|
| `trait HomeKey: Copy + Eq + Ord + Hash + Debug + Send + Sync + 'static { fn shard(&self) -> usize; }` (new, `T/home_versions.rs`) | implemented for `ObjectId` and `DirectHomeKey` in every build |
| `HomeVersionStore<K: HomeKey>`, `RegionHomeVersions<K>`, `InstallGroup`, `PinSet` | generic over `K`; `ShardState { chains: HashMap<K, ObjChain> }` |
| `VersionStore` hooks (`advance_collected_object`, `current_uninstalled_image`, `snapshot_visible`) | take `K` |
| `ObjectHomeUpdate<K>`, `InPlaceRegistration<K>`, `MvccInPlaceHomes<K>`, `HomeCommit<K>` | carry the key |
| `HomeOverlay<K>` (`T/object_heap.rs`), `EHomeReader<K>` (`T/retained_view.rs`), `InPlaceStore<K>` (`T/mvcc/in_place.rs`) | generic; the offset direct read path calls the same overlay with `home_key_for_ref` |
| `SelectedHomeKey = <SelectedAddressing as Addressing>::HomeKey` | the alias the alias-typed state code uses |

The TLA+ mapping of `inplace_version_store` is unaffected: the key was already
abstract ("object") there. The store's unit tests run for both key types in
every build.

### 5.4 Derived constants (components level, each pinned by a const assert)

| Constant | Definition | Zero-offset value | Readers |
|---|---|---|---|
| `SNAPSHOT_HISTORY_IN_RECORDS` | `OUT_OF_PLACE_HISTORY_IN_RECORDS && !IN_PLACE_OBJECTS` | true (unchanged) | `RECLAIM_NEEDS_QUIESCENCE` (`T/gc_step.rs`) |
| `IN_PLACE_COMPACTION` | `IN_PLACE_OBJECTS && HOMES_RELOCATE_BY_IDENTITY` | false | `PagedPostmark` (skip `InPlaceCompact`) |
| `CONTROL_CAPTURE_RUNS` | `GC_CONTROL_CAPTURE \|\| GC_WITNESSES_SURVIVORS` | true (unchanged) | `advance_paged_postmark` (replaces the `in_place` gate) |
| `OFFSET_CACHED_READS` | `KIND == PersistentOffset && !IN_PLACE_OBJECTS` | true (unchanged) | offset fast read paths |
| `GC_CERTIFIES_PAYLOAD` | `CERTIFIED_COPY_ALLOWED` | true (unchanged) | GCIP1/moving carriers |
| `MOVE_NEEDS_DRAINED_HOMES` | `IN_PLACE_OBJECTS && GC_MOVING_EPOCH` | false | moving-epoch admission |

### 5.5 Compatibility matrix (`T/components/compatibility.rs`)

| Rule | Change |
|---|---|
| 1 (MVCC needs a store that serves snapshots) | none |
| 2 (in-place homes need mutable homes) | text only: "requires an addressing whose homes may be overwritten"; offsets now pass |
| 3 (lock-based CC) | none (item C's business) |
| 4 (interleaved marking needs `SERVES_GC_E_VIEW`) | none |
| 5 (`NonMoving`) | none; outcomes gain rows: Undo/Redo + offsets accepted; + offset-moving RetainedGraph rejected (epoch bootstrapped before marking), Reference accepted |
| **6 (new, phases 1–3)** | `IN_PLACE_OBJECTS && GC_MOVING_EPOCH` rejected ("in-place homes need frame certificates for the offset moving epoch"); removed in phase 4 |
| storage check | `HOMES_NEED_IN_PLACE_LOG && IN_PLACE_OBJECTS` refuses a non-volatile log without in-place homes |

The golden file `compatibility_golden.txt` gains the offset rows.

### 5.6 Why Zero-offset does not slow down

Every new branch reads a constant that is false for Zero (`IN_PLACE_OBJECTS`,
`MOVE_NEEDS_DRAINED_HOMES`, `IN_PLACE_COMPACTION`) or true exactly where Zero
already is (`SNAPSHOT_HISTORY_IN_RECORDS`, `OFFSET_CACHED_READS`,
`GC_CERTIFIES_PAYLOAD`). The version store is `NoVersionStore` for Zero, whose
hooks are empty defaults; the region keeps no store (`for_selected_scheme`
returns `None`), so the overlay probe in the direct read path is an inlined
`None`. The generic store is compiled for Zero today already (audit A6) and
stays unused. Check: the Zero-offset build's disassembly of the direct read
path and `commit_object_payloads_with` is unchanged (`cargo asm` diff), and
the frozen offset read-cost benchmark is rerun (phase 0 exit criterion).

---

## 6. Model results

`tests/transaction_gc_tla/inplace_offset_homes`, TLC 2.19, exhaustive (no
symmetry, no depth bound). Constants: objects `a` (root), `b`, `c`; locations
1–4; generations 0–1 allocatable; 3 commits, 1 crash, 1 moving epoch, 1
reclamation, 1 pin. From `evidence/checks.json` (Java 25, `tla2tools.jar` 2.19,
source hashes recorded there).

| Case | Expected | Result | Distinct states | Counterexample states |
|---|---|---|---:|---:|
| `safe_undo` | all invariants hold | as expected | 10,985,800 | – |
| `safe_redo` | all invariants hold | as expected | 36,829,244 | – |
| `redundant_move_floor_only_redo` | all invariants hold | as expected | 52,469,783 | – |
| `redundant_move_retire_only_redo` | all invariants hold | as expected | 36,829,244 | – |
| `bad_lp_before_publish_undo` | `CurrentReadCorrect` violated | as expected | 528 | 6 |
| `bad_lp_before_publish_redo` | `CurrentReadCorrect` violated | as expected | 311 | 5 |
| `bad_cache_validates_by_cell_undo` | `CachedReadFresh` violated | as expected | 27,747 | 8 |
| `bad_cache_validates_by_cell_redo` | `CachedReadFresh` violated | as expected | 15,410 | 7 |
| `bad_move_replays_old_image_redo` | `CurrentReadCorrect` violated | as expected | 1,891 | 8 |
| `bad_move_undrained_redo` | `CurrentReadCorrect` violated | as expected | 515 | 6 |
| `bad_move_undrained_undo` | `StoreKeysAreHomes` violated | as expected | 614 | 7 |
| `bad_move_with_pin_undo` | `PinnedReadCorrect` violated | as expected | 1,519 | 7 |
| `bad_move_with_pin_redo` | `PinnedReadCorrect` violated | as expected | 1,909 | 6 |
| `bad_reclaim_ignores_pins_undo` | `PinnedReadCorrect` violated | as expected | 54,478 | 15 |
| `bad_reclaim_ignores_pins_redo` | `PinnedReadCorrect` violated | as expected | 115,513 | 14 |
| `witness_reclaim_with_pin_undo` | `NoReclaimWithPin` violated | as expected | 43,776 | 14 |
| `witness_reclaim_with_pin_redo` | `NoReclaimWithPin` violated | as expected | 14,525 | 12 |
| `witness_promote_in_place_undo` | `NoPromoteInPlace` violated | as expected | 210 | 6 |
| `witness_promote_in_place_redo` | `NoPromoteInPlace` violated | as expected | 168 | 5 |
| `witness_location_reuse_undo` | `NoLocationReuse` violated | as expected | 269 | 4 |
| `witness_location_reuse_redo` | `NoLocationReuse` violated | as expected | 255 | 4 |
| `witness_store_read_undo` | `NoStoreRead` violated | as expected | 238 | 6 |
| `witness_store_read_redo` | `NoStoreRead` violated | as expected | 478 | 6 |
| `witness_crash_after_move_undo` | `NoCrashAfterMove` violated | as expected | 907 | 3 |
| `witness_crash_after_move_redo` | `NoCrashAfterMove` violated | as expected | 971 | 3 |

All 25 cases match their expected outcome. Notes on reading them:

- `redundant_move_retire_only_redo` reaches exactly the states of `safe_redo`:
  once image bodies are retired before the move, the floor never changes a
  recovery outcome. `redundant_move_floor_only_redo` reaches more states
  (bodies stay live across the move) and the floor alone keeps recovery
  correct. Both guards are kept (§2.8).
- `bad_move_replays_old_image_redo` needs only one commit (a self-reference
  `a.ref := a`): commit, install, move, crash; recovery replays the pre-move
  image whose word names the retired location.
- `bad_reclaim_ignores_pins_*` are the step-7 snapshot rule with physical
  words: the pinned reader holds the word of an object dead at E, whose
  location is retired at a higher generation.
- `witness_location_reuse_*` reach reuse through an abandoned promotion
  (crash, then a new promotion at the same location); `witness_crash_after_move_*`
  are the shortest move-then-crash runs; the reclaim and store-read witnesses
  show the relaxed step 7 and the store serving pinned reads.
- Safe runs: 27 and 28 levels deep; `safe_redo` generated 633,009,928 states.


---

## 7. Implementation plan

Rule for every commit: the default, `offset`, `offset+mvcc`, `undo`, `redo`,
`undo+mvcc`, `redo+mvcc` builds and their suites stay green; Zero-offset
performance unchanged (§5.6). Cargo work on Selene (Optane) or Genoa (non-PMEM).

| Phase | Content | Exit tests | Effort |
|---|---|---|---|
| 0 | `HomeKey`, generic `HomeVersionStore<K>` and wrappers, `HomeAddressing` with table impl only, new facts and derived constants (offset values set but rule 2 still rejecting), golden file | existing suites; store unit tests for both key types; Zero-offset disassembly diff and read-cost rerun | 1 week |
| 1 | Undo, single-version, offsets: D1 classification and promoted-target encoding, offset `validate_home_frame`, direct read path through the overlay hook, fast paths off, recovery repair on top of the selected control seal, frame witnesses (new magic) and `CONTROL_CAPTURE_RUNS`; flip rule 2 (rule 6 added) | in-place home tests run in the offset build (`in_place_home_tests`, `restart_undo_tests`, `optane_home_recovery_tests`); a promotion+update crash matrix; GC + in-place commits after the seal + reopen (witness still valid); location reuse at a higher generation | 1.75 weeks |
| 2 | Redo, single-version, offsets: overlay in direct reads, install service, image retirement, step-7 rule 7 | redo crash matrix (before/after install, after retirement); delayed install behind an E pin | 0.5 week |
| 3 | MVCC on offsets: store-first snapshot selection with aux birth stamp, certification via `home_key_for_object`, derived `SNAPSHOT_HISTORY_IN_RECORDS`; interleaved RetainedGraph/ParallelSnapshot | `in_place_mvcc_tests` and `mvcc_gc_policy_*` in offset builds; reclamation beside a snapshot at or after E | 1 week |
| 4 | Moving epoch: drained-store and retired-image admission, version-bump (or floor) rule, frame coverage for the moving carriers, remove rule 6 | moving crash matrix with in-place homes (before seal, after seal, after retirement), `bad_move_replays_old_image` as a native regression | 0.75 week |
| 5 | Counters into reports, manuals M00/M02/M03/M04/M06, golden file, measurement against Zero-offset | benchmark smoke | 0.5 week |
| **Total** | | | **~5.5 weeks (range 4.5–7)** |

Smallest useful subset: phases 0–3 without the moving feature, about 4.25
weeks. The estimate is smaller than the table design's 8.5 weeks because the
version store, the commit hooks, step 7 and the TLA+ store rules already exist
and are reused; the new work is the key generalisation, D1, the direct read
hook, the frame witness and the moving epoch. It assumes risks R2–R4 resolve
as expected; R2 can add a week.

### Test plan

1. Store unit tests generic over both keys (retention, install, seqlock,
   counters) in every build.
2. Commit/crash matrices in the offset build for Undo and Redo: crash after
   each of publication, image, home write, commit point, install, image
   retirement; with and without a same-commit promotion; reopen twice.
3. Alias tests: many parents and roots referencing one updated child keep their
   words; reads from every alias see the newest value; no forward cell is ever
   set (assert on the mapped cell after a workload).
4. MVCC: old snapshot across 1, 2, 5 in-place commits; snapshot older than an
   object's birth; certification conflicts on an in-place object.
5. GC: dead homes retired under `ControlRetire`, in-place commits after the
   seal, reopen (frame witnesses still validate); location reuse at a higher generation, stale
   word rejected; interleaved marking with in-place commits between slices
   (lost-object race test from the table build); reclamation beside a snapshot
   at or after E; deferral with an older snapshot.
6. Moving epoch (phase 4): deferral while a snapshot, an E pin, an uninstalled
   image or an unretired image body exists; crash before/after the seal;
   recovery with a pre-move image still in the log.
7. Matrix: `compatibility/tests.rs` and the golden file for the new rows.
8. Zero-offset non-regression: disassembly diff and the offset read-cost
   benchmark.

---

## 8. Open risks

- **R1. Code freeze.** New functionality in November 2026 (memory note
  "Thesis code freeze"). Needs an explicit decision.
- **R2. Frame witness versus every payload check.** The design keeps the
  offset control path and drops the payload from the in-place witness. Every
  place that validates a GCIP1 witness, a carrier or a chain member against
  record bytes (capture, seal installation, reopen, the recovery planner in
  `T/persist/direct_chain_recovery.rs`, `T/direct_gc.rs`) must use the
  frame coverage under in-place builds. Not traced in full; phase 1 starts
  with this inventory. The model abstracts the seal (ghost `homeOf`).
- **R3. Reopen-time validation of moving evidence.** Semantic digests and
  carrier CRCs are validated during the epoch (`validate_epoch`,
  `revalidate_epoch`); whether any reopen path re-validates them against the
  current payload was not established. If one does, it must switch to the
  frame coverage of R2 in phase 4.
- **R4. Fast-path inventory.** Every offset read path that bypasses the CC read
  registration or caches bytes must be behind `OFFSET_CACHED_READS`. The list
  in A9 is from module names; a grep-level inventory is part of phase 1.
- **R5. Promoted-target encoding.** The home after-image must encode reserved
  offsets from the publication plan; if the plan reserves offsets only after
  images are encoded, the commit driver order changes (still before the
  commit point).
- **R6. Item C interplay.** Item C changes rule 3 and the home read; this
  design keeps rule 3 and routes offset reads through the generic hooks.
  Merging order: whichever lands second adapts the hook signatures.
- **R7. Model scope.** One writer, one pin, one shard, atomic moving epoch,
  ghost recovery selection; the store's own rules are checked by the existing
  `inplace_version_store` and `mvcc_snapshot_gc` suites with abstract keys.
- **R8. Weaker corruption detection.** The GCIP1 payload CRC also detects a
  framing-preserving scalar corruption (`T/direct_gc.rs` test). A frame witness
  does not; under in-place schemes a payload is protected only by the media
  (and by the image log while an image is live). This is inherent to mutable
  homes (the table build has the same property) and must be stated with the
  results.

---

## Phase 0 notes (implementation, 2026-11-20)

Branch `feat/inplace-offset-p0-2026-11-20` from `7158d2109c`. Behaviour of
every build that can open storage is unchanged; rule 2 still rejects in-place
homes on offsets (`PersistentOffset::MUTABLE_HOMES = false` until phase 1).

What landed, and where it departs from §5:

- **`HomeKey` and the generic store.** `HomeVersionStore<K: HomeKey = ObjectId>`
  (`T/home_versions.rs`); `SelectedHomeStore` is the region's store, keyed by
  `SelectedHomeKey = <SelectedAddressing as Addressing>::HomeKey`. *Departure:*
  the store's public methods keep taking the object identity, and the store
  derives the key at registration (`HomeKey::for_home(object, &HomeLoc)`) and
  keeps an identity index for keys that are not the identity (only objects with
  a chain are listed). This keeps every call site and the item-C seqlock hooks
  (`generation`, `validate_generation`, `read_home_checked`) signature-stable
  (R6), and avoids an object-table lookup in the MVCC domains for
  certification. Readers that hold only a reference word get key-taking
  methods in phase 1. For identity keys the index is never touched (a
  constant `HomeKey::IDENTITY` branch). For location keys an identity-only
  reader validates against a store-wide counter bumped with every shard
  generation (the chain's shard is unknown before the chain exists).
- **`DirectHomeKey` is the home's data record offset, without the
  generation.** The record locations the runtime holds
  (`PersistentObjectRecordLocation`) carry no block generation. A stale key
  is still harmless: a collected object's chain is forgotten
  (`forget_collected_object`) before `ControlRetire` can retire its chunk, a
  recovery resets the store, and every home write and read checks the record
  identity (logical id, record version). A location-keyed chain refuses to
  follow a moved home (`registration_key`, `relocate_home`): the offset
  equivalent of D1 at the store level.
- **Facts.** `Addressing::OUT_OF_PLACE_HISTORY_IN_RECORDS` (renamed from
  `SNAPSHOT_HISTORY_IN_RECORDS`), `HOMES_RELOCATE_BY_IDENTITY`,
  `HOMES_NEED_IN_PLACE_LOG`, `type HomeKey`, each with its
  `TransactionAddressingMode` mirror and const assert.
- **`HomeAddressing`** has the two hooks phase 0 can wire without changing
  behaviour: `writes_home_in_place(commit_promotes)` (the classification in
  `commit_object_payloads_with` and its MVCC twin; both modes keep the object
  table rule until phase 1 implements D1 for offsets) and
  `validate_home_frame` (called by the shared validated overwrite; no-op in
  both modes until phase 1). `home_key_for_object` / `home_key_for_ref` of §5.2
  are not needed with the store-side index; `home_key_for_ref` returns in
  phase 1 as a key-taking store read.
- **Derived constants** (`T/components/derived.rs`): `SNAPSHOT_HISTORY_IN_RECORDS`
  (read by `RECLAIM_NEEDS_QUIESCENCE`), `IN_PLACE_COMPACTION` (gates
  `InPlaceCompact`), `CONTROL_CAPTURE_RUNS` (replaces the `in_place` gate of the
  control capture), `GC_CERTIFIES_PAYLOAD`, `OFFSET_CACHED_READS`,
  `MOVE_NEEDS_DRAINED_HOMES` (defined and pinned; their readers come in
  phases 1 and 4). Each is pinned to the feature expression it stands for.
- **Not in phase 0:** rule 6 and the `HOMES_NEED_IN_PLACE_LOG` storage check
  land with the rule-2 flip in phase 1, so the golden file is unchanged.

### Phase 0 verification (Genoa, nightly-2026-07-03)

Merged with item C (`6474a0b610`): its validated current read
(`VersionStore::current_read`, `HomeVersionStore::read_current_validated`) is
generic over the key like every other hook, and finds the chain through
`key_of`; the key-generic store tests cover it for both key types.

- **Checks.** `cargo check -p wasmtime --lib --tests` in 31 rows (the 24
  matrix rows, `offset+{undo,redo}{,+mvcc}`, `gc-offset-moving{,+mvcc}`,
  `gc-parallel`) on `6474a0b610` and on this branch: identical exit codes and
  identical warning sets in every row. The three `offset+redo` /
  `offset+*+mvcc` test builds fail identically on both (pre-existing: tests
  call `borrow_current_table_record`, which offset builds lack).
- **Lib suites** (`cargo test -p wasmtime --lib`): 0 failures for none, mvcc,
  offset, offset+mvcc, undo, redo, undo+mvcc, redo+mvcc, gc-parallel.
  `gc-offset-moving`: the same 4 failures as on `6474a0b610`
  (`cxl_failure_commit_previous_event19_reproducer`,
  `cxl_failure_production_commit_cold_recovery`,
  `cxl_failure_production_gc_retirement_cold_recovery`,
  `automatic_gc_pinned_source_defers_reclamation_then_completes`;
  pre-existing), 2727 passed against base's 2723 (the four new store tests).
  Golden file unchanged.
- **Zero machine code** (offset-read-cost harness, release, codegen-units=1,
  so that unrelated partitioning does not move inlining; normalized
  disassembly of every `transaction`/`vm::libcalls`/`vm::memory::tmemory`/
  `store` function): of 4,322 (table) and 4,789 (offset) functions, only
  `ZeroLogging::stage_object_payloads` changes on a commit or read path: LLVM
  now inlines two helpers it called before (`owns_object_write`,
  `persistent_object_pending_publication_from_payload_with_record_version`);
  its call targets are otherwise the same and no store or hook call appears.
  Also changed: the storage-open transition (`reset` of the generic store,
  open path only) and `Arc<HomeVersionStore<..>>::drop_slow` (the type).
  No read-path function differs.
- **Micro-benchmark** (same harness, ABBA rounds of fresh processes pinned to
  one core, median ns per call, 8 rounds; negative = this branch faster):

| Build | offset scalar read | offset alias reads | offset commit (`own_write`) | table scalar | table alias | table commit |
|---|---:|---:|---:|---:|---:|---:|
| CGU=1, tmpfs | −1.3% | −2.9% | −0.8% | +1.1% | −0.3% | +0.6% |
| CGU=16 (harness default), NVMe | +3.8% | +1.2% | −0.7% | −0.4% | +1.3% | +0.8% |
| CGU=16, tmpfs | +4.1% | +5.5% | +0.7% | −1.5% | +1.1% | +1.9% |
| CGU=8, tmpfs | −0.7% | −0.8% | +3.0% | | | |
| CGU=32, tmpfs | −2.4% | −1.1% | −0.7% | | | |
| control: base CGU=8 vs base CGU=16, tmpfs | −1.9% | +0.8% | −3.1% | | | |

  `cold_transactions` (transaction boundaries) is within ±2% everywhere.
  Reading: with identical read-path machine code (CGU=1) and at 8 or 32
  codegen units the branch is as fast or faster; only the 16-unit
  partitioning places the offset read path less favourably (+4–5%), and the
  same source moves by ±3% between partition counts. This is code placement,
  not new work, but it is the default profile's number and is reported as
  such.
- **Decision (coordinator, 2026-11-20).** The 16-unit read delta is accepted
  as code placement on this evidence. The same offset-read-cost A/B is re-run
  on the final code after phase 5; if the default-profile delta is still
  above 3% then, a fix is sought.

### Phase 0 after merging consolidation `c211aad50b` (items D, E)

Item D made the object table witness survivors too (`GC_WITNESSES_SURVIVORS`
true for both modes) and added `GC_COPIES_SURVIVORS` and `GC_CHAIN_MEMBERS`.
Two of phase 0's facts were the same properties and are folded into D's:

- `HOMES_RELOCATE_BY_IDENTITY` is `GC_COPIES_SURVIVORS` (a mode can move a
  survivor by copying while references stay valid): removed;
  `IN_PLACE_COMPACTION = IN_PLACE_OBJECTS && GC_COPIES_SURVIVORS`.
- `HOMES_NEED_IN_PLACE_LOG` follows from `OUT_OF_PLACE_HISTORY_IN_RECORDS`
  (an out-of-place version would become a chain record): now a derived
  constant, `IN_PLACE_OBJECTS && OUT_OF_PLACE_HISTORY_IN_RECORDS`.
- `OUT_OF_PLACE_HISTORY_IN_RECORDS` stays (its reader is visibility, step
  7), pinned equal to `GC_CHAIN_MEMBERS` (the same physical chains, read by
  the GC format).
- `CONTROL_CAPTURE_RUNS` was `GC_CONTROL_CAPTURE || GC_WITNESSES_SURVIVORS`;
  with the table witnessing that would start a capture in object-table
  Undo/Redo stores (its pin caught it). It is now
  `GC_CONTROL_CAPTURE || GC_CHAIN_MEMBERS`: the capture is Zero's recovery
  baseline, and offsets need its topology seal before dead bodies retire;
  under in-place homes offsets witness only (`GC_COPIES_SURVIVORS` false), so
  `survivor_proof` is a witness, whose payload coverage phase 1 narrows to
  the frame (`GC_CERTIFIES_PAYLOAD`).
- §5.1's `HOMES_RELOCATE_BY_IDENTITY` and `HOMES_NEED_IN_PLACE_LOG` rows, and
  the phase 0 notes above that list them as addressing facts, are superseded
  by this list.

---

## Phase 1 notes (implementation, 2026-11-20): Undo, single-version, on offsets

Scope: Undo with single-version visibility and lock-based reads on
persistent offsets; Redo (phase 2), MVCC (phase 3) and the moving epoch
(phase 4) stay rejected.

What landed:

- **D1.** `PersistentOffset::writes_home_in_place` is true: every committed
  write of a persistent object becomes an `ObjectHomeUpdate`, a promotion
  commit included. `ObjectTable::object_home_update` takes the commit's
  pending promotions, so the staged after-image may reference them; it is
  still the draft encoding (references as identities).
- **Home after-images** (new hook, not in §5.2):
  `HomeAddressing::finalize_home_updates`, called by the single-version
  commit driver after the publications are appended and before any image is
  logged. The object table does nothing. Offsets
  (`TransactionState::finalize_direct_home_images`,
  `persist::direct_graph::durable_home_image`) keep the home's object and
  array headers and turn each reference slot into the durable direct slot:
  the word of a record this commit published (`direct_publication_targets`)
  or of the target's home (`direct_persistent_reference_for_object`). The
  publications are durable before the images, which carry the commit point,
  so a home never names a promoted record that may be lost (tests below).
- **`validate_home_frame`** (offsets, `persist::validate_direct_home_frame`):
  the record carries the chain flag, its offset version metadata names no
  predecessor and its forward cell is null, checked on every home overwrite,
  repairs included.
- **Facts and rules.** `PersistentOffset::MUTABLE_HOMES = true` (and its
  mirror). Rule 7 (`validate`, phased): on an addressing whose out-of-place
  versions are chain records, in-place homes need `!HOMES_AFTER_COMMIT`,
  single-version visibility and `READS_EXCLUDE_COMMITTER`. Rule 6
  (`validate_moving_epoch`, per GC call): in-place homes refuse a collector
  with offset relocation under `GC_MOVING_EPOCH`. *Departure:* rule 6 is per
  GC call, not at setup, because the logging table of the golden file is
  build-independent and `GC_MOVING_EPOCH` is a build feature; in an
  offset-moving Undo build storage opens and Reference collects, and the
  collectors that would run the epoch are refused.
- **Interleaved marking is admitted** (*departure*: planned for phase 3).
  With the store's identity index the marker's E reads through the
  location-keyed store work unchanged: the in-place GC suite (the lost-object
  race, a marker reading homes, crash mid-marking, resumed closing, abandoned
  cycles) and the interleaved durable-GC suites pass in the offset Undo build.
- **Frame-only GC proofs.** `GC_CERTIFIES_PAYLOAD` is now
  `!(IN_PLACE_OBJECTS && CONTROL_CAPTURE_RUNS)` (*departure*: was
  `CERTIFIED_COPY_ALLOWED`): object-table in-place stores certify no home, so
  they keep full checksums. Where it is false, `GcObjectValidation` and the
  chain-member checkpoint (`ChainMember::capture`) leave the object frame
  after the object header out of the CRC (`gc_uncertified_payload`,
  `gc_certify_bytes`; `gc_record_checksum` for fixtures). Tests that relied on
  payload corruption being caught now state the frame-only property in
  in-place offset builds (risk R8).
- **Reads.** `try_managed_direct_read` returns `Unavailable` when
  `OFFSET_CACHED_READS` is false: every offset read takes the checked path
  (read permission, version validation, mapped bytes).
- **Fallback refused.** `commit_object_payloads_into_with_homes` fails on a
  durable log without in-place homes when `HOMES_NEED_IN_PLACE_LOG`.
- **Compile fix.** `ObjectTable::borrow_current_table_record` is compiled in
  every build, so the offset in-place test builds compile.
- **Tests.** New in `in_place_home_tests`: a promotion and a home update in
  one commit (home kept under D1, values across reopens) and the same commit
  under every flush/fence cut with unflushed writes dropped. The existing
  in-place suites (object update cuts with and without restart, object and
  memory atomicity, in-place GC including NonMoving with in-place commits
  after the seal and reopens) run in the offset Undo build. Tests of
  compaction (`IN_PLACE_COMPACTION`), of the managed caches
  (`OFFSET_CACHED_READS`) and of superseded Zero copies are skipped there by
  their facts; the NonMoving tests take an offset branch (no compaction, the
  home stays).
- **Integration tests.** `transaction_offset_refs` takes an in-place branch
  (the home is overwritten in place; under Zero the superseded version
  stays).
- **Recovery.** No change was needed: home repair and the offset recovery
  planner handle singleton chains (R2 is closed for phase 1 by the cut tests
  and the GC + in-place commit + reopen tests; the moving-epoch half of R2/R3
  stays with phase 4).

## Phase 2 notes (implementation, 2026-11-20): Redo, single-version, on offsets

Scope: Redo with single-version visibility and lock-based reads on
persistent offsets. MVCC (phase 3) and the moving epoch (phase 4) stay
rejected.

What landed:

- **Rule 7.** The `HOMES_AFTER_COMMIT` gate is gone: on offsets rule 7 now
  admits Undo and Redo, single-version, with reads that exclude a committer.
  The golden file records the changed answers; it gained the section of
  offsets + Redo + `transaction-gc-parallel` (26 sections).
- **Current reads consult the store first** (§2.6). The three checked offset
  reads (`read_direct_reference_value`, `read_payload_from_direct_reference`,
  which a staged write copies from via `prepare_direct_write_source`, and
  `read_direct_array_len`) share `read_selected_direct_request`. Where
  `VersionStore::CURRENT_IN_STORE` holds it asks
  `VersionStore::current_uninstalled_image` with the object's identity and
  the selected home's record offset (the store maps the identity to the
  location key) and, on a hit, projects the request from the image
  (`DirectUserRecord::read_image`: same object and array headers as the
  home, same projection, same slot decoder). Other builds get `None` from a
  fact-gated accessor (`current_image_store`), so their reads keep no store.
  The image is already the durable encoding (phase 1 finalizes home images
  before they are logged and registered), so its reference slots are direct
  words, a record the same commit promoted included.
- **Installs** need no new code: the install service writes through the
  Store's sink (`overwrite_object_home`), which runs
  `HomeAddressing::validate_home_frame` on offset homes, and image chunks
  retire through `DeferredRedoRetirement` as in the table build.
- **Image log role of the control protocol** (*new*, not in §2.7). Offset
  builds run the control capture; its inventory, append policy, control
  reservation and control retirement treated the linear data role as the
  undo stream (`0x8000_0000`, `LinearUndo`) and refused role 3, so Redo image
  chunks failed GC ("control reservation data frontier is stale",
  "unsupported append data role"). New scheme fact
  `LoggingScheme::IMAGE_LOG` (the data stream every image is appended to:
  `TMemoryUndo` for Zero and Undo, `RedoImage` for Redo; pinned against
  `ACCEPTS_REDO_RECORDS`) and its derived `logging::IMAGE_LOG_STREAM_TAG`,
  `IMAGE_LOG_BLOCK_KIND` and `UNUSED_IMAGE_LOG_ROLE` replace those
  constants. A region holds image chunks of one kind only, so the captured
  "undo" floors mean the scheme's image log; no durable format changes, and
  for Zero and Undo every constant is the one the code used before.
- **Install before the control seal** (*new*, step 7 rule "install before
  reclaim" applied to the seal). Recovery replays only log entries after the
  selected seal's cut (`control_activation`: discharged streams are skipped,
  replay starts at the plan cursor), so a committed image whose entry lies
  before the cut and whose home is not installed would be lost by a crash
  after the seal. Every `PagedPostmark::Control` slice of a delayed-install
  build therefore first services the installs the cycle's E pin held (the
  pin ended at `Finalized`; nothing else holds one back single-version) and
  fails ("a control seal requires every committed in-place image installed")
  if an image is still uninstalled. No commit runs during a slice.
- **Tests.** `in_place_offset_tests` (the D1 tests) now runs under Undo and
  Redo; its new submodule `in_place_offset_tests::redo` (Redo only): reads
  and staged single-field writes under a pin see the uninstalled image
  (fields, payload copy, array element and length), installs and a reopen keep
  the values; an uninstalled root image names the record its commit promoted,
  and a crash before the install replays it into the same singleton home; a
  commit during interleaved marking is installed by the cycle before its
  seal, and a reopen keeps it; an extra pin makes the seal refuse, and the
  same cycle resumes and seals once the image is installed. The existing
  Redo home-store suite (`in_place_home_tests::redo_home_store`: install at
  commit, abort, pinned reads, superseded images, the E version, crash before
  and after install, failed install, reopen) and the in-place GC suites run
  in the offset Redo build unchanged.
- **Fixtures.** Control-protocol fixtures that used the linear data role
  (`append_policy` tests, a birth test) take `IMAGE_LOG_STREAM_TAG` and an
  image record of the build's scheme
  (`TMemory::encode_selected_image_data_record_for_test`); in Zero and Undo
  builds they are the same fixtures. Three recovery tests about undo records
  under a selected append policy return early where the image log is the
  Redo stream (that build never writes an undo record; its append policy
  refuses the role).

### Phase 2 verification (2026-11-20)

- Check rows (Genoa, `cargo check -p wasmtime --lib --tests`, all 31 rows):
  rc=0 for base `f15382354e` and for phase 2, with identical warning sets.
- Lib suites (Genoa): none 2470, mvcc 2619, offset 2712, offset+mvcc 2887,
  undo 2466, redo 2468, undo+mvcc 2638, redo+mvcc 2632, parallel 2474,
  gcmoving 2748, offset+undo 2716, offset+redo 2722, offset+undo+parallel
  2724, offset+redo+parallel 2731 passed; 0 failed in every row.
- Root integration, every `tests/transaction_*.rs` with Kotlin (Selene,
  default toolchain, `--features transaction-address-offset,wasmtime/<scheme>`):
  offset+undo 112 passed, offset+redo 112 passed, 0 failed. The phase 1 fix
  `2ab415cd05` alone: offset+undo 112 passed (before it, 109 passed and 3
  failed). The Genoa integration script passed the root `transaction-address-offset`
  feature with a `wasmtime/` prefix, so the offset-gated root test binaries
  held no tests there; that is why phase 1 missed the three failures, and
  the Selene full set is now the integration check.
- Zero machine code (CGU=1 harness builds, normalized disassembly of every
  `transaction` function): offset harness 2904 functions, 2 differ:
  `compatibility::validate` (rule 7, setup only) and
  `direct_chain_read::read_selected_direct_request` (the checked offset read
  that the managed path falls back to). Its diff is a reordering of the same
  stack moves plus padding: no added branch, call or load, and no store
  access (`current_image_store` is `None` by a constant). Table harness 2443
  functions, only `compatibility::validate` differs. The managed and borrowed
  offset reads, the commit and the GC paths are unchanged.
- Feature-gate lines (`feature = "transaction-…"`): 2135 → 2137, both on test
  module declarations (`in_place_offset_tests` now `any(undo, redo)`, and
  `mod redo`); shared code +0.

## Phase 3 notes (implementation, 2026-11-20): MVCC and validated reads on offsets

Scope: Undo and Redo on persistent offsets under MVCC, and single-version
under the policies whose reads do not exclude a committer (optimistic
validation, timestamp ordering; item C's validated read). The moving epoch
(phase 4) stays refused (rule 6).

What landed:

- **Rule 7 retired.** Offsets admit in-place homes under every visibility
  and policy that rules 1–6 admit. The golden file records the changed
  answers (below).
- **Snapshot reads** (§2.9): `read_selected_direct_request` selects the
  record visible at the snapshot (the home's birth is checked first), then
  `read_in_place_home` (`T/state/direct_chain_read.rs`) asks the store where
  `HOME_OVERLAY` holds: MVCC (`SNAPSHOT_PINS_VERSION_STORE`) through
  `Visibility::read_home_version`; single-version reads that do not exclude a
  committer (`VALIDATED_HOME_READS`) through `VersionStore::current_read` over
  a frame copy (`DirectUserRecord::frame_bytes`); lock-based Redo through
  `current_uninstalled_image` (phase 2). A home born after the snapshot reads
  the RAM history only (`Visibility::read_object_history`). The fact-gated
  accessor `current_image_store` now reads `HOME_OVERLAY` (was
  `CURRENT_IN_STORE`), so Zero still keeps no store on its read path.
- **New `Visibility` methods** (*departure*: not in §5): `read_home_version`
  (MVCC: the store under the domains lock; single-version: the home) and
  `read_object_history` (MVCC: the domains chain only; single-version:
  none). The table build does not call them; its object heap keeps
  `InPlaceStore::select`.
- **MVCC commit.** `finalize_mvcc_home_images` (`vm/libcalls/mvcc_commit_sequence.rs`)
  calls `HomeAddressing::finalize_home_updates` once, after the
  publications and before any image is logged (`MvccInPlaceHomes::finalized`).
  Redo replaces the draft after-image it registered at prepare
  (`HomeVersionStore::replace_pending_after_image`: same commit, still
  pending, same length).
- **Install before the seal under MVCC** (`T/state.rs`, §2.7): under a trace
  admission a control slice installs what the pins allow
  (`prepare_gc_reclaim`) and returns blocked while an image is uninstalled;
  single-version keeps the phase 2 error.
- **No new derived constant, fact or hook in shared code**; the feature-gate
  count rises by 2, both test `mod` lines.

Departures and findings:

- **D1 makes five table-build test premises impossible**, which take a fact
  branch (`in_place_mvcc_tests::promotion_commits_stay_in_place`, i.e.
  `HomeAddressing::writes_home_in_place(true)`) and assert the offset
  property on the same schedule instead:
  `a_full_rebase_after_an_out_of_place_commit_keeps_the_newest_version`,
  `the_gc_marker_reads_the_e_version_after_an_out_of_place_commit`,
  `a_new_domains_baseline_does_not_hide_an_older_in_place_version`,
  `a_full_admission_under_a_gc_e_pin_does_not_lose_a_live_object` (the
  promotion commit keeps the home; the newest version, the E version and the
  snapshot's version are still the ones the test asserts);
  `the_marker_reads_the_e_record_when_the_store_chain_starts_after_e` (a
  store chain cannot start after E for an object live at E: its home was
  born at or before E and every later version is in the store; the branch
  asserts the store answers E with the seed).
  `in_place_mvcc_redo_tests::out_of_place_publication_over_an_uninstalled_image_then_abort`
  (no dead image exists under D1; see the defect below).
- **The RAM domains hold no history of a persistent offset payload.** Three
  assertions about it take an offset branch:
  `a_snapshot_older_than_the_object_sees_no_version_after_an_in_place_update`
  (the table helper `mvcc_read` asks the domains, which on offsets cannot
  know the birth; on offsets the test returns, and the same schedule through
  the Store's direct read, which checks the birth, is the new
  `in_place_offset_tests::mvcc::a_snapshot_older_than_the_object_never_reads_its_pre_image`),
  `pre_images_drop_when_the_snapshot_ends_and_chains_at_the_rebase`
  (a collapsed chain is released at once, §2.9; the branch also checks a
  certification conflict after the release) and
  `snapshot_gc::interleaved_gc_completes_under_overlapping_snapshots` (the
  collected garbage had no RAM history to drop, and no store chain).
- **Offsets quarantine the whole region** after a publication whose outcome
  needs recovery (`BoundPublication::mark_recovery_required`, pre-existing
  offset behaviour), which an Undo failure after a home write is: other
  Stores' transactions fail until a reopen. Two item C tests assumed only the
  failing Store stops (`in_place_occ_tests::a_reader_of_a_failed_writer_commits_the_committed_version`,
  `concurrent_readers_never_commit_a_torn_or_uncommitted_home`) and take a
  `REGION_QUARANTINE` branch. The second one spun forever instead of failing
  when a reader thread ended with an error; it now stops waiting and reports
  the reader's error. M02 2.3.5 states the region-wide quarantine.
- **The MVCC terminal commit restores Undo homes in-process.**
  `tests/transaction_offset_forward_chain.rs`
  `durable_aborted_member_can_be_traversed_by_a_later_live_commit` expected
  every Undo failure after a home write to quarantine the Store; under MVCC
  the terminal commit restores the homes and flips the entries (M02 2.3.6
  step 4), so the failure is an in-process abort. `homes_before_commit` now
  reads the compiled visibility (single-version only), and M02 2.3.5 says so.
- **Defect found, not fixed (pre-existing, Zero offsets too).** Under MVCC
  on offsets, after a commit that durably published a promoted object fails
  before its commit point, promoting the *same* object again in the same
  Store fails with "direct append predecessor is not the certified tail;
  durable publication outcome requires recovery": the direct-chain registry
  keeps the aborted record as the object's tail
  (`DirectChain::register_object_members`, `T/direct_chain.rs`), while the new
  publication of a still-volatile object names no predecessor
  (`prepare_direct_chain_plan`). Reproduced on the checkpoint `3bd18d4429`
  (no Zero commit-path change since `15cb77477d`) in Zero offsets + MVCC and
  offsets + Redo + MVCC (a probe test: seed, make an
  object volatile, fail `AfterDurablePublication` on a commit that promotes
  it, promote it again); the object table build passes. A fix changes the
  Zero commit path, so it is left for a separate decision; the Redo D1
  branch of the test above promotes a fresh object, and M00 and M02 list the
  defect.
- **Timestamp ordering starves a guest writer on offsets (decided in
  phase 3b: accepted as a known liveness limit).**
  `in_place_occ_tests::concurrent_readers_never_commit_a_torn_or_uncommitted_home`
  never finished under `transaction-cc-timestamp-ordering` with offsets and
  Undo or Redo (no result after 25 minutes; the object-table rows finish in
  under a second with about 20 conflicts per writer round). Instrumented
  runs: writer A (a guest `set` in the main Store) took 1,642 and 2,700
  attempts for its first rounds, or never committed round 1 in 200,000
  attempts (mean attempt 137 µs, debug build), while the three host readers
  cycled every 60–85 µs; with the readers paused it committed every round at
  the first attempt. Each reader records a newer read timestamp on the object,
  and a writer older than the newest reader is refused; timestamp ordering has
  no aging, so a writer whose begin-to-write window is longer than the
  readers' spacing can lose forever. Values stay correct (no torn or
  uncommitted read was observed); this is liveness. The test now fails with
  "writer … starved" after 100,000 conflicts in one round instead of
  hanging. Decision (phase 3b): basic timestamp ordering keeps no aging, and
  writer starvation is accepted as its liveness limit (M01 1.11 item 12).
  The new fact `ConcurrencyControl::READS_REFUSE_OLDER_WRITERS` (true only
  for timestamp ordering, mirrored on `TransactionConcurrencyPolicy` and
  pinned by a const assert) states it, and the test spaces each reader's
  reads by 1 ms under it; the 100,000-conflict bound stays as the guard, and
  the safety assertions (untorn, committed, never a failed commit's value)
  are unchanged.
- **Integration rows for non-default policies cannot be built at the root.**
  The root crate's dev-dependency on `wasmtime` enables its default features,
  which include `transaction-cc-lockbased`, so `--no-default-features` with
  another policy fails with "select exactly one transaction
  concurrency-control feature". The policy rows are covered by the lib
  suites only.
- **Install before the seal keeps the region closed.** Post-mark steps are
  exclusive, so while a Redo seal waits for a snapshot that holds an image,
  no transaction enters (§2.7).

Tests added (`in_place_offset_tests::mvcc`, `#[cfg(feature =
"transaction-mvcc")]` on its `mod` line; its `redo` submodule has
`#[cfg(feature = "transaction-logging-redo")]`):

- `every_alias_reads_the_snapshot_version_of_one_home`: snapshots of three
  ages read a child through both parents' words after in-place commits; no
  home moves, every record stays a singleton chain, a reopen agrees.
- `a_snapshot_older_than_the_object_never_reads_its_pre_image`: before and
  after an in-place update a snapshot older than the object sees nothing
  (the update's pre-image is stamped with the baseline, so only the birth
  check rules it out); snapshots at and after the creation read their
  versions.
- `a_promotion_commit_under_a_snapshot_keeps_the_home_and_hides_the_child`:
  the older snapshot reads the root's pre-image; given the promoted child's
  word it does not see the child (born after it), a newer snapshot does.
- `reclamation_runs_beside_a_snapshot_at_or_after_e`: the cycle completes,
  with no deferred step, beside a snapshot at or after E; the garbage goes;
  the store keeps the snapshot's version across a later commit.
- `redo::a_control_seal_waits_for_the_installs_a_snapshot_holds`: a commit
  under a snapshot during marking keeps the cycle at `Control` (every call
  incomplete, no transaction admitted) until the snapshot ends; then it
  completes and a reopen keeps the value.

Model (TLC 2.19, local; `evidence/checks.json`): 32 cases, all as expected.
`safe_undo` 16,385,056 and `safe_redo` 47,513,922 distinct states;
`safe_low_predecessor_undo` 18,392,044; `redundant_store_first_undo`
16,385,056; `redundant_move_floor_only_redo` 66,953,563;
`redundant_move_retire_only_redo` 47,513,922; the new controls
`bad_no_birth_check_undo`/`_redo` and `bad_store_first_low_predecessor_undo`
violate `PinnedReadCorrect` (8, 7 and 11 states); `witness_invisible_read_*`
are reachable. §6 lists the phase-0 model (25 cases); the phase 3 model adds
the birth stamps, the alias read action and the three bug flags.

### Phase 3 verification (2026-11-20)

Base `03bb07d55c` (main line), work `2874dda07a` (the code commit of phase 3).

- Check rows (Genoa, `cargo check -p wasmtime --lib --tests`, all 31 rows):
  rc=0 on base and on the work tree, with identical warning sets in every
  row.
- Lib suites (Genoa, `cargo test -p wasmtime --lib`), passed / failed:
  none 2470/0, mvcc 2619/0, offset 2712/0, offset+mvcc 2887/0, undo 2466/0,
  redo 2468/0, undo+mvcc 2638/0, redo+mvcc 2632/0, parallel 2474/0,
  gcmoving 2748/0, offset+undo 2716/0, offset+redo 2722/0,
  offset+undo+parallel 2724/0, offset+redo+parallel 2731/0; new rows:
  offset+undo+mvcc 2918/0, offset+redo+mvcc 2917/0,
  optimistic-validation+offset+undo 2693/0, optimistic-validation+offset+redo
  2699/0, timestamp-ordering+offset+undo 2690/1 and
  timestamp-ordering+offset+redo 2696/1 (the one failure in each is the open
  starvation finding above: "writer A starved in round 10" and "… round 21",
  100,000 conflicts).
- Root integration, every `tests/transaction_*.rs` with Kotlin (Selene,
  default toolchain, `--features transaction-address-offset,wasmtime/<scheme>[,transaction-mvcc]`):
  offset+undo+mvcc 115 passed, offset+redo+mvcc 115 passed (before the
  forward-chain test branch: 114 passed, 1 failed), and the phase 2 rows
  again: offset+undo 112, offset+redo 112, offset (Zero) 112, 0 failed.
  Run on `269e17cad6`, whose code differs from `2874dda07a` only by the
  `HOME_OVERLAY` guards of `read_selected_direct_request` (no behaviour
  change: `homes` is `Some` only where `HOME_OVERLAY` holds) and the golden
  file. The optimistic and timestamp-ordering rows cannot be built at the
  root (see above).
- Zero machine code (CGU=1 harness builds, normalized disassembly of every
  `transaction`/`vm::libcalls`/`vm::memory::tmemory`/`store` function):
  offset harness 4,806 functions, table harness 4,331; in both only
  `TransactionComponentConfig::validate` differs, with
  `compatibility::validate` (rule 7 removed, setup only) now inlined into
  it, plus the drop glue `anyhow::error::object_drop_front` of a GC-heap
  growth error appearing (offset) or disappearing (table) as a separate
  symbol. No commit, read or GC path function differs. A first build
  without the `HOME_OVERLAY` guards changed four offset read functions
  (`read_selected_direct_request`, its two callers and `transaction_tarray_len`):
  the store branches took a runtime `Option` there; the guards make them
  compile out for Zero.
- Golden file: regenerated from all 26 recorded builds; 144 `logging|` lines
  and 28 lines of the two offset MVCC sections change from the rule-7
  refusals ("… not supported yet: MVCC over in-place homes (phase 3)", "…:
  reads that do not exclude a committer (…)") to the other rules' answers
  (`ok` for the logging lines; the sections' usual collector and
  `max_slices` answers).
- Model: 32 TLC cases, all as expected (above).
- Feature-gate lines: 2137 → 2139, both test `mod` lines
  (`in_place_offset_tests::mvcc`, `in_place_offset_tests::mvcc::redo`);
  shared code +0.

## Phase 3b notes (2026-11-20): timestamp-ordering starvation, re-promotion defect

**Timestamp ordering: writer starvation accepted.** Basic timestamp ordering
keeps no aging, so a writer whose begin-to-write window is longer than the
spacing of other transactions' reads of the same granule can be refused on
every restart (Phase 3 notes). This is now a stated liveness limit (M01 1.11
item 12, M00 0.5), carried by a new fact:

- `ConcurrencyControl::READS_REFUSE_OLDER_WRITERS` (default `false`;
  `TimestampOrdering` states `true`), forwarded by `ConcurrencyControlState`,
  mirrored on `TransactionConcurrencyPolicy::reads_refuse_older_writers` and
  pinned to the selected type by the const assert block of
  `concurrency/mod.rs` (no feature gate). Only tests read it; no runtime
  path, so no machine code changes.
- `in_place_occ_tests::concurrent_readers_never_commit_a_torn_or_uncommitted_home`
  spaces each reader's reads by `READER_SPACING` (1 ms under the fact, zero
  otherwise). The 100,000-conflict bound per writer round and every safety
  assertion stay. With the readers spaced the timestamp-ordering rows reach
  the failure phase, and under Undo on offsets (`REGION_QUARANTINE`) a reader
  can then stop at the mutation check of a read it was already admitted to,
  whose message is "durable persistent GC must finish before mutation"
  (`ensure_durable_gc_mutation_allowed`; the same closed user admission as
  "must be resumed before mutation"). The test accepts both.

**Re-promotion after a failed promotion (MVCC on offsets): root cause; fix
blocked on a design decision.** Probe (seed a root; make an object volatile;
fail `AfterDurablePublication` on a commit that writes the root and promotes
the object; promote it again; reopen), on `b933c52ef2`:

| Build | second promotion | reopen after the first failure only | reopen after the second attempt |
|---|---|---|---|
| offset + MVCC (Zero) | refused, "not the certified tail" | ok | "forked chain: multiple physical roots for one object" |
| offset + Undo + MVCC | same | ok | same |
| offset + Redo + MVCC | same | ok | same |
| MVCC (object table) | commits | ok | ok |

Cause, in three parts:

1. The failed commit's birth record `R1` of object `X` is durable and
   registered (`register_object_members`, ordinal 1); the MVCC terminal
   commit aborts its outcome in-process, and the registry keeps `R1` as
   `X`'s tail (aborted members stay: snapshot walks and later appends of an
   existing object pass through them).
2. `X` is still volatile, so the next promotion finds no record source and
   names no predecessor (`prepare_direct_chain_plan`); its birth record `R2`
   is written durably and only then refused by the registry's tail check
   (`install_direct_chain_members` runs after the publication), which
   quarantines the Store.
3. Recovery keeps uncommitted application bodies as current chain members
   (`uncovered_application_body`: unsealed, not committed), so `R1` and `R2`
   are two roots of `X` and `direct_chain_recovery` refuses the region.

Single-version builds do not reach it: a failure after a durable publication
requires recovery there before anything else commits.

Options (each needs a decision; none is taken):

- **A. Chain the new birth after the aborted one.** The Store remembers the
  aborted births of its own volatile objects (abort branch of
  `finish_direct_chain_outcome`) and `prepare_direct_chain_plan` names `R1`
  as `R2`'s predecessor. This is how an existing object already appends
  after an aborted version, and recovery accepts it (one root, aborted
  prefix). Zero commit path: one lookup in an (almost always empty) map per
  promoted object. **Breaks D1 for Undo/Redo:** `R2` is a home with a
  predecessor and `R1` gets a forward cell, which
  `validate_direct_home_frame` refuses; in-place GC runs no control capture,
  so it could not retire `R1` without leaving `R2`'s predecessor dangling.
  So A alone fixes Zero only; homes would need D1 relaxed ("a home's
  predecessors are uncommitted") plus GC and model work.
- **B. An aborted birth is garbage, not history.** On the in-process abort
  the registry forgets the aborted births whose object has no committed
  member (the abort branch only), the re-promotion is a new root again, and
  recovery drops an uncommitted root without successor when its object has
  another root (`direct_chain_recovery.rs` and
  `DirectChain::prepare_recovered_state`), with the checkpoint paths
  (`prepare_checkpoint`) checked against it. Uniform across Zero, Undo and
  Redo; D1 holds; the Zero commit path is unchanged (abort branch only), but
  it changes a recovery invariant ("one physical root per object") and wants
  an aborted-promotion action in the TLA+ model (§3) before code.
- **C. Fail closed early (stopgap).** The Store remembers its aborted
  births (abort branch, as in A) and `prepare_direct_chain_plan` refuses a
  promotion of such an object before anything is written, with an error
  that leaves the Store and the region usable, so the log never holds two
  roots. The object stays volatile and cannot be promoted in this Store
  (after a reopen it no longer exists). Smallest change; it removes the
  unrecoverable region but keeps the liveness defect; the Zero commit path
  gains one check of an almost always empty Store-local map per promoted
  object, to be measured.

Recommendation: C now (it closes the durability hole with a small, measured
change), B after the freeze if the thesis needs re-promotion to work.
**Decision: B** (correctness first, and the freeze leaves time); see the
Phase 3c notes.

### Phase 3b verification (2026-11-20)

Code commit of phase 3b against `01daa1c902`; the re-promotion fix is not
in it.

- Lib suites (Genoa, `cargo test -p wasmtime --lib`), passed / failed:
  none 2470/0, mvcc 2619/0, offset 2712/0, offset+mvcc 2887/0, offset+undo
  2716/0, offset+redo 2722/0, offset+undo+mvcc 2918/0, offset+redo+mvcc
  2917/0, timestamp-ordering+offset+undo 2691/0,
  timestamp-ordering+offset+redo 2697/0, optimistic-validation+offset+undo
  2693/0, optimistic-validation+offset+redo 2699/0.
- `concurrent_readers_never_commit_a_torn_or_uncommitted_home` alone, 20
  runs in each of the four policy rows (timestamp ordering and optimistic
  validation, offsets, Undo and Redo): 80/80 passed. Before the reader
  stop message was widened, 8 of 15 timestamp-ordering + Undo runs failed on
  it ("must finish before mutation"); the timestamp-ordering rows now take
  about 1,000 writer conflicts per run of 150 writer rounds.
- Root integration, every `tests/transaction_*.rs` with Kotlin (Selene):
  offset 112 passed, offset+mvcc 115, offset+redo+mvcc 115, 0 failed
  (`--features transaction-address-offset[,wasmtime/transaction-logging-redo][,transaction-mvcc]`;
  the root feature `transaction-mvcc` is needed: with `wasmtime/transaction-mvcc`
  the three root-gated MVCC tests compile out and a row passes 112).
- Machine code: no runtime path changed (the new fact is read only by a
  test; the mirror `const fn` is called only by a const assert), so no
  disassembly diff or benchmark was run.
- Feature-gate lines: 2139 → 2139.

## Phase 3c notes (2026-11-20): rule B, an aborted birth is garbage

Decision (Phase 3b, option B): the durable birth record of a promotion that
never reached its commit point is garbage, not history. No committed record
names it (a parent version naming it is in the same aborted publication; an
Undo home that named it is restored; a Redo image of it is dropped), and no
alias routes through it (local handles are relocated only after a commit
point, `publish_direct_reference_relocation_admitted`). Model first:
`tests/transaction_gc_tla/aborted_births` (below).

The rule, in three places:

1. **In-process abort** (`DirectChain::forget_aborted_births`, called from
   `abort_direct_chain_outcome`, `T/state/direct_refs.rs`, i.e. the
   `Addressing::abort_outcome` hook, which the MVCC pre-decision failure
   (`finish_mvcc_pre_decision_failure`) now calls instead of `finish_outcome`;
   the commit path's `finish_direct_chain_outcome` is unchanged):
   every member of the aborted publication that is its object's birth (rank
   1, the object's tail, and the object never committed) leaves the registry,
   with its object's state; a publication left without members is dropped;
   the registry revision moves, so a checkpoint prepared before it is
   refused. The call runs while the commit still holds its admission
   (the terminal commit state's `commit_admission`), so no GC capture falls in
   between. A promotion of the same object is then a new root (rank 1).
   An aborted member with a predecessor (an aborted version of an existing
   object) is untouched: it routes old aliases.
2. **Recovery** (`direct_chain_recovery::finish`, and the same filter in
   `DirectChain::prepare_recovered_state` for registries built from a
   selected control): a current member that is not committed, names no
   predecessor and is no member's predecessor is an *orphan birth* and is not
   part of the topology; its publication loses it (and is dropped if empty).
   This holds whether or not its object has another root. Before rule B,
   recovery kept an object's lonely orphan as its registered tail; the
   allocation frontier counts committed records only
   (`committed_object_floors`), so after a reopen the id is allocated again,
   and the new object's first promotion was refused exactly like the
   in-process case. The orphan's forward cell stays null; the timestamp floor
   still counts its stamp.
3. **GC**: the capture's chain members come from the same recovery scan
   (`ChainMember::capture` calls `direct_chain_recovery::plan`), so a cycle
   never selects an orphan and the seal's retirement frees its body once
   it covers it (a mixed chunk waits for compaction, as any dead record).

Model (`aborted_births`, TLC 2.19, local; `evidence/checks.json`): one object
promoted in place across attempts and a durable parent that names it; Zero,
Undo and Redo; crashes at every step including between the two recovery
steps; GC; snapshots. 33 cases, all as expected:
`safe_zero` 86,596, `safe_undo` and `safe_redo` 90,034 distinct states hold
`RecoveryNeverFails`, `NoRefusal`, `CommittedNeverDropped`,
`CurrentReadCorrect`, `RegistryHoldsNoAbortedBirth`,
`SnapshotNeverReadsAborted`; the pre-B code (`bad_pre_b_*`) fails recovery
with two roots (10-state trace, the probe's failure); keeping the aborted
tail refuses the re-promotion (`bad_keep_aborted_tail_*`); keeping a lonely
orphan leaves an aborted birth registered after a reopen
(`bad_lonely_orphan_kept_*`); dropping every root without a successor loses
a committed record (`bad_drop_lonely_roots_*`); a reader that resolved the
object through the registry tail would read an aborted birth
(`bad_read_registry_tail_*`); the witnesses (re-promotion commits after an
aborted durable birth, GC retires an orphan, recovery drops an orphan and a
later promotion of the same id commits, recovery drops an object's only
root) are reachable in every scheme.

Tests (`T/offset_repromotion_tests.rs`, `#[cfg(all(test, unix,
feature = "transaction-address-offset", feature = "transaction-mvcc"))]` on
its `mod` line: Zero, Undo and Redo; a new module because
`in_place_offset_tests` is compiled only with Undo or Redo):

- `repromoting_after_a_failed_durable_promotion_commits_and_recovers`: two
  failures after the durable publication, then the same object commits; the
  registry holds one member of it; a reopen (two orphans on disk) recovers
  the values, a GC cycle completes, a later commit and reopen agree.
- `a_reopen_after_a_failed_durable_promotion_drops_the_orphan`: the lonely
  orphan; after the reopen a new object is promoted and recovered, also
  after a GC cycle.
- `a_promotion_fault_at_every_point_then_a_crash_recovers`: twelve MVCC
  fault points; where the Store stays usable the same object must be
  promoted again in-process; then a reopen reads either the old or the
  committed values, never a mix, and a second reopen keeps a new promotion.
- `in_place_mvcc_redo_tests::out_of_place_publication_over_an_uninstalled_image_then_abort`
  re-promotes the same object again (its phase 3 workaround is gone).

Negative checks (Genoa, Zero offset + MVCC, not committed): with the recovery
filter disabled all three tests fail ("forked chain: multiple physical roots
for one object", and the lonely-orphan reopen refuses the new object's
promotion); with the registry forget disabled the first fails ("transaction
publication requires recovery").

### Phase 3c verification (2026-11-20)

Code commit `d20757b15f` against `01daa1c902` (the code is unchanged since
the phase 3b commits except for rule B).

- Lib suites (Genoa, `cargo test -p wasmtime --lib`), passed / failed: none
  2470/0, mvcc 2619/0, offset 2712/0, offset+mvcc 2890/0, offset+undo
  2716/0, offset+redo 2722/0, offset+undo+mvcc 2921/0, offset+redo+mvcc
  2920/0, timestamp-ordering+offset+undo 2691/0,
  timestamp-ordering+offset+redo 2697/0, optimistic-validation+offset+undo
  2693/0, optimistic-validation+offset+redo 2699/0.
- Root integration with Kotlin (Selene): offset 112, offset+mvcc 115,
  offset+undo+mvcc 115, offset+redo+mvcc 115 passed, 0 failed (root feature
  `transaction-mvcc`).
- Zero machine code (CGU=1 harness builds, normalized disassembly of every
  `transaction`/`vm::libcalls`/`vm::memory::tmemory`/`store` function, Zero
  offset and Zero offset + MVCC): changed are `abort_direct_chain_outcome`
  (abort path), `direct_chain_recovery::finish` and
  `prepare_recovered_direct_chain_install` (recovery),
  `prepare_checkpoint_direct_chain` (GC checkpoint preparation, once per
  cycle: the inlined orphan filter of `prepare_recovered_state`), the new
  `forget_aborted_births`, and the monomorphized collection helpers they use.
  No commit or read path function differs. A first version that called the
  forget from the `Aborted` arm of `finish_direct_chain_outcome` changed that
  commit-path function; its Selene A/B showed Zero offset
  `cold_transactions` +5.2%, so the call moved to the abort path.
- A/B on Selene (offset-read-cost harness, release CGU 16, CPU 14, Optane,
  6 ABBA rounds, median ns per call, base `01daa1c902`): Zero offset
  `own_write` +0.9%, `cold_transactions` +2.7% (ranges overlap: base
  7,010–7,127, work 7,029–7,622); Zero offset + MVCC `own_write` +1.2%,
  `cold_transactions` +1.7%. All under 3%; no commit-path code changed, so
  the deltas are layout.
- Golden file: unchanged (no matrix answer changed).
- Model: 33 TLC cases, all as expected (above).
- Feature-gate lines: 2139 → 2140, the `offset_repromotion_tests` `mod`
  line; shared code +0.

## Phase 4 notes (2026-11-20): the moving epoch over in-place offset homes

Rule 6 is retired: every collector is admitted per GC call over in-place
offset homes, the moving ones included (rule 5 still refuses a NonMoving
cycle of a collector that ends with the epoch, as for Zero offsets). The
golden file gained the eight sections of offsets with Undo or Redo under
`transaction-gc-offset-moving` (with and without MVCC and
`transaction-gc-parallel`); no earlier section changed.

What landed:

- **Admission** (`state::DirectMoveDeferral`, `direct_move_deferral`, read
  where `MOVE_NEEDS_DRAINED_HOMES` holds; elsewhere an inlined `None`).
  Before the epoch's admission the Store drains what it can: Undo pre-images
  no pin needs (`VersionStore::advance`), Redo installs through its own sink
  (`service_installs_after_finalized`, which also polls the retirements of
  completed install groups), the collapsed chains the visibility releases,
  and post-commit undo chunk retirements. The epoch then waits while any
  cause holds, in this order: `Snapshot` (an MVCC snapshot open or a commit
  pending: the full barrier is unavailable, new hook
  `Visibility::gc_barrier_available`), `GcPin` (a GC E pin holds versions
  keyed by the old words), `UninstalledImage`, `StoreVersions` (the store
  is not drained), `ImageBody` (an image body of this runtime's commits is
  not retired). Under the admission `ensure_drained_homes_for_move` rechecks
  the same facts race-free, before any latch of the admission is set, so a
  violation fails closed without poisoning the store.
- **Deferral semantics** (*departure* from "defers the call (cycle
  intact)", §2.8). The epoch runs after a *completed* cycle, whose
  reclamation is already durable and whose paged state is gone, so a
  deferred epoch is skipped: the call reports the cycle complete, nothing is
  copied, and the next completed cycle tries the epoch again. A call that
  reported itself incomplete instead would make a caller that loops until
  `complete` run whole new cycles back to back while, say, a long snapshot
  stays open; and a latch that keeps the move pending across application
  transactions is a new state the moving code was never run in. The
  explicit relocation of an unfinished exclusive trace
  (`transaction_persistent_gc_relocate`) defers the same way (it moves
  nothing); an exclusive trace holds no E pin (only interleaved marking
  pins E, and relocation requires an exclusive trace), so over in-place
  homes it relocates as for Zero.
- **Bootstrap.** The first GC call of a moving build bootstraps the moving
  control before marking; its seal is a recovery cut too. It waits for the
  same causes (`direct_bootstrap_deferral`; the call returns incomplete with
  transactions allowed) and shares the admission's recheck.
- **Rule (b), the image floor, is the moving seal's cut** (*departure*:
  neither of the two implementations of §2.8). The moving seal is a control
  seal (`prepare_moving_control` captures the streams like a GC control
  seal), and recovery under a selected seal replays only log entries after
  its cut (`control_activation::recover_selected`; phase 2 relied on the
  same rule for the control seal). Every image logged before the epoch lies
  before that cut, so recovery never replays it into a moved home. No record
  version bump and no durable format change.
- **Rule (a) covers this runtime's bodies** (*departure*). Admission waits
  for the image bodies of this runtime's commits
  (`TransactionRegionRuntime::image_retirements_outstanding`, the pending
  and post-commit undo chunk sets, `redo_groups_retained`), not for chunks an
  earlier process left live: nothing ever retires those leftovers, so the
  literal rule would disable the epoch for good after one crash in a
  commit's cleanup window. Recovery repairs homes by object identity into the
  *selected* home, and copies keep their record version, so a replayed
  pre-move leftover would land in the moved home; the cut (rule (b)) is what
  excludes it. New sibling model `inplace_offset_move` checks exactly this
  (below).
- **Frame coverage of the moving carriers** (R2/R3 closed for the epoch).
  The record checksums the epoch writes and checks (`validate_source`,
  `normalize_graph`, the RAM install check `prepare_direct_mapped_record`,
  the selected-E source check) use `gc_record_checksum`, now
  `crc32fast::hash` exactly where `GC_CERTIFIES_PAYLOAD` holds and the frame
  otherwise (it was test-only). The carried semantic digest is
  `certified_normalization_digest`: the full normalization digest where
  payloads are certified, else a frame digest (headers before the value
  slots, slot count, stamp, key); `validate_normalization` still compares the
  full digests in process (nothing commits during the epoch). Reopen-time
  validation (`ValidatedControlBundle::validate_moving`, the trace binding's
  inventory digest) uses the certified digest, and over in-place homes checks
  the copies' frames and detached predecessors only
  (`validate_normalized_frames`): commits after the move rewrite payloads and
  may link objects born after it. Recovery's walk from the roots
  (`direct_chain_recovery`) still rejects an edge with no committed record,
  so the corruption test now states: a changed edge is refused, a changed
  scalar is admitted (R8).
- **Tests** (`in_place_offset_tests::moving`, Undo and Redo, offset-moving
  builds; `moving::mvcc` under MVCC): the epoch relocates every home, rewrites
  the back edge, later commits stay in place, two reopens and a second move;
  a promotion after a move survives reopens; an unfinished exclusive trace is
  relocated and the cycle moves again; deferral by a held GC pin; the three
  drain causes staged in the store's counters (no real commit leaves them
  after the drain); an MVCC snapshot defers the epoch (the cycle completes
  beside it, homes unchanged) and a snapshot begun after the move reads its
  version through the store keyed by the new homes; the crash matrix
  (subprocess cuts before the seal, after it, after the RAM install, during
  the retirement of the old homes, and no crash), each reopened twice with
  in-place commits between and a later GC call; the workload's back edge is
  the model's `bad_move_replays_old_image_redo` image (a payload with the
  root's pre-move word), so after a sealed move a replayed pre-move image
  would dangle. The existing offset-moving suites now run over in-place
  homes: their fixtures bind `RetainedGraph` where the build default (the
  reference collector) runs no epoch, the record-version assertions take an
  in-place branch, the NonMoving in-place GC tests skip collectors that run
  the epoch (rule 5), the Redo pre-E race bootstraps before its early pin, and
  a final-facts recovery test about undo records returns early where the image
  log is the Redo stream (as phase 2 did for three others).

### Model: `tests/transaction_gc_tla/inplace_offset_move`

Sibling of `inplace_offset_homes` (whose `Move` is atomic and whose undo
repair is location-keyed): the epoch in three durable steps (copies, seal,
retirement) with crashes between them, leftover bodies a crash leaves live
and no later retirement retires, home repair by object identity into the
selected home, and the admission as implemented. Two objects, locations 1–5,
generations 0–1, 3 commits, 2 crashes, 1 move; exhaustive, TLC 2.19.

| Case | Expected | Result | Distinct states | Counterexample states |
|---|---|---|---:|---:|
| `safe_undo` | holds | as expected | 2,844,765 | – |
| `safe_redo` | holds | as expected | 13,913,187 | – |
| `redundant_keep_bodies_undo` | holds | as expected | 2,844,765 | – |
| `redundant_keep_bodies_redo` | holds | as expected | 28,031,475 | – |
| `redundant_strict_bodies_no_cut_undo` | holds | as expected | 2,084,073 | – |
| `redundant_strict_bodies_no_cut_redo` | holds | as expected | 8,716,479 | – |
| `bad_no_cut_undo` | `CurrentReadCorrect` | as expected | 8,490 | 12 |
| `bad_no_cut_redo` | `CurrentReadCorrect` | as expected | 4,182 | 8 |
| `bad_keep_bodies_no_cut_undo` | `CurrentReadCorrect` | as expected | 4,546 | 12 |
| `bad_keep_bodies_no_cut_redo` | `CurrentReadCorrect` | as expected | 6,563 | 8 |
| `bad_move_undrained_redo` | `CurrentReadCorrect` | as expected | 2,156 | 8 |
| `witness_leftover_at_move_{undo,redo}` | `NoLeftoverAtMove` | as expected | 825 / 897 | 6 / 6 |
| `witness_crash_copied_{undo,redo}` | `NoCrashCopied` | as expected | 569 / 602 | 3 / 3 |
| `witness_crash_sealed_{undo,redo}` | `NoCrashSealed` | as expected | 668 / 647 | 4 / 4 |
| `witness_replay_after_move_{undo,redo}` | `NoReplayAfterMove` | as expected | 20,461 / 70,078 | 9 / 10 |
| `witness_deferred_move_redo` | `NoDeferredMove` | as expected | 698 | 7 |

Reading them: the implementation (`safe_*`) is safe; the cut alone suffices
(`redundant_keep_bodies_*`), and so does the design's literal rule (a) alone
(`redundant_strict_bodies_no_cut_*`), but that one never admits a move after
a crash that left a body; with the implementation's rule (a) and no cut a
leftover pre-move image is replayed into the moved home after a second crash
(`bad_no_cut_*`), which is why the cut is the guard that matters for
leftovers. Under Undo a body is retired before its commit ends, so
`redundant_keep_bodies_undo` reaches exactly `safe_undo`'s states and the
body cause is reachable only under Redo (`witness_deferred_move_redo`).
`bad_move_undrained_redo` drops the body guard too: an uninstalled image
keeps its body live. Counterexample lengths vary between runs (parallel
workers); the counts above are from `evidence/checks.json`. The main model
is unchanged.

## Phase 5 notes (2026-11-20): leftover image chunks, counters, manuals

### A leftover image chunk is not an unbounded-growth problem

Phase 4 left open what happens to an image chunk a crashed process leaves
live (a Redo image whose retirement a crash cut after the commit point, or
the image of a commit cut before it). Reopen notes it
(`note_leftover_image_chunks`; a possible uncommitted Undo image also sets
`block_image_log_retirement`) and `retire_committed_image_logs` then retires
no image-log block for the rest of that process: neither flag is cleared in a
runtime, and recovery resolves the image but does not retire its chunk.

Measured (subprocess crash at the sixth commit, `WASMTIME_TX_CRASH_AFTER_COMMIT_LP`
and `…_BEFORE_COMMIT_LP`, Genoa, offset + Undo, offset + Redo, offset-moving + Redo;
`RetainedGraph`): after the reopen 30 in-place commits keep 30 image-log
blocks (2 → 32 live log blocks); the first completed GC cycle retires the
leftover chunk and the kept blocks (back to 3); in that process the next 30
commits keep their blocks again until the next cycle; the next reopen finds
no live image chunk, and 30 commits then leave the block count flat. Under
Undo a crash after the commit point leaves no live chunk (nothing to wait
for); before it, the uncommitted Undo image switches retirement off the same
way and the same cycle retires it.

Why the cycle retires it: the control capture inventories `LinearUndo` and
`RedoLog` chunks with their stream (`undo_chunks`), the crashed process's
stream is closed (committed) or abandoned (cut before its commit point), and
`ControlRetire` retires every captured image chunk below the stream's
captured floor (`T/persist/control_retirement.rs`, the
`IMAGE_LOG_BLOCK_KIND` arm). Recovery under that seal replays nothing before
its cut, so retiring the chunk is what the cut already implies (M02 2.4; the
logging-retirement model's control retirement; `inplace_offset_move`'s
`bad_no_cut_*` shows the cut is what protects a moved home from it).

Decision: **a known limit, no code change.** The growth is bounded by the GC
schedule: between the crash's reopen and the next completed cycle, one
image-log block per commit (an automatic schedule, M03 3.3.5, bounds it in
practice). A process that never runs GC grows the log by a block per commit
until it restarts, as Zero already does for every publication without GC.
Clearing the runtime flags at the first control seal this runtime publishes
(whose cut covers every leftover) would end the window early; it is
contained, but changes a retirement guard in every scheme and the
logging-retirement model would need a seal-cut action and a control with the
flag cleared before the seal. Under the code freeze it is recorded as an
option, not taken. Test `in_place_offset_tests::leftover` pins the measured
behaviour (both cuts; Undo, Redo, with and without the moving epoch, MVCC and
every policy row that compiles the module).

**Taken on 2026-11-22** (pre-freeze fix, branch
`fix/leftover-chunk-flag-2026-11-22`). The option above is now the code: the
reopen flags are cleared when the control retirement of a seal this runtime
installed is done: the cycle's `ControlRetire` step and the moving
retirement (`resume_direct_moving_sources`) call
`TransactionRegionRuntime::reopen_leftovers_discharged` when the cursor of
`retire_control_history_step` reports done. (The first version made the call
inside `retire_control_history_step`; its Zero layout was more than 3% slower
in two MVCC read cases with unchanged read-path code, so the call moved to
the two callers, see the verification below.) Why that seal
covers every leftover: it is captured over the reopened storage, where the
leftovers already are; a quiescent capture records every application stream
with anything in the log as abandoned, and recovery under the seal skips
discharged streams (`control_activation::recover_selected`), as does
recovery under any later seal, which captures the same streams while they
hold anything. So a leftover image is neither replayed (Redo) nor rolled
back (Undo, Zero) any more, whether or not `ControlRetire` retired its
chunk. Both flags are cleared: `leftover_image_chunks`, and the reopen origin
of `image_log_retirement_blocked`, which now keeps its two origins in one
`AtomicU8` (reopen 1, a failed commit of this runtime 2; the larger wins, the
clear is a compare-exchange from 1), because a failed commit may be later
than any seal and stays blocking for the process. Builds that run no control
capture (Undo and Redo on the object table) never clear: nothing discharges
their leftovers.

The logging-retirement model checked it first (seal-cut mode, README
"Seal-cut mode"): reopen flags as in the runtime, captures in every scheme
with a separate install that may fail, one-at-a-time control retirement and
its done step, recovery that reads no captured stream, two crashes. Clearing
when the retirement is done (the code) and at the install are both safe in
Zero, Undo and Redo (one granule with failing chunk retirement, two without;
up to 68 million states); clearing at the capture (before the seal is
durable; the install then fails), at reopen, or at reopen under a seal of
the earlier process each loses a commit on two granules (DURABLE), with and
without failing chunk retirement. Two granules with failing chunk retirement
did not finish for the positives (README).

Measured again (the Phase 5 run, Genoa, crash at the sixth commit, 30
commits after the reopen, then the cycle, then 30 more): before the change
(base `c0edccb327`) the 30 commits after the cycle keep their blocks again
(3 → 33) in every case with a leftover; after it, the cycle ends the wait
and they leave the count flat (3 → 4). Offset + Undo, cut before the commit
point; offset + Redo, both cuts; offset-moving + Undo and + Redo, both cuts:
reopen 2 or 3, +30 → 32 or 33, cycle → 3, +30 → 4 (was 33), next reopen and
+30 unchanged. Under Undo a cut after the commit point leaves no leftover,
as before. The known limit shrinks to the window before the first completed
cycle.

Verification (2026-11-22/23; code `f8c2d6d0b3` and `7801fde657` on
`c0edccb327`; evidence on Genoa `~/.cache/wasmtime-leftover-flag-20261122/evidence`
and Selene `/mnt/nvme-scratch/shisoft/leftover-flag/evidence`):

- Zero machine code (release CGU 16, one build path, six configs): `.text`
  differs in all six, but the per-function differences are the reopen and GC
  functions plus code generation of unchanged functions moved between
  codegen units (register choice, outlined cleanup paths) and alignment; the
  read-path functions keep their code and start at other offsets. In the
  table build the single-version commit function itself differs (five
  callees no longer inlined under the new split); the offset build keeps it
  unchanged. 27/27 `.cwasm` identical.
- Zero A/B (Selene, CPU 14, cold 3×20 and warm 3×6 pooled, A/A control):
  with the call inside `retire_control_history_step` (`f8c2d6d0b3`) two MVCC
  read cases were 5.6–6.1% slower in two runs (`array_scalar`,
  `scalar_cast`; offset `scalar_precast` +3.0–3.2%), from layout alone.
  Layout variants: `#[cold]` on the new methods +5.7% worst, `#[inline(never)]`
  +4.1%, the methods in their own impl block +5.8%, the call in the two
  callers +2.9% and +2.1%, that plus `#[cold]` +2.1%, +3.1%, +3.0%. Taken: the
  call in the callers (`7801fde657`, `.text` identical to that variant). Its
  own three runs: worst +3.1%, +2.3%, +2.5%; pooled (n = 54 warm, 180 cold
  per case) all 14 cases within 3%: worst MVCC `array_scalar` +2.5%
  [+1.1, +3.2] and MVCC `cold_transactions` +2.5% [+2.2, +2.9], the others
  −2.2% to +1.9%; A/A within ±1.1%.
- Genoa matrix on `7801fde657` against the never-type round's final matrix:
  18 check rows, normalized warnings identical; 66 test lists, 38 identical
  and 28 differing only by the renamed leftover test; 17 lib suites, 0
  failed, counts equal; 14 integration builds × 4 targets identical.
- Crash subprocess tests (`leftover`, `restart_undo`, `in_place_mvcc*`;
  `WASMTIME_TX_CRASH_AFTER_COMMIT_LP` / `…_BEFORE_COMMIT_LP`) on 17 rows
  (none, Undo, Redo, MVCC, offsets, moving, two CC policies): all pass.
- Selene (`PATH=$HOME/.cache/twasm-bin:$PATH`, `TRANSACTION_KOTLIN_REQUIRE_GRADLE=1`):
  PMEM Zero/Undo/Redo 7/7/7 (the Optane crash before/after the commit point
  included), CXL 20 (1 ignored), root integration Zero/Undo/offset+MVCC/
  offset+Redo+MVCC/moving+Undo 101/101/115/115/112, 0 failed, no skips; no
  Gradle daemon left.
- Feature-gate lines: 1278 → 1278.

### Counters

In the home version store's counters (`HomeStoreCounters`), which the
benchmark reports carry as `metrics.in_place` and
`scripts/transaction_cc_bench_report.py` turns into CSV columns (M06 6.7):

| Counter | Incremented at |
|---|---|
| `homes_written_in_place` | `TransactionState::write_object_home`: the commit-time home overwrite (Undo before the commit point, Redo after it), either addressing; delayed installs stay `installs` |
| `aborted_births_forgotten` | `abort_direct_chain_outcome`, from the count `DirectChain::forget_aborted_births` now returns |
| `orphan_births_dropped` | `PreparedDirectChainInstall::install_staging` (scan recovery), from the count `direct_chain_recovery::finish` records in `PreparedDirectChainRecovery::orphan_births` |
| `moving_epochs_skipped_{snapshot,gc_pin,uninstalled_image,store_versions,image_body}` | `compact_direct_graph` when `direct_move_deferral` names a cause (`TransactionState::note_direct_move_deferred`) |
| `moving_bootstraps_deferred` | the moving-control bootstrap waiting for the same causes (`S/gc.rs`) |

The store's own counters already covered versions, installs and
retirements (`preimage_*`, `installs*`, `redo_groups_retained*`,
`images_superseded_uninstalled`). Every increment goes through
`TransactionRegionRuntime::count_in_place`, which returns at once where
`LoggingScheme::IN_PLACE_OBJECTS` is false: Zero builds compile it out and
have no store. Zero offset + MVCC applies rule B too, but has no store to
count it in; its counts are not reported. No new `cfg`.

Tests: `moving::a_held_gc_pin_defers_the_move`,
`moving::each_drain_cause_defers_the_move` and
`moving::mvcc::a_snapshot_defers_the_move_and_reads_across_the_later_one`
check the skip counter of their cause;
`offset_repromotion_tests::repromoting_after_a_failed_durable_promotion_commits_and_recovers`
and `…drops_the_orphan` check `aborted_births_forgotten` (2) and
`orphan_births_dropped` (2 and 1) under Undo and Redo; the leftover test
checks `homes_written_in_place` where installs are not delayed.

**2026-11-23: rule B counted in every scheme** (pre-freeze, branch
`feat/zero-rule-b-counters-2026-11-23`). Which Zero rows apply rule B:
every row on offsets, with and without MVCC (and with the moving epoch).
The abort half runs wherever a promotion commit fails after its durable
publication and aborts in-process: the MVCC commit, and the single-version
commit (Zero, and Redo, which writes no home before its commit point); both
reach `abort_direct_chain_outcome` through `Addressing::abort_outcome`. The
recovery half runs in every offset reopen (`direct_chain_recovery::finish`).
Object-table rows have no direct chain and apply neither. So the gap above
was wider than Zero offset + MVCC: Zero offset without MVCC counted nothing
either.

The two counters left `HomeStoreCounters` for the direct-chain registry,
which every offset scheme has: `DirectChainCounters` on `DirectChain`
(`T/direct_chain/counters.rs`), read by `DirectChain::counters`.
`direct_chain::RULE_B` selects them, the addressing fact
`OUT_OF_PLACE_HISTORY_IN_RECORDS` (an offset chain's roots are the births);
on the object table the counter set is a zero-length array, so nothing is
counted or stored there. Increments, Relaxed: `aborted_births_forgotten`
inside `DirectChain::forget_aborted_births` (cold, not inlined; the abort
site in `abort_direct_chain_outcome` is now just the call);
`orphan_births_dropped` in the offsets' recovery staging
(`DirectRecoveryStaging::install_recovered_staging`, the
`RecoveryStaging` hook), from the count
`PreparedDirectChainInstall::install_staging` now returns, on the live
runtime's registry (`count_orphan_births_dropped`). Neither is on a commit's
path. The counters live outside the registry's mutex and outside its swapped
`ChainState`, so a recovered install does not reset them. Where rule B
applies the counter set is one cache line (eight words, two used), not two
words: see the Zero A/B below. No new `cfg` in the runtime.

Reports: `in_place_metrics_between` adds rule B's window differences to
`metrics.in_place.totals` under the same names, beside the store's, so the
CSV columns `in_place_aborted_births_forgotten` and
`in_place_orphan_births_dropped` keep their names; Undo/Redo offset rows
report the same numbers, Zero offset rows now fill them (`version_store`
`none`, totals holding only these two), object-table rows leave them empty
(Undo/Redo on the table used to report 0 for a rule they do not apply). The
script needed no code change (comment and a test of a store-less row).

Tests: `offset_repromotion_tests` now compiles on every offset build (its
`mod` line lost the MVCC term). The two counter tests use the commit
pipelines' shared failure after the durable publication and before the
commit point (`fail_next_commit_before_lp_for_test`, in both the MVCC and the
single-version commit) and assert, in every build: 0/0 before, 1 then 2
`aborted_births_forgotten` after the two failures (0 orphans), after the
reopen 2 `orphan_births_dropped` (0 forgotten: a new runtime), and 1 orphan
for the lonely orphan. Single-version Undo writes its homes before the
commit point and cannot restore them in RAM, so a failure there quarantines
the Store (`CommitRollback::mark_irreversible_install`); there the failing
commits promote without writing `$root` (`promote`), and abort in-process
like every other row. The every-fault-point test stays MVCC-only (it drives
`MvccCommitFaultPoint`): one `#[cfg(feature = "transaction-mvcc")]` on that
test, the one new feature-gate line (1278 → 1279), test code only.

Verification (2026-11-23; code `fabf6f6696`, `8cde2b574d`, `4fa10e0c17` on
`781e6f5007`; evidence on Genoa `~/.cache/wasmtime-rule-b-20261123/evidence`
and Selene `/mnt/nvme-scratch/shisoft/rule-b/evidence`):

- Zero A/B (Selene, offset-read-cost harness, Genoa same-path release CGU 16
  builds, CPU 14, cold 3×20 and warm 3×6 pooled, A/A control, idle check per
  batch). The first version (two counter words, the orphan count inside
  `install_staging`) failed: offset `scalar_precast` +10.4%, offset + MVCC
  `cold_transactions` +4.4%. Its offset build no longer inlined
  `StableReadRange::with_range` into `DirectBorrowedView::read_admitted`;
  bisected to the orphan count inside `install_staging` (codegen-unit
  placement), which moved to the recovery staging. That (`8cde2b574d`)
  still failed in one case only, offset `scalar_precast` +5.9%, and so did
  every placement tried on it (counters in their own module +5.3%; `#[cold]`
  counters, `#[inline(never)]` orphan count, the abort count in the caller,
  a `#[cold]` recovery staging: +4.2..+7.6% in a screen). The hot functions
  had the same code and size, only other offsets, and Genoa (Zen 4) showed
  no difference (75,610 vs 75,689 ns per call), so a layout effect; a probe
  then showed it was data layout: the base with one unused 16-byte field in
  `DirectChain` +4.7%, the second version with the counters widened to a
  cache line +1.9% (warm 3×6, offset only). With the line
  (`4fa10e0c17`): all 14 Zero cases within 3% of the base, worst table
  `scalar_cast` +1.6%, offset `scalar_precast` +0.4% [−0.7, +1.7], the rest
  −3.7..+0.3%; A/A within ±0.9%.
- Zero machine code (release CGU 16, one build path, six configs, against
  `781e6f5007`): `.text` differs in all six. Per function: offset 118, MVCC
  93, table 10, CLI table 12, CLI offset 157, CLI MVCC 96. Table and CLI table
  differ only in recovery-thread glue and component-resource functions
  (codegen-unit noise; the counter set is zero-sized there); offset and
  offset + MVCC in the counted paths (`forget_aborted_births`,
  `install_staging`, the `DirectChain` and counter `Debug`s,
  `lock_recovered_install`) and code generation of unchanged functions;
  `read_admitted` keeps its code. 27/27 `.cwasm` identical.
- Correctness on `4fa10e0c17` (Genoa, against the leftover-flag round's final
  matrix): 18 check rows rc 0 with identical normalized warnings; 66 test
  lists: the 60 lib lists gain the new benchmark test and the 18
  single-version offset lists also the two repromotion tests, nothing else
  changes; 17 lib suites 0 failed (counts +1, or +3 on single-version offset
  rows); 14 integration builds × 4 targets identical. The two counter tests
  also passed on 12 offset rows (Zero, Undo, Redo, ± MVCC, moving epoch, two
  CC policies). Selene (`PATH=$HOME/.cache/twasm-bin:$PATH`,
  `TRANSACTION_KOTLIN_REQUIRE_GRADLE=1`): PMEM Zero/Undo/Redo 7/7/7, CXL 20
  (1 ignored), root integration Zero/Undo/offset+MVCC/offset+Redo+MVCC/
  moving+Undo 101/101/115/115/112, 0 failed, no skips; no Gradle daemon left.
- Feature-gate lines 1278 → 1279 (the MVCC-only test). Interface reference:
  traits 69, methods 369, members 461, documented 100%.

### Manuals

M00 (rules 6 and 7 retired; limits: timestamp-ordering writer starvation,
Redo + MVCC seals waiting on snapshots open across marking, skipped epochs
under long snapshots, R8 frame-only payload check, leftover chunks), M01
(`gc_barrier_available`; Undo/Redo on offsets accepted), M02 (rule B
counters, the recovery cut, leftover outcome), M03 (moving epoch admission,
limits), M04 (in-place homes on offsets complete, the moving epoch, counters),
M06 (the epoch as a `Quiescent` step, counters, models). The stale doc
comment of `DirectMoveDeferral` ("the GC call reports itself incomplete") now
states the skip.

### Phase 5 verification (2026-11-20)

Code commit `c02cc61ffc` on `f554292a75`.

- Zero machine code (CGU=1 offset-read-cost harness builds, normalized
  disassembly of every `transaction`/`vm::libcalls`/`vm::memory::tmemory`/`store`
  function, against `f554292a75`): Zero offset 4,828 functions, 10 differ;
  Zero offset-moving 5,041, 11 differ; Zero table 4,330, 3 differ. The offset
  differences are the rule B abort path (`abort_direct_chain_outcome`, which
  now takes the forgotten count, and `forget_aborted_births`), recovery
  (`direct_chain_recovery::finish`, `prepare_recovered_direct_chain_install`,
  the recovery closure of `transaction_open_persistent_storage`: the orphan
  count travels in the prepared plan), the GC capture's
  `ChainMember::capture` (once per cycle; it inlines the same plan), two
  `Debug` impls of the counters, and alignment padding (`int3` only) in two
  generic functions; the table build differs only by that padding and a drop
  glue symbol moving between harnesses. `count_in_place` compiles out for
  Zero; no commit, read or GC-path function differs.
- A/B on Selene (offset-read-cost harness, release CGU 16, CPU 14, Optane,
  6 ABBA rounds, median ns per call, base `03bb07d55c`, the pre-item-A main
  line; work `c02cc61ffc`; table cold transactions and offset cold
  transactions rerun with 20 rounds):

  | Build | Case | Base | Work | Delta |
  |---|---|---:|---:|---:|
  | Zero offset | `scalar_precast` | 79,369 | 78,972 | −0.5% |
  | Zero offset | `scalar_cast` | 809,242 | 785,403 | −2.9% |
  | Zero offset | `alias` | 1,979,555 | 1,942,944 | −1.8% |
  | Zero offset | `round_robin` | 1,475,584 | 1,434,564 | −2.8% |
  | Zero offset | `array_scalar` | 829,805 | 821,325 | −1.0% |
  | Zero offset | `own_write` (commit) | 1,275,789 | 1,253,281 | −1.8% |
  | Zero offset | `cold_transactions` (20 rounds) | 7,457 | 7,219 | −3.2% |
  | Zero offset + MVCC | `scalar_precast` | 86,858 | 84,340 | −2.9% |
  | Zero offset + MVCC | `scalar_cast` | 518,618 | 496,183 | −4.3% |
  | Zero offset + MVCC | `alias` | 1,260,216 | 1,268,644 | +0.7% |
  | Zero offset + MVCC | `round_robin` | 960,465 | 956,641 | −0.4% |
  | Zero offset + MVCC | `array_scalar` | 543,676 | 543,902 | +0.0% |
  | Zero offset + MVCC | `own_write` (commit) | 1,032,258 | 1,021,441 | −1.0% |
  | Zero offset + MVCC | `cold_transactions` | 5,735 | 5,727 | −0.1% |
  | Zero table | `scalar_cast` | 1,046,861 | 1,056,062 | +0.9% |
  | Zero table | `own_write` (commit) | 740,108 | 740,839 | +0.1% |
  | Zero table | `cold_transactions` (20 rounds) | 4,862 | 4,951 | +1.8% |

  Nothing is 3% or more slower than the base. (Table `cold_transactions`
  read +3.7% in the 6-round run, ranges overlapping; 20 rounds give +1.8%,
  and phase 5 changes no table code.)
- Lib suites (Genoa, `cargo test -p wasmtime --lib`, nightly-2026-07-03),
  passed / failed: none 2470/0, mvcc 2619/0, offset 2712/0, offset+mvcc
  2890/0, offset+undo 2717/0, offset+redo 2723/0, offset+undo+mvcc 2922/0,
  offset+redo+mvcc 2921/0, gcmoving 2748/0, gcmoving+undo 2759/0,
  gcmoving+redo+mvcc 2958/0, timestamp-ordering+offset+undo 2692/0,
  optimistic-validation+offset+redo 2700/0. (The phase 3 timestamp-ordering
  starvation failure no longer appears since phase 3b spaced the readers.)
- Root integration, every `tests/transaction_*.rs` with Kotlin (Selene,
  default toolchain): offset 112 passed, offset+mvcc 115 passed,
  `transaction-gc-offset-moving,wasmtime/transaction-logging-redo` 112
  passed; 0 failed, no skips.
- Golden file: regenerated from all 34 recorded builds; identical to the
  committed file (no matrix answer changed).
- Models: unchanged (no new recovery or GC invariant: the leftover's
  retirement is control retirement under the seal's cut, which the
  logging-retirement and `inplace_offset_move` models already cover).
- Feature-gate lines: 2142 → 2142 (the leftover test module sits in
  `in_place_offset_tests` without a gate of its own).
