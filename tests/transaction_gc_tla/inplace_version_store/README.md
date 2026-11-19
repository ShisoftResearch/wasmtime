# In-place version store (Undo pre-images, Redo delayed install)

Model of `HomeVersionStore` from the in-place MVCC/GC design
(`inplace-mvcc-gc-design.md`, sections 2.1-2.6 and 3). One mechanism serves both
schemes: a per-object chain, newest first, of entries `(commit stamp, body)` where
the body is either the marker `InHome` or the bytes of that version.

- **Undo** (`Scheme = "Undo"`): the home holds the newest version. `Prepare`
  logs the undo image durably, registers a pending head entry and turns the
  previous head into a `Bytes` pre-image; then `HomeBegin`/`HomeEnd` overwrite
  the home (the home is `TORN` in between); `Publish` stamps the head;
  `Drop` retires a pre-image.
- **Redo**: `Prepare` registers a pending `Bytes(after)` entry above the base
  (`InHome`) entry; `Publish` stamps it and makes the image durable;
  `Install` writes the home and flips the entry to `InHome` atomically
  and retires the redo images it covers. Installation is lazy (any time the gate holds).
- **One pin predicate** (`Needed`, `InstallOk`): an entry is retained iff it is the
  newest committed entry (current readers, abort restore; a pending newer entry
  counts as +infinity) or some pin `p` lies in `[stamp, stamp of next newer entry)`.
  Redo installs version `v` iff every pin is `>= stamp(v)`. Pins are the MVCC
  snapshot readers and the GC E pin (reader class `GcReaders`).
- **Readers** (`SnapReaders` pinned at their snapshot, `GcReaders` pinned as the E
  stamp, `CurReaders` unpinned, reading the newest committed state). A read is
  the design's 2.4 protocol: if the object has no entry, probe `gen[o]`, read the
  home, re-check `gen[o]` (seqlock; retry on mismatch); otherwise one atomic
  step under the shard lock (`read_visible`, then home bytes if the entry is `InHome`).
- `Abort` restores the home from the undo image, then pops the pending head and
  re-marks the previous entry `InHome` (Undo); drops the pending head (Redo).
- `Crash` discards all RAM (chains, pins, readers, in-flight writers);
  `Recover` rolls back an uncommitted undo image (Undo) or replays the newest
  committed redo image per object (Redo).

## What it checks

| Invariant | Meaning |
| --- | --- |
| `SnapshotReadsCorrect` | a snapshot/GC read returns exactly the committed value as of its pin |
| `CurrentReadsCorrect` | a current read returns a committed value between the newest value at its start and at its end (never `TORN`, never uncommitted) |
| `NoDropWhileNeeded` | for every pin and object, the entry for the version at the pin is still in the chain (or the home, if the chain is empty) |
| `NoInstallWhileNeeded` | Redo: the home never runs ahead of any pin |
| `RecoveryCommitted` | right after `Recover`, every home equals the last committed value |
| `InHomeEntryMatchesHome`, `QuiescentHome`, `TypeOK` | the `InHome` entry describes the home bytes; with no chain and no writer the home is the last committed value |

## Cases (`./check.py` runs all four specs, results in `evidence/checks.json`)

Constants: one object `o1`, readers `s1` (snapshot), `g1` (GC pin), `c1` (current),
`MaxCommits = 3`, `MaxAborts = 1`, `MaxCrashes = 1`, `MaxBegins = 2`
(two objects gave more than 18M distinct states and was not exhausted; objects
are independent apart from the global stamp, which the single object already
exercises with 3 commits).

