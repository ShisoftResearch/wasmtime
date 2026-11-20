# In-place object homes on persistent-offset addressing (Undo and Redo)

Status: design and model only; no runtime code is changed. Branch
`design/inplace-offset-2026-11-20` from `c5d3538062` (the consolidated
component interfaces, manuals M00–M06). Model:
`tests/transaction_gc_tla/inplace_offset_homes` (TLC, run locally).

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
- No full rebase while a GC E pin is held (step 7 rule 6) and the
  `DRAINED_AT_FULL_REBASE` behaviour are unchanged.
- The two-source composition of 6a/6b (domains vs store, baseline stamps)
  reduces to one source for persistent offset payloads; the domains-baseline
  rules are not exercised by offsets.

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