| Case | Expected | Distinct states |
| --- | --- | --- |
| `safe_undo` | all invariants hold | 626,335 |
| `safe_redo` | all invariants hold | 109,465 |
| `bad_drop_early` (Undo drops the pre-image ignoring pins) | violates `NoDropWhileNeeded` | - |
| `bad_install_early` (Redo installs ignoring pins) | violates `NoInstallWhileNeeded` | - |
| `bad_read_home_old` (old snapshot reads the home) | violates `SnapshotReadsCorrect` | - |
| `bad_late_register` (Undo registers the entry after the home write; the seqlock then sees an unchanged generation) | violates `CurrentReadsCorrect` | - |
| `bad_redo_flip_nonatomic` (chain head flipped before the home write) | violates `CurrentReadsCorrect` | - |
| `bad_recover_older` (Redo recovery replays the oldest unretired image) | violates `RecoveryCommitted` | - |
| `bad_abort_leaves_entry` (Redo abort leaves its entry published) | violates `SnapshotReadsCorrect` | - |
| `bad_ignore_gc_pin_undo` / `_redo` (retirement/install looks at snapshots only) | violate `NoDropWhileNeeded` / `NoInstallWhileNeeded` | - |
| `witness_old_read_from_store_undo` / `_redo` | `NoOldStoreRead` violated: an old snapshot is served from a `Bytes` entry | - |
| `witness_redo_late_install` | `NoLateInstall` violated: an install that was blocked at publish happens after the pins advanced | - |
| `witness_redo_replay`, `witness_undo_rollback` | recovery replays an image / rolls back an undo image | - |

## Abstractions and non-claims

- Values are transaction ids, stamps are commit ordinals; one object per transaction
  (writers of one object are serialised by its lock, so ids increase with stamps).
- RAM-chain bodies and homes are single values; no byte-level tearing beyond the
  `TORN` marker of the Undo overwrite. A Redo install is one atomic step
  (shard write lock held across the home write, design 2.3); its torn crash
  window is repaired by replay.
- Pins only start at the current clock (snapshots begin at `visible_timestamp`),
  and a pending commit is +infinity for the retention rule.
- Logging is reduced to the undo image (Undo) and committed redo images retired
  when installed or superseded. Chunk-group accounting (`InstallGroup`), the
  64-way sharding, back-pressure and the install-policy knob are not modelled.
- Certification, multi-object transactions and linear-memory granules are out of scope
  here; certification and the MVCC domains are in `InPlaceMvcc.tla` below.

## Mapping to the design

`Prepare`/`Register` -> `register_pre_image` / `register_after_image` (2.5);
`Publish` -> commit LP; `Drop`/`Install` -> `advance_object` / `try_install`;
`ReadStart`/`ReadHome`/`ReadCheck` -> `HomeVersionStore::read` (2.4);
`Needed`, `InstallOk` -> `state_before_needed`; `Recover` -> `undo_recovery.rs`.

# Two sources (Undo + MVCC): `InPlaceMvcc.tla`

Step 6a found that an in-place object has two version sources: the store chain
(`home_versions.rs`: pre-images and the `InHome` head) and the MVCC domains chain
(`mvcc/domains.rs`: creation and every out-of-place version). `InPlaceMvcc.tla` is
a sibling spec for that case, Undo only.

- **State.** Per object: the current record `home[o]` (the in-place home, or the
  new record an out-of-place publication made current), the durable undo image,
  the store chain `sch[o]` (`(stamp, InHome | Bytes(v))`, newest first), the
  domains chain `dch[o]` (`(stamp, v)`), and the ground-truth history. Globals:
  the coordinator clock (visible timestamp) and baseline. Writers `w1, w2`,
  snapshot readers `r1, r2`.
- **Writers.** `WBegin` (snapshot = clock), then `Prepare(kind)` with
  first-committer-wins certification `Latest(o) = max(baseline, domains newest,
  store newest)` (`latest_committed_timestamp`), or `CertFail`. Kinds: `create`
  (new domains chain with no baseline entry), `oop` (out-of-place: `freeze_head`,
  then the domains version; a new domains chain gets a baseline entry
  `(coordinator baseline, current record)`), `inplace` (`register_pre_image_at`
  with predecessor `max(domains, store, baseline)`, including its `InHome`,
  `FrozenCurrent` and `FrozenStale` branches). `Write` logs the undo image and
  changes the current record; `Commit` stamps the one commit record shared by
  both chains; `Abort` restores the record, flips the store entry back
  (`abort_pre_image_locked`), removes the domains version.
- **Reads.** `Read` is `InPlaceStore::select` + `read_object_request` in one
  step (both run under the domains lock): the newest visible entry of the two
  sources, store wins a tie; no store chain means the domains chain, else the
  current record.
- **Retention.** `Advance` (`prune_pre_images`), `DPrune` (`prune_for_horizon`)
  at the coordinator horizon (oldest live snapshot, else the visible timestamp),
  `Release` (`release_collapsed_in_place_chains`: a collapsed `InHome` chain with
  stamp <= horizon and no domains chain). `Rebase` is the full rebase (no
  snapshot, no pending commit): domains cleared, baseline := clock; the drain
  after it is `Advance`/`Release` with no pin, which the model may also skip
  (the direct-moving rebase does not drain; a held GC pin keeps entries).
- **Crash/recovery.** RAM chains, writers and readers are lost; Undo recovery
  restores every logged image; the baseline restarts at the clock.

## Invariants

| Invariant | Meaning |
| --- | --- |
| `SnapshotReadsCorrect` | every read returns the newest committed version with stamp <= snapshot, or NONE before creation |
| `InHomeEntryMatchesHome` | whenever the read rule sends a live or future snapshot to the home, the home holds that snapshot's version |
| `CertificationSound` | a writer passes certification only if no version of its object committed after its snapshot |
| `NothingNeededReleased` | for every live snapshot (and the clock) the two sources still answer correctly, and certification of every active writer still sees every conflict |
| `RecoveryCommitted` | right after recovery every home holds its last committed value |
| `GcMarkerReadsCorrect` | the GC marker's E read through the store alone (`read_bytes(id, E)`, E = clock, no commit pending) returns the E version |
| `QuiescentHome`, `TypeOK` | an unlocked object's record holds its last committed value; types |

## Findings: the code's rules are not safe

Three rules of the code fail; each is a case that must report its violation.

1. **Frozen head survives a full rebase** (`mvcc_code_rebase_stale_read`).
   `freeze_head` (`home_versions.rs:825`) leaves the store head `Bytes(v1)` once
   `v2` is published out of place; only the domains' newer stamp hides it
   (`mvcc/in_place.rs:89`). `complete_full_rebase` clears the domains
   (`mvcc/gc.rs:210`) but `release_collapsed_chains_where` (`home_versions.rs:1715`)
   only releases `InHome` chains, so the frozen chain stays and every later
   snapshot reads `v1`. Minimal trace (11 states): in-place prepare on `o1`, abort
   (chain `[(0, InHome)]`); out-of-place prepare (freeze: `[(0, Bytes v0)]`,
   domains `[(pend, v2), (0, v0)]`), write, commit at 1; rebase (domains cleared,
   baseline 1); a snapshot at 1 reads `o1` -> store `Bytes v0`, expected `v2`.
2. **Domains baseline stamp below a newer in-place version**
   (`mvcc_code_domain_baseline_stale_read`, with finding 1 fixed by adoption).
   `prepare_object` gives a new domains chain the baseline entry
   `(coordinator baseline B, current record)` (`mvcc/domains.rs:1159`). If the
   current record holds a version committed in place after B while a store
   chain with an entry stamped below B survived the rebase (the `InHome` branch
   of `register_pre_image_at` keeps the old head stamp, `home_versions.rs:763`),
   a snapshot in `[B, t)` sees the domains' `(B, v_t)` as newer than the store's
   older entry. Trace (17 states): an aborted in-place write leaves
   `[(0, InHome)]` on `o1`; `o2` is created at 1; rebase (B = 1) without the drain;
   an in-place write of `o1` starts, a snapshot at 1 begins, the write commits at 2
   (`[(2, InHome), (0, Bytes v0)]`); an out-of-place prepare of `o1` freezes the head
   and creates the domains chain `[(pend, v4), (1, v3)]`; the snapshot at 1 now
   reads `v3` instead of `v0` (before the out-of-place commit even happens).
3. **The GC marker reads the frozen head** (`mvcc_code_gc_marker_stale`).
   `read_e_through_store` (`retained_view.rs:256`) reads only the store; after
   an out-of-place commit of a store-chained object the newest store entry is
   the frozen older version. Trace (8 states): aborted in-place, out-of-place
   commit at 1; the E read at 1 returns `v0`, the E version is `v2`. A marker that
   traces `v0` instead of `v2` misses references only `v2` holds.

The shortest traces start the store chain with an aborted in-place write; a
committed one gives the same violations a few steps later. Reachability in the
code (from reading it, not reproduced by a Rust test): finding 1 needs only a
full rebase after an out-of-place commit of a store-chained object, since the
drain after `complete_full_rebase` (`state/gc_admission_mvcc.rs:70`) does not
release a `Bytes` head. Finding 2 also needs a store entry stamped below the new
baseline to survive the rebase: the direct-moving rebase
(`state/direct_moving_gc.rs:82`) does not drain, a GC E pin held across the
rebase keeps pre-images, and the drain's error is ignored. Finding 3 needs an
E pin after such an out-of-place commit (`region_runtime/home_store.rs:210`).

**Suggested fixes** (model flags; no Rust was changed):

- `FixRegisterOop` (fixes 1 and 3): an out-of-place publication of a
  store-chained object registers in the store exactly like an in-place write,
  `register_pre_image_at(commit, id, new record, current, predecessor)` in place
  of `freeze_head`. The store head is then always the object's newest version,
  `InHome` keeps meaning "the current record holds this", and neither a
  rebase nor the marker needs the domains.
- `FixRebaseAdopt` (fixes 1 only, alternative): before `complete_full_rebase`
  clears the domains, a store chain whose newest stamp is below the domains'
  newest committed stamp pushes `(that stamp, InHome)`. The marker still reads
  stale bytes before a rebase (`mvcc_adopt_gc_marker_stale`).
- `FixDomainBaseline` (fixes 2): stamp a new domains chain's baseline entry
  `max(coordinator baseline, store newest committed stamp)`, the domains' mirror
  of the store's baseline stamp rule.

## Cases

Constants: `Objs = {o1, o2}` (`o1` exists at stamp 0, `o2` must be created),
`Writers = {w1, w2}`, `Readers = {r1, r2}`, `MaxCommits = 3`, `MaxAborts = 1`,
`MaxCrashes = 1`, `MaxRebases = 1`, `MaxBegins = 6` (begins of writers and readers
together). `safe_mvcc_register_oop_deep` uses `MaxCommits = 4`, `MaxAborts = 2`.
Every finding needs a full rebase; without one the code's rules hold
(`safe_mvcc_code_no_rebase`). The controls and witnesses therefore flip one
rule of the code with `MaxRebases = 0`, so that each violation is attributable to
its rule alone.

| Case | Expected | Distinct states |
| --- | --- | --- |
| `mvcc_code_rebase_stale_read` (code rules) | finding 1: violates `SnapshotReadsCorrect` | - |
| `mvcc_code_domain_baseline_stale_read` (code + adopt) | finding 2: violates `SnapshotReadsCorrect` | - |
| `mvcc_code_gc_marker_stale` (code rules) | finding 3: violates `GcMarkerReadsCorrect` | - |
| `mvcc_adopt_gc_marker_stale` (code + adopt + domain baseline) | adoption does not fix 3: violates `GcMarkerReadsCorrect` | - |
| `safe_mvcc_code_no_rebase` (code rules, no rebase) | all invariants but `GcMarkerReadsCorrect` hold | 4,027,011 |
| `safe_mvcc_adopt` (code + adopt + domain baseline) | all invariants but `GcMarkerReadsCorrect` hold | 9,876,572 |
| `safe_mvcc_register_oop` (code + register oop + domain baseline) | all invariants hold | 8,869,885 |
| `safe_mvcc_register_oop_deep` (same, 4 commits, 2 aborts) | all invariants hold | 62,293,735 |
| `bad_mvcc_no_freeze` (out-of-place publication leaves `InHome`) | violates `InHomeEntryMatchesHome` | - |
| `bad_mvcc_domains_win_tie` | violates `SnapshotReadsCorrect` | - |
| `bad_mvcc_baseline_zero` (`register_pre_image`, stamp 0) | violates `SnapshotReadsCorrect` | - |
| `bad_mvcc_cert_store_only` | violates `CertificationSound` | - |
| `bad_mvcc_release_with_domains` | violates `NothingNeededReleased` | - |
| `redundant_mvcc_release_above_horizon` (release ignores the horizon; adopt + domain baseline, with rebase) | all invariants but `GcMarkerReadsCorrect` hold | 9,876,572 |
| `redundant_mvcc_domains_win_tie` (domains win ties; adopt + domain baseline, with rebase) | all invariants but `GcMarkerReadsCorrect` hold | 11,010,399 |
| `witness_mvcc_domains_read_with_store` | `NoDomainsReadWithStore`: a read is served from the domains while the object has a store chain | - |
| `witness_mvcc_frozen_old_read` | `NoFrozenOldRead`: a snapshot older than an out-of-place version reads the frozen bytes | - |
| `witness_mvcc_conflict_via_domains` | `NoDomainsOnlyConflict`: certification fails only because of the domains stamp | - |
| `witness_mvcc_rollback` | `NoRollback`: recovery rolls a home back | - |

**The tie rule matters only because of the baseline stamp.** In the code a new
domains chain's baseline entry `(B, current record)` can tie with the store's
`(B, older version)`; the store must win (`bad_mvcc_domains_win_tie`). With
`FixDomainBaseline` a tie always pairs the same version, and letting the domains
win is harmless (`redundant_mvcc_domains_win_tie`).

**Release above the horizon is not a reachable bug.** Pruning keeps every entry
above the horizon and the newest at or below it, an abort flip leaves the
predecessor stamped by the registration, and the horizon never decreases, so
every chain that collapses to one `InHome` entry already has its stamp at or below
the horizon. The `stamp <= horizon` test in `release_collapsed_in_place_chains`
is defensive; the no-domains-chain test is the one that matters.

## Abstractions and non-claims (two sources)

- One object per transaction, so "a commit that also promotes objects in place
  publishes every object out of place" is the per-transaction choice `oop`.
  Values are unique writer ids. The out-of-place undo image abstracts the object
  table mapping, which only the commit point makes durable.
- A read, a registration (prepare) and a commit are each one atomic step: reads
  and registrations hold the domains lock, and the store entry and the domains
  version share one commit record. The record write is one step (no `TORN`;
  the base spec covers tearing and the seqlock, which MVCC readers do not use).
- Pruning and release use the exact horizon; the published horizon can only lag
  it, which keeps more. GC pins are not modelled here (the base spec covers
  them); the GC marker is checked as a state invariant at E = clock with no
  commit pending, not as a cycle.
- Certification is checked at prepare; with lock-based policies the object
  lock is held from there to the end of the commit.
- Not modelled here: Redo + MVCC (6b, see `InPlaceMvccRedo.tla`), multi-object transactions, rebase validation
  (`MvccExpectedObjectState::InPlace`), the fault-injection points, residency
  caps.

## Rules a Redo + MVCC model (6b) must check

Modelled in `InPlaceMvccRedo.tla` (next section). With the store head holding uninstalled images, the domains
holding out-of-place versions, and installs gated by `min(snapshot horizon, E)`:

- R6b-1 read composition: newest visible of the two sources, store wins a tie;
  an uninstalled `Bytes` image is a committed version, an `InHome` entry means the
  current record holds it.
- R6b-2 an out-of-place publication of an object with uninstalled images must
  keep every image a snapshot or E needs, and must not let a later install write
  an older image over the new current record (install only the newest image,
  and only into the record it was registered for).
- R6b-3 installs never run ahead of any live snapshot or the E pin
  (`NoInstallWhileNeeded` over both sources).
- R6b-4 certification is the max over both sources, counting uninstalled images.
- R6b-5 after any rebase, no store entry may be stale with respect to the
  cleared domains (finding 1), and new domains baselines are stamped at least at
  the store's newest stamp (finding 2).
- R6b-6 the GC marker's E read returns the E version even when it is out of
  place or uninstalled (finding 3).
- R6b-7 recovery replays exactly the newest committed image per object, and an
  out-of-place version is never overwritten by a replayed older image.

# Redo + MVCC (step 6b): `InPlaceMvccRedo.tla`

Modelled before 6b is implemented, so that the implementation follows checked
rules. It is the Redo variant of `InPlaceMvcc.tla`, with 6a's
`FixRegisterOop` and `FixDomainBaseline` as the baseline rules.

- **Store chain.** An in-place commit registers a pending `Bytes(after)` entry
  (`register_after_image`); the commit point stamps it and logs the image
  durably, tagged with the record it belongs to (`rec[o]`). A committed `Bytes`
  entry above the newest `InHome` entry is an uninstalled image; a frozen
  `Bytes` entry is a copy of a version an out-of-place publication moved away.
- **Install** (`install_images`, unchanged from step 5): candidates are the
  committed uninstalled images above the newest `InHome` entry; the target is
  the newest with stamp <= min(oldest snapshot pin, E pin); home write and flip
  are one step; every older entry goes (older images are superseded) and the
  redo log retires the target and older images.
- **Out of place** (store-chained object): freeze the newest committed `InHome`
  entry into `Bytes(current record)`, push a pending `InHome` for the new record.
  Images left below it are readable pre-images, no longer install candidates.
  Abort removes the pending entry and flips the frozen entry back.
- **Retention.** `PruneBelow` applies the pre-image retention rule below the
  newest committed `InHome` entry; `Release`, `DPrune`, `Rebase` as in the Undo
  spec (drains may be skipped).
- **GC E pin.** `GcPin` (no commit pending) pins E = clock and records the E
  record (`ehome`); the pin gates installs and pruning; `GcRead` is the marker's
  `read_bytes(id, E)`, with `NoChain` reading the record E saw.
- **Crash/recovery.** RAM is lost; recovery undoes an unpublished out-of-place
  record, then replays the newest committed image of the object's current record.
- Writers, readers, certification and creation are as in the Undo spec.

## Invariants (R6b-1..7)

| Invariant | Rule |
| --- | --- |
| `SnapshotReadsCorrect`, `NothingNeededReleased` | R6b-1, R6b-5: every live or future snapshot reads its version from the two sources; certification still sees every conflict |
| `InHomeEntryMatchesHome` | R6b-2: an `InHome` entry a snapshot is sent to describes the current record |
| `InstallsRespectPins` | R6b-3: no install of a stamp above any snapshot or the E pin |
| `CertificationSound` | R6b-4: certification over both sources, counting uninstalled images |
| `GcMarkerReadsCorrect` | R6b-6: every marker read at E returns the E version |
| `RecoveryCommitted` | R6b-7: after recovery every record holds the last committed value |

## Cases

Constants: `Objs = {o1, o2}` (`o1` exists), `Writers = {w1, w2}`, `Readers = {r1, r2}`,
`MaxCommits = 3`, `MaxAborts = 1`, `MaxCrashes = 1`, `MaxRebases = 1`, `MaxGcPins = 1`,
`MaxBegins = 5`; `safe_redo_mvcc_deep` uses `MaxCommits = 4`.

| Case | Expected | Distinct states |
| --- | --- | --- |
| `safe_redo_mvcc` (the 6b rules) | all invariants hold | 18,152,997 |
| `safe_redo_mvcc_deep` (4 commits) | all invariants hold | 50,733,138 |
| `redo_mvcc_code_marker_not_visible` (the marker bails on `NotVisible`, as `retained_view.rs:285` does) | violates `GcMarkerReadsCorrect` | - |
| `bad_redo_install_ignores_snapshots` | violates `NothingNeededReleased` | - |
| `bad_redo_install_ignores_e_pin` | violates `GcMarkerReadsCorrect` | - |
| `bad_redo_install_after_oop` (images below an out-of-place `InHome` stay install candidates) | violates `InHomeEntryMatchesHome` | - |
| `bad_redo_no_freeze` (out-of-place publication leaves the base `InHome`) | violates `InHomeEntryMatchesHome` | - |
| `bad_redo_abort_flips_head` (out-of-place abort flips the head, as `abort_pre_image_locked` does) | violates `InHomeEntryMatchesHome` | - |
| `bad_redo_cert_ignores_uninstalled` | violates `CertificationSound` | - |
| `bad_redo_replay_oldest` | violates `RecoveryCommitted` | - |
| `bad_redo_replay_ignores_record` (an image older than an out-of-place version is replayed) | violates `RecoveryCommitted` | - |
| `bad_redo_marker_reads_home` (an uninstalled pre-E image is read from the home) | violates `GcMarkerReadsCorrect` | - |
| `bad_redo_after_baseline_zero` (`register_after_image` stamps a new chain's base 0) | violates `SnapshotReadsCorrect` | - |
| `bad_redo_unlimited_release` (`drain_after_unpin_with` releases every collapsed chain) | violates `NothingNeededReleased` | - |
| `bad_redo_no_domain_baseline` | violates `SnapshotReadsCorrect` | - |
| `witness_redo_mvcc_uninstalled_read` | an old snapshot reads an uninstalled image | - |
| `witness_redo_mvcc_partial_install` | an install with an intermediate pin: an older image superseded, a newer one left uninstalled | - |
| `witness_redo_mvcc_oop_over_uninstalled` | an out-of-place publication over uninstalled images | - |
| `witness_redo_mvcc_replay` / `_replay_skipped` | recovery replays an image / skips images made dead by an out-of-place version | - |
| `witness_redo_mvcc_marker_uninstalled` | the marker reads an uninstalled pre-E image from the store | - |
| `witness_redo_mvcc_conflict_uninstalled` | certification fails only because of an uninstalled image | - |

## Step-5 Redo rules under MVCC

- **Install the newest eligible image, report older ones superseded: sound.**
  Eligibility is against the minimum pin, so a snapshot pinned at an
  intermediate version keeps every image newer than the oldest pin above the
  target, and the superseded images are older than every pin
  (`witness_redo_mvcc_partial_install` reaches it; the safe cases hold). The
  committer's own snapshot pins its image until it ends, so under MVCC installs
  happen at a later advance, not at publish.
- **`drain_after_unpin_with` is not sound under MVCC.** It releases every
  collapsed chain (`home_versions.rs:1436`); a chain whose object still has a
  domains chain must stay (`bad_redo_unlimited_release`). Redo + MVCC must use the
  limited release, as Undo + MVCC does (`drain_in_place`).
- **`register_after_image` stamps a new chain's base with the store baseline**
  (`home_versions.rs:938`), which is 0: a snapshot older than the object's
  newest version would read the home (`bad_redo_after_baseline_zero`).
- **The marker bails on `NotVisible`** (`retained_view.rs:285`). Under MVCC a
  chain's oldest stamp can be above E for an object E contains: the record moved
  out of place after E and a later in-place write started a chain stamped with
  the domains' newest stamp, or a rebase while E was pinned raised the
  baseline. The E record is then intact and is the E version
  (`redo_mvcc_code_marker_not_visible`). The same holds for Undo + MVCC (from the
  code, not checked in `InPlaceMvcc.tla`, whose marker is not a held pin).
- **`abort_pre_image_locked` flips the head** (`home_versions.rs:903`); under
  Redo an aborted out-of-place publication must flip the frozen entry, which can
  lie below uninstalled images (`bad_redo_abort_flips_head`).
- Not modelled, from reading: `MvccRuntime::advance_in_place`
  (`mvcc/in_place.rs:133`) calls `advance_all` with no writer, so under Redo an
  install at snapshot finish has no sink (the region store has no writer); it
  must request `install_service` instead. Images made dead by an out-of-place
  publication are never installed, so their `InstallGroup`s must be retired as
  superseded (at that publication or when pruned), or `redo_groups_retained`
  holds their log blocks forever.

## Abstractions and non-claims (Redo + MVCC)

- As for the Undo spec, plus: a record's identity (`rec[o]`) changes only with an
  out-of-place publication; the redo log is the per-object list of retained
  committed images; `InstallGroup`s, multi-object transactions, the install
  policy batch and the redo log chunk retirement are not modelled.
- The marker reads at a held E pin (taken with no commit pending) while
  commits, installs and rebases continue; its `NoChain` read is the record E saw.

# Relocation and the marker fallback guard: `InPlaceMvccGuard.tla`

Undo + MVCC as implemented by `7d1b50d61e` and `ba81073f58`: `InPlaceMvcc.tla`
with `FixRegisterOop` and `FixDomainBaseline` built in, plus the two details
that spec abstracts.

- **Records.** Each object has records `0..MaxRecs` (`mem[o][r]`); `cur[o]` is the
  record the object table maps, `loc[o]` the record the store chain stands for
  (`ObjChain::home`, set by registration). An out-of-place publication writes a
  fresh record before the commit point; then, in order: commit point (no abort
  after it), install (`cur` moves), `relocate_home` (`loc` moves, head still
  pending), stamp. Readers' `InHome` reads go through the object table
  (`cur`), the marker's through `loc`.
- **E pin and marker.** `GcPin` (no commit pending) pins E = clock and records
  E's records (`erec`); commits, installs, pruning and rebases continue; `GcRead`
  is `read_e_through_store` for an E inventory member: `NoChain` reads the E
  record; `NotVisible` reads the E record only if it is not `loc`
  (`home_location`), else fails the cycle (`retained_view.rs:286`).
- **Rebase** (`RebaseMode`): `"code"` ignores the E pin; `"forbid"` (the step-7
  rule) requires none; `"clamp"` keeps the baseline at or below a held E pin.
- Crash and recovery are left out (checked in `InPlaceMvcc.tla`).

Invariants: `SnapshotReadsCorrect`, `CertificationSound`, `NothingNeededReleased`
as before; `GcMarkerReadsCorrect` (a marker read that returns, returns the E
version); `GcMarkerNeverFails` (the guard never fails the cycle);
`InHomeLocationLive` (a committed `InHome` entry, the only kind a reader or the
marker follows, stands for the live record); `LocationSound` (the chain's record
is the live record except between the install and the relocation of a pending
publication, whose record is durable).

## Results

Constants: `Objs = {o1, o2}` (`o1` exists), 2 writers, 2 readers, 1 E pin,
`MaxCommits = 3`, `MaxAborts = 1`, `MaxBegins = 5`, `MaxRecs = 3`, `MaxRebases = 1`
(0 for `safe_guard_no_rebase`).

| Case | Expected | Distinct states |
| --- | --- | --- |
| `safe_guard_no_rebase` (the code, no rebase) | all invariants hold | 8,443,024 |
| `safe_guard_step7` (no full rebase while an E pin is held) | all invariants hold | 23,085,876 |
| `guard_code_rebase_while_pinned_fails` (the code) | violates `GcMarkerNeverFails` | - |
| `guard_code_rebase_while_pinned_reads` (the code) | violates `GcMarkerReadsCorrect` | - |
| `guard_clamp_rebase_reads` (baseline clamped to E) | violates `GcMarkerReadsCorrect` | - |
| `bad_guard_fallback_unguarded` (fallback without the guard, code rebase) | violates `GcMarkerReadsCorrect` | - |
| `bad_guard_relocate_early` (relocation before the commit point) | violates `GcMarkerReadsCorrect` | - |
| `bad_guard_stamp_before_relocate` (stamped, relocation lost) | violates `GcMarkerReadsCorrect` | - |
| `witness_guard_fallback_read` | `NoFallbackRead`: the guard allows a fallback read | - |
| `witness_guard_window_read` | `NoWindowRead`: a read between install and stamp | - |
| `witness_guard_relocated_read` | `NoRelocatedRead`: a marker read of a chain relocated away from E's record | - |

**Relocation is sound as ordered.** No reader or marker follows a pending entry,
and every committed `InHome` entry stands for the live record in all safe runs.
The chain's record lags the live one only between the install and the
relocation, while the head is still pending, and it moves only after the commit
point. Both orderings matter: relocating before the commit point then aborting
leaves the flipped-back `InHome` on a discarded record, and stamping before the
relocation, if the relocation is then lost, leaves a committed `InHome` on the old record.

**The guard is sound only without a rebase above a held E pin.** Without a
rebase it always allows the read, and the read is correct
(`safe_guard_no_rebase`). With the code's rebase (21-state trace,
`guard_code_rebase_while_pinned_reads`):
1. E is pinned at 0; `o2` is created at 1; a full rebase raises the baseline to 1.
2. An in-place write of `o1` commits at 2. Its chain `[(2, InHome), (1, Bytes v0)]`
   stands for E's record 0 and starts above E; record 0 now holds `v2`.
3. An out-of-place publication of `o1` is prepared, committed and installed, and the
   chain is relocated to record 1.
4. The marker at E: `NotVisible`; the guard sees record 1, not 0, and reads record
   0, `v2`; the E version is `v0`.

Before step 3 the guard fails the cycle (`guard_code_rebase_while_pinned_fails`,
13 states); relocation turns that failure into a silent wrong read. Clamping the
baseline to E does not help (`guard_clamp_rebase_reads`): after the rebase clears
the domains, a chain started over an object published out of place after E is
stamped E and holds the post-E version.

**Step-7 rule.** No full rebase while an E pin is held
(`safe_guard_step7`). In the code, `with_persistent_gc_admission`
(`state/gc_admission_mvcc.rs:61`) rebases in every mode but `RetainedTrace` and
`RetainedPreparation`, and the mode depends only on `max_slices` and the cycle
phase (`state.rs:7199`): a call with `max_slices = None` while the trace is
unfinished, or a preparation call with `max_slices != Some(1)`, gets `Durable`
admission and rebases with the pin (taken at `state.rs:7617`, released at
`Finalized`, `region_runtime.rs:2003`) still held. The direct-moving rebase
(`state/direct_moving_gc.rs:78`) also does not look at the pin. The
model lets the marker read at any time while the pin is held; whether a code
path reads E after user commits that followed such a rebase depends on the
call sequence and was not traced in Rust.
