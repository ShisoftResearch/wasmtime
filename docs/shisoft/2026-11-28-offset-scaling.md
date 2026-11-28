# Offset commits: scaling with worker count

Date: 2026-11-28. Branch `fix/offset-commit-scaling-2026-11-28`, worktree
`.worktrees/offset-scaling-2026-11-28`, from the main line `159d469c32` and
rebased onto `53e47140b2` (a test-only change in between); every measurement
compares against `159d469c32`.
The user's bar: "make sure it is reasonably designed for good performance,
like multi-transactions can scale with thread count". This round removes the
serialising points that the logging cost model found on persistent offsets
(`2026-11-27-logging-cost-model.md`, scheme-neutral items N2, N3 and N5,
called S2, S3 and S5 here), and models the one that remains (Zero's
direct-chain publication gate) for the user to decide on.

Paths are relative to `crates/wasmtime/src/runtime/` unless they start with
`crates/` or `docs/`.

## 1. Summary

- **S2 (Undo/Redo object commits on offsets) — fixed.** Every commit that
  wrote an existing object was classed `NativeGraph` and waited at the
  direct-chain publication gate, one commit per region runtime from
  admission to the end of the commit, although an Undo/Redo commit that only
  overwrites homes publishes no chain record. Such commits are now
  `NativeInPlace` and take no gate. The strict direct address space a direct
  commit built up to three times per commit (64 µs each at 1 worker, 270 µs
  at 8: storage operation lock, drained commits, every arena locked) is now
  built once per log and reused.
- **S3 (Zero on offsets, GC off) — fixed.** Not chain growth: every direct
  record batch (each Zero offset commit, and each promotion under Undo and
  Redo) reserved and wrote its records under *exclusive maintenance*: the
  storage operation lock, a drain of every worker's commits, a lock on every
  one of the region's 65,536 arenas and a refresh of the whole image (a
  rebuild whenever another worker had stored), twice per commit. They now run
  under the commit handle, as ordinary data appends do.
- **S5 (linear memory on offsets) — fixed.** The backing-wide byte-access
  `RwLock` (forward-cell exclusion) taken in write mode by every mapped read
  and write was the cause. The first striped version (WIP fix 2) did not
  help: reads were still exclusive, granules mapped to stripes by modulo put
  every worker's arena-aligned blocks on one stripe, and the header and block
  table that every commit reads and writes sat on that stripe. Now: reads
  share with reads, granules are hashed to stripes, and a region exempts its
  header and block table (no forward cell lives there; a cell access there is
  refused).
- **Remaining limit: Zero on offsets.** Every Zero offset commit still passes
  the global direct-chain publication gate (and, under MVCC, the
  coordinator's single outstanding timestamp reservation). A per-object gate
  design is written up and model-checked (section 5); it was implemented
  afterwards (`2026-11-28-zero-offset-gate.md`).

Measured (section 4; 8 workers, Optane, node 0, 5 repetitions):

| cell | base | fix | throughput scaling 1 → 8 workers (base → fix) |
| --- | ---: | ---: | --- |
| single-version Undo, object | 2,454 µs | 195 µs | 0.34x → 3.07x |
| single-version Redo, object | 2,551 µs | 201 µs | 0.34x → 2.78x |
| MVCC Undo, object | 2,398 µs | 101 µs | 0.33x → 5.47x |
| MVCC Redo, object | 2,623 µs | 168 µs | 0.31x → 3.26x |
| single-version Zero, object | 113,286 µs | 2,536 µs | 0.16x → 0.29x |
| MVCC Zero, object | 97,881 µs | 2,172 µs | 0.20x → 0.32x |
| single-version linear memory (Zero / Undo / Redo) | 352 / 333 / 328 µs | 54 / 52 / 55 µs | 0.8-1.1x → 5.3-5.8x |

Zero A/B (14 cases): all within 3 % (worst +2.1 %). The 10 offset lib
suites pass with only the added tests. At 1 worker linear-memory commits
are about 2 µs (+5.6 %) slower (section 4).

## 2. Causes, with the wait timers

All attribution runs: release lib test binaries, `logging_cost_*_profile`
with `WASMTIME_TX_COST_PROBE=1 WASMTIME_TX_PROFILE_WAITS=1` (steps and
waits per commit, mean over workers). `diag1` and `diag2` ran on node 0 under
the timing guard; `diag-n1` ran on node 1 for attribution only (another
agent's load on node 1: absolute numbers are higher, the split is what
counts).

### S2: the direct-chain gate and the strict address space

`diag1` (base `159d469c32`), single-version Undo, one object per commit:

| | 1 worker | 8 workers |
| --- | ---: | ---: |
| mean latency | 189 µs | 5,647 µs |
| `dc.gate_wait` (wait timer `w_direct_chain_gate`) | — | 4,579 µs |
| `dc.address_space` (`direct_address_space`) | 64 µs | 269 µs |

The gate (`TransactionRegionRuntime::begin_direct_chain_publication`) is one
flag under the GC-state mutex; `PreparedDirectCommit::acquire` took it for
every `NativeGraph` commit and the guard lived to the end of the commit.
`prepare_direct_commit` classified a commit `NativeGraph` whenever it staged
any object, so Undo and Redo commits that only overwrite homes took it too.

### S3: exclusive maintenance on every direct record batch

`diag-n1`, single-version Zero, 1 worker, 400 commits, with sub-steps of the
publication (`pr.*`) and of the direct append (`pa.*`):

| step | probe3 (before) | probe4 (after) |
| --- | ---: | ---: |
| `pa.prepare_records` (reserve the batch) | 3,178 µs | 31 µs |
| `pa.write_records` | 87 µs | 11 µs |
| mean latency | 3,535 µs | 258 µs |

`DurableRegionLog::prepare_direct_records_with_lease` used
`with_shared_allocator_lock`, which is `with_shared_storage_lock` ("exclusive
maintenance: the file's operation lock plus every arena") plus
`refresh_from_image`; `write_native_direct_records` used
`with_shared_storage_lock`. `exclusive_arenas` locks every arena of the
16 GiB region (64-block arenas: 65,536 locks) and `drain_commits` waits for
every admitted commit of every worker. The refresh rebuilds the whole image
when other handles have stored. The mild growth with commit count (2.1 ms at
100 commits, 3.5 ms at 1,600) is the refresh and first-fit allocation over
more used blocks, not the version chains: the chain walk is a few µs
(`pr.chain_plan` 25-31 µs at 1 worker, including the tail and pins).

### S5: byte-access exclusion

Single-version Undo, linear memory, 8 workers (`diag2` node 0 for base and
fix2; `diag-n1` for the later steps):

| build | mean | byte-access waits | of which on the hottest stripe |
| --- | ---: | ---: | ---: |
| base (`RwLock`, write mode for every copy) | 325 µs | (not timed) | — |
| fix2 (256 stripes by modulo, reads exclusive) | 294 µs | 129 µs (`w_map_bytes_slice`) | — |
| probe3 (fix2, per-stripe timers, node 1) | 801 µs | 473 µs | 458 µs (stripe 0) |
| probe4 (reads share, node 1) | 457 µs | 208 µs | 178 µs (stripe 0) |
| probe6 (hashed stripes + metadata exemption, node 1) | 174 µs | 31 µs | 0.4 µs (no hot stripe; all stripe waits ~3 µs) |

Granules on stripe 0 under modulo: the header (granule 0), the start of the
block table, and every 256th block, which includes the first block of every
fourth 64-block arena, where each worker's streams start
(`diag_s0_write_g#8192`, `#16384`, ... in `p5-undo-tmemory-w8.log`).
Stripe 0 was taken about 55 times per commit per worker. In probe6 the
"byte-access waits" column is the time inside the byte-access calls (31 µs);
the stripes themselves account for about 3 µs of it, the rest is the
timers' own clock reads.

## 3. Fixes and safety arguments

### Fix 1: `DirectCommitMode::NativeInPlace` (`transaction/state/direct_refs.rs`)

A commit is `NativeInPlace` when the build's logging scheme writes homes in
place on offsets (`HOMES_NEED_IN_PLACE_LOG`), the log supports in-place homes,
and every staged object is a committed persistent object with a mapped
record source (`ObjectTable::object_home_update` finds its home), with no
local or escaped object, no promotion and no root change
(`direct_commit_writes_only_homes`). It takes no gate
(`PreparedDirectCommit::acquire` returns `None`). The classification is
rechecked in `validate_pending` (after certification) and `validate` (no
object, global or table publication, no root delta), before any durable
effect; a mismatch fails the commit.

What the gate orders, and why an in-place commit needs none of it (checked
against the code, not only the WIP argument):

1. **Chain tails and forward-cell installs** (`prepare_direct_chain_plan`,
   `install_direct_chain_members`): only for objects with a new chain record.
   An in-place commit has no object publication, so
   `publish_object_publications_before_commit_with_markers` and the chain
   plan are not run (`durable_publications` is empty, or only tmemory sizes,
   which take no tail).
2. **Chain timestamps** (`next_timestamp`, MVCC `reserve_timestamp`): taken
   only when `written` is non-empty in `prepare_direct_chain_plan`.
3. **Registry births and member ordinals**: none.
4. **Local-handle relocation**: requires a promotion; excluded.
5. **GC exclusion**: the gate guard held a user region permit. An in-place
   commit holds the bound publication's user permit
   (`prepare_publication_target`) from `durable_publication_ids` to the end
   of publication, and its home pins (`chain_source_pins`, still taken in
   `prepare_direct_commit`) from preparation to `finish_direct_chain_outcome`,
   so persistent GC (`begin_persistent_gc` needs `user_commits() == 0`) and
   retirement cannot touch its homes. Moving GC and recovery installation
   need no user permit either (`recovered_install.rs` checks
   `user_commits() == 0`). This is the object table's protection; the table
   addressing runs the same in-place commit path with no gate.
6. **Readers of homes and concurrent writers**: the concurrency policy's
   write exclusion orders writers of one home, exactly as on the object
   table; home after-images are encoded from other objects' current records
   (`finalize_direct_home_images`), which under Undo/Redo on offsets never
   move (a home is a singleton chain; only an exclusive moving cycle moves
   it).
7. **Uncertain outcome**: a `NativeGraph` commit keeps the gate quarantined.
   An in-place commit keeps its publication in `RecoveryRequired` with its
   user permit (`BoundPublication`), and `quarantine_active_publication_for_recovery`
   closes user admission for every Store, as for the object table; moving
   retirement resume requires `active_publication.is_none()`.
8. **MVCC**: the in-place commit certifies (granule-level permit) and then
   waits in `coordinator.publish()` for any outstanding reservation. The
   reservation owner (a `NativeGraph` commit) certified before it reserved
   (`mvcc_commit.rs`: admission, then certification, then the durable step
   that reserves), so it needs nothing the in-place commit holds: no wait
   cycle.
9. **Recovery ordering**: in-place commits' durable effects are image records,
   homes and the LP, ordered by the region's object image clock, the same as
   on the object table; no chain timestamp is involved.

Test: `in_place_offset_tests::a_home_only_commit_takes_no_publication_gate`
holds the gate on the main thread; a home-only commit on another thread
completes, a promotion commit waits until the gate is dropped. Passes under
Undo (and in the offset Undo/Redo suites below).

### Fix 2: `ByteAccessStripes` (`vm/memory/tmemory/block_region/append_policy/capture/byte_access.rs`)

Final design: 64 stripes of one cache line each, granules (4 KiB) hashed to
stripes; three classes
(write alone, reads together, cell accesses together); a waiting write stops
new reads and cell accesses, a waiting cell access stops new reads; stripes
taken in ascending order; a panic while holding poisons the stripes. Each
stripe is one atomic word (holders and waiters per class, poison flag): an
uncontended access is one compare-and-swap to take and one atomic
subtraction to release, and only waiters use the stripe's mutex and
condition variable (a waiter registers under the mutex and holds it until
it sleeps; a release that sees a waiter takes the mutex to wake it, so no
wake-up is lost). An access within one granule takes its stripe directly;
longer ones collect their stripes in a 64-bit set. 64 rather than 256
stripes: a reader touches one line per stripe it takes, and with 256 padded
stripes (32 KiB) read-heavy single-thread Zero offset reads were 3-7 %
slower in the A/B (section 4); the
region exempts its header and block table
(`sync_arena_versions` → `exempt_cell_free_prefix(reserved_metadata_blocks *
BLOCK_SIZE)`), and a cell access inside them is refused. Safety: two
overlapping accesses share a granule and so a stripe, so a non-atomic access
never overlaps an atomic one, and two non-atomic accesses overlap only if
both read; neither pair is a data race. The exempt bytes never hold a cell,
so exempting them removes only exclusion between non-atomic accesses, which
object-table builds never had and which the higher-level protocols (arena
locks, streams owned by one handle) provide. Model:
`docs/shisoft/offset-forward-chain-model/mapping-lock/StripedMappingCell.tla`
(`NoRace` and deadlock freedom; the symmetric-wait mutant deadlocks, the
first-granule mutant races; README there). Unit tests in `byte_access.rs`
(10, including a contention stress test of all three classes) and the
existing mapping-lock, forward-cell and immutable-read tests.

### Fix 3: cached strict `DirectAddressSpace` (`transaction/persist/direct_address.rs`)

`TxDurableLog::direct_address_space` keeps the space in a per-log slot and
reuses it when the runtime is the same instance, the incarnation is the
same and `block_meta(0)` still validates. The space holds only the mapped
source (a metadata clone), its key, incarnation and geometry
(`MappedGcReadBackend` has no snapshot), and every resolve revalidates the
execution owner, incarnation and header; the user reader cache
(`direct_user_address_space`) already reused the same contents. The
exclusive locks `gc_reader_regions` took only made the view read
consistent; no caller relied on them as a barrier (tails are ordered by the
gate, user reads by admission). Counter risk: the `cfg(test)` read counters
live in the space, so they now accumulate across calls on one log; every
test that reads them takes before/after deltas
(`persist/direct_address.rs` tests), and the user reader has its own
counters (`scoped.rs` test of a fresh descriptor on a reopened log). The
direct-address tests (64) pass.

### Fix 4: direct record batches under the commit handle (`transaction/persist/direct_append.rs`)

`DirectRecordBatch` records the admission it was reserved under
(`BatchAdmission::Commit` for a publication, `Maintenance` for a moving GC
copy) and its write takes the same one. A publication's batch is its own
commit work on its own stream: the native `prepare_direct_records` checks its
stream tail, allocates the chunk through `alloc_chunk_for_kind_with_initializer`
(only inside arenas held locked, re-reading a stale arena with
`resync_arenas`), and writes only its own chunks, the same as
`append_data_record`, which already ran under the commit handle on the same
physical stream (non-object publications of the same batch).
`with_commit_handle` still refreshes exclusively when a control capture
changed the append policy. The batch keeps its native mutation guard across
serialization, as before. The moving GC path is unchanged.

### Test-only instrumentation

Probe marks `dc.*` (direct commit preparation), `pr.*` (publication
sub-steps), `pa.*` (direct append sub-steps), the wait timers
`w_direct_chain_gate`, `w_map_bytes_*` and `w_stripe#n`, and the tmemory
profile's waits output, all `cfg(test)` or compiled to nothing outside tests
(`wait_timer` reads no clock unless `WASMTIME_TX_PROFILE_WAITS=1` in a test
build).

## 4. Numbers

### Worker sweeps (before/after)

`logging_cost_object_commit_profile` (one object per commit, disjoint objects,
400 commits after 100 warm-up per worker) and
`logging_cost_tmemory_commit_profile` (one granule per commit, 1,000
commits), release lib test binaries of base `159d469c32` and the final code,
Optane fsdax, node 0, probe and wait timers off. 5 repetitions; within a
repetition each (cell, workers) pair runs base and fix back to back, order
alternating with the repetition, cells rotated; each repetition is one
`timing-guard.sh` batch per kind (`evidence/sweep/`, `sweep.txt`; 450 runs,
all rc=0). Latency: median over repetitions of the mean over workers of
the per-commit mean. Paired %: median over repetitions of fix/base, with a
bootstrap 95 % CI. Throughput: sum over workers of 1/wall-time per commit;
scaling: its median at *w* workers over its median at 1 worker, bootstrap
95 % CI.

Object commits:

| cell | workers | base µs | fix µs | paired % [95% CI] | base commits/s | fix commits/s | base scaling [CI] | fix scaling [CI] |
| --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |
| sv.offset.zero | 1 | 2228.9 | 90.0 | -95.9 [-96.0, -95.7] | 448 | 10674 | 1.00 [0.99, 1.01] | 1.00 [0.93, 1.08] |
| sv.offset.zero | 2 | 17692.2 | 284.2 | -98.4 [-98.6, -97.8] | 113 | 6884 | 0.25 [0.25, 0.25] | 0.64 [0.47, 0.79] |
| sv.offset.zero | 4 | 43869.6 | 1237.1 | -97.2 [-97.3, -97.1] | 91 | 3198 | 0.20 [0.20, 0.21] | 0.30 [0.30, 0.32] |
| sv.offset.zero | 8 | 113285.7 | 2536.0 | -97.8 [-97.9, -97.5] | 72 | 3140 | 0.16 [0.15, 0.23] | 0.29 [0.29, 0.36] |
| sv.offset.zero | 16 | 291817.0 | 5279.7 | -98.3 [-98.5, -98.0] | 80 | 3037 | 0.18 [0.15, 0.19] | 0.28 [0.26, 0.34] |
| sv.offset.undo | 1 | 99.4 | 74.9 | -30.4 [-33.0, -1.6] | 9698 | 12636 | 1.00 [0.92, 1.08] | 1.00 [0.77, 1.31] |
| sv.offset.undo | 2 | 276.7 | 84.6 | -69.5 [-70.7, -67.5] | 7083 | 22533 | 0.73 [0.70, 0.79] | 1.78 [1.53, 2.33] |
| sv.offset.undo | 4 | 1294.0 | 98.2 | -92.4 [-92.7, -89.3] | 3061 | 38979 | 0.32 [0.30, 0.50] | 3.08 [2.68, 4.03] |
| sv.offset.undo | 8 | 2454.3 | 194.6 | -92.3 [-92.7, -91.4] | 3262 | 38845 | 0.34 [0.31, 0.42] | 3.07 [2.72, 4.02] |
| sv.offset.undo | 16 | 4826.2 | 415.4 | -91.3 [-91.6, -90.8] | 3331 | 36380 | 0.34 [0.33, 0.40] | 2.88 [2.55, 3.76] |
| sv.offset.redo | 1 | 103.4 | 70.2 | -32.1 [-47.2, -20.8] | 9308 | 13482 | 1.00 [0.80, 1.26] | 1.00 [0.89, 1.12] |
| sv.offset.redo | 2 | 271.5 | 90.1 | -67.0 [-70.5, -57.4] | 7219 | 21172 | 0.78 [0.73, 1.02] | 1.57 [1.46, 1.78] |
| sv.offset.redo | 4 | 1289.6 | 104.4 | -91.5 [-92.1, -90.5] | 3071 | 36056 | 0.33 [0.31, 0.41] | 2.67 [2.33, 3.00] |
| sv.offset.redo | 8 | 2551.0 | 200.5 | -92.2 [-92.5, -91.7] | 3132 | 37499 | 0.34 [0.31, 0.44] | 2.78 [2.68, 3.13] |
| sv.offset.redo | 16 | 5053.2 | 409.3 | -91.9 [-92.4, -91.4] | 3165 | 36913 | 0.34 [0.31, 0.43] | 2.74 [2.61, 3.08] |
| mvcc.offset.zero | 1 | 2194.2 | 83.4 | -96.2 [-96.3, -95.8] | 455 | 11416 | 1.00 [0.98, 1.02] | 1.00 [0.92, 1.09] |
| mvcc.offset.zero | 2 | 17508.3 | 269.2 | -98.5 [-98.8, -98.3] | 114 | 7226 | 0.25 [0.25, 0.25] | 0.63 [0.56, 0.79] |
| mvcc.offset.zero | 4 | 40750.9 | 982.9 | -97.5 [-97.6, -97.3] | 98 | 4118 | 0.22 [0.21, 0.37] | 0.36 [0.32, 0.51] |
| mvcc.offset.zero | 8 | 97880.9 | 2172.1 | -97.8 [-97.9, -97.7] | 91 | 3657 | 0.20 [0.19, 0.22] | 0.32 [0.31, 0.35] |
| mvcc.offset.zero | 16 | 299840.5 | 4326.1 | -98.5 [-98.7, -98.5] | 74 | 3704 | 0.16 [0.15, 0.18] | 0.32 [0.31, 0.40] |
| mvcc.offset.undo | 1 | 94.6 | 70.4 | -33.5 [-51.3, -24.3] | 10085 | 13205 | 1.00 [0.64, 1.56] | 1.00 [0.78, 1.27] |
| mvcc.offset.undo | 2 | 208.9 | 80.6 | -63.5 [-68.5, -60.6] | 9331 | 23215 | 0.93 [0.77, 1.44] | 1.76 [1.57, 2.24] |
| mvcc.offset.undo | 4 | 1076.9 | 89.7 | -92.0 [-92.3, -90.3] | 3679 | 42568 | 0.36 [0.33, 0.58] | 3.22 [2.88, 4.11] |
| mvcc.offset.undo | 8 | 2397.6 | 100.5 | -95.8 [-96.0, -95.7] | 3318 | 72261 | 0.33 [0.32, 0.51] | 5.47 [4.85, 6.98] |
| mvcc.offset.undo | 16 | 4945.3 | 210.0 | -95.7 [-95.9, -94.8] | 3230 | 66844 | 0.32 [0.31, 0.50] | 5.06 [4.34, 6.45] |
| mvcc.offset.redo | 1 | 97.5 | 70.0 | -26.6 [-37.8, -0.4] | 9779 | 13343 | 1.00 [0.92, 1.09] | 1.00 [0.69, 1.44] |
| mvcc.offset.redo | 2 | 279.2 | 84.0 | -66.3 [-71.8, -62.9] | 7001 | 22118 | 0.72 [0.68, 0.88] | 1.66 [1.40, 2.27] |
| mvcc.offset.redo | 4 | 1284.7 | 104.4 | -91.6 [-92.7, -89.6] | 3075 | 35757 | 0.31 [0.30, 0.45] | 2.68 [2.47, 3.84] |
| mvcc.offset.redo | 8 | 2622.8 | 167.5 | -93.7 [-94.0, -93.0] | 3036 | 43458 | 0.31 [0.30, 0.34] | 3.26 [3.01, 4.52] |
| mvcc.offset.redo | 16 | 5637.8 | 427.4 | -92.4 [-93.8, -92.2] | 2853 | 34815 | 0.29 [0.26, 0.33] | 2.61 [2.30, 3.88] |

Linear memory (single-version cells; the MVCC linear-memory kernel shares one
`TMemory` between workers, N4 of the cost model, so it is not a scaling
measurement):

| cell | workers | base µs | fix µs | paired % [95% CI] | base commits/s | fix commits/s | base scaling [CI] | fix scaling [CI] |
| --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |
| sv.offset.zero | 1 | 34.2 | 36.3 | +5.6 [+1.9, +15.6] | 27373 | 25835 | 1.00 [0.99, 1.01] | 1.00 [0.92, 1.09] |
| sv.offset.zero | 2 | 57.5 | 43.1 | -25.6 [-26.9, -21.7] | 33124 | 43389 | 1.21 [1.17, 1.22] | 1.68 [1.56, 1.83] |
| sv.offset.zero | 4 | 135.0 | 46.3 | -65.5 [-68.8, -65.0] | 29008 | 80726 | 1.06 [0.97, 1.08] | 3.12 [2.99, 3.40] |
| sv.offset.zero | 8 | 352.4 | 54.1 | -84.6 [-84.9, -82.4] | 22490 | 138681 | 0.82 [0.79, 0.94] | 5.37 [5.12, 5.85] |
| sv.offset.zero | 16 | 687.7 | 72.1 | -89.8 [-90.4, -89.1] | 23161 | 211812 | 0.85 [0.78, 0.86] | 8.20 [7.76, 8.93] |
| sv.offset.undo | 1 | 35.0 | 37.8 | +8.2 [-12.4, +50.0] | 26878 | 24807 | 1.00 [0.88, 1.14] | 1.00 [0.72, 1.39] |
| sv.offset.undo | 2 | 57.8 | 42.7 | -25.1 [-30.6, -24.3] | 33059 | 43734 | 1.23 [1.13, 1.40] | 1.76 [1.59, 2.45] |
| sv.offset.undo | 4 | 134.3 | 46.2 | -65.5 [-67.0, -63.9] | 29160 | 80753 | 1.08 [1.06, 1.24] | 3.26 [3.01, 4.53] |
| sv.offset.undo | 8 | 332.8 | 52.1 | -84.3 [-86.9, -83.3] | 23826 | 144627 | 0.89 [0.71, 1.01] | 5.83 [5.38, 8.11] |
| sv.offset.undo | 16 | 660.3 | 69.3 | -89.6 [-91.4, -89.2] | 24122 | 218916 | 0.90 [0.72, 1.02] | 8.82 [8.15, 12.28] |
| sv.offset.redo | 1 | 41.1 | 36.1 | +5.6 [-29.9, +36.6] | 22787 | 25931 | 1.00 [0.79, 1.27] | 1.00 [0.66, 1.52] |
| sv.offset.redo | 2 | 58.7 | 42.1 | -28.3 [-29.2, -24.6] | 32511 | 44273 | 1.43 [1.18, 1.77] | 1.71 [1.66, 2.60] |
| sv.offset.redo | 4 | 133.0 | 48.3 | -63.9 [-65.3, -63.2] | 29420 | 77247 | 1.29 [1.07, 1.60] | 2.98 [2.93, 4.57] |
| sv.offset.redo | 8 | 328.4 | 54.8 | -83.4 [-84.6, -82.2] | 24124 | 136513 | 1.06 [0.88, 1.31] | 5.26 [5.05, 8.03] |
| sv.offset.redo | 16 | 668.1 | 73.7 | -89.3 [-89.7, -87.9] | 23843 | 206219 | 1.05 [0.87, 1.30] | 7.95 [7.57, 12.48] |

Reading the tables:

- **Undo and Redo objects** now scale: at 8 workers 37-72 thousand commits/s
  against about 3 thousand (latency -92 to -96 %); throughput grows 2.8-5.5x
  from 1 to 8 workers, where base *fell* to 0.3x. They flatten between 8 and
  16 workers (2.6-5.1x at 16): the remaining shared steps of section 6
  (`sv.gc_observe`, home pins, the object directory).
- **Zero objects** are 96-98.5 % faster per commit at every worker count
  (2.2 ms to 90 µs at 1 worker, S3), but still do not scale: throughput falls
  to 0.3x at 8 workers, as every commit passes the direct-chain gate. That
  is the design limit of section 5.
- **Linear memory** scales: 5.3-5.8x at 8 workers and 8-9x at 16 (base
  0.8-1.1x); latency at 16 workers -89 to -90 %. At 1 worker the fix is
  slower: Zero +5.6 % [+1.9, +15.6] (34.2 to 36.3 µs), Undo and Redo +5.6
  to +8.2 % with CIs that include 0. A linear-memory commit makes about 120
  mapped accesses (diag2), so the byte-access path costs about 15-20 ns per
  access more than the single uncontended `RwLock` (more data-area
  accesses now pay a stripe each, and one stripe word per access line
  instead of one shared line). Not fixed here (section 6).

### Zero A/B (14 cases)

Protocol of `2026-11-23-small-correctness-fixes.md` (offset-read-cost
harness, release, CGU 16; CPU 14; Optane fsdax data dir; tree order rotated
per round; cold 3 x 20 and warm 3 x 6 rounds, table warm 3 x 6, pooled;
`aabase` is a byte copy of `base` as the A/A control; every batch under
`timing-guard.sh`). Median ns per call, fix against base, bootstrap 95 % CI
(`evidence/ab-final/matrix.txt`, `table.txt`; 1,134 runs, all rc=0):

| case | fix vs base | A/A |
| --- | --- | --- |
| mvcc alias | -0.6% [ -2.6, +1.1] | -0.4% |
| mvcc array_scalar | +0.3% [ -0.8, +2.3] | +1.7% |
| mvcc cold_transactions | -2.6% [ -3.6, -1.3] | -1.0% |
| mvcc round_robin | -0.4% [ -2.4, +2.0] | -0.5% |
| mvcc scalar_cast | +1.8% [ -1.0, +4.2] | +0.6% |
| mvcc scalar_precast | +1.8% [ -0.9, +4.3] | +1.8% |
| offset alias | +0.6% [ +0.0, +2.0] | -0.1% |
| offset array_scalar | +1.7% [ +0.0, +3.5] | +0.4% |
| offset cold_transactions | +0.6% [ -0.0, +1.5] | +0.1% |
| offset round_robin | +1.3% [ -0.8, +3.4] | +1.2% |
| offset scalar_cast | +2.1% [ -0.0, +4.1] | -0.8% |
| offset scalar_precast | -3.0% [ -4.2, -1.2] | +3.4% |
| table cold_transactions | +1.7% [ +0.5, +2.6] | -0.2% |
| table scalar_cast | +0.4% [ -1.2, +1.8] | +0.0% |

All 14 cases are within 3 % (worst `offset scalar_cast` +2.1 %; the A/A
control's worst is +3.4 %, `offset scalar_precast`, the run-to-run noise of
that case). Earlier versions of the byte-access exclusion failed this check
and were changed (all in `evidence/`):

| version | worst offset cases | cause |
| --- | --- | --- |
| v1 (`ab-final-v1`): mutex per stripe, 256 stripes, stripe set by scanning all 256 | `offset cold_transactions` +10.3 %, `array_scalar` +4.8 % | a 256-step loop on every mapped access |
| v2 (`ab-final-v2`): one atomic word per stripe, 256 stripes of 128 bytes | `mvcc scalar_precast` +6.7 %, `offset scalar_cast` +4.8 % | 32 KiB of lock lines in the readers' working set |
| v3 (`ab-final-v3`): 64 stripes of 64 bytes, slim guard | `offset scalar_cast` +4.8 %, `alias` +3.8 % | the fast path was not inlined into the mapping's accessors (CGU 16) |
| v4 (final, `ab-final`): v3 with an inlined uncontended path, cold waiting path | +2.1 % | — |

`probe64/` is the 4-round probe that compared v2 with 64 stripes.

### The 10 offset lib suites

`cargo test -p wasmtime --lib`, debug, `-j 24 --test-threads 24`, node 1,
final code (`evidence/suites-fix/`, `suites-fix2/`; the CC-policy suites
with `--no-default-features` and the default features, `ofs-suites2.sh`).
Base: `--list` of the same builds at `159d469c32` (`suites-base/`).

| suite | passed / ignored | base tests | added |
| --- | --- | ---: | ---: |
| offset | 2744 / 23 | 2757 | 10 |
| offset + mvcc | 2921 / 24 | 2935 | 10 |
| offset + undo | 2751 / 62 | 2802 | 11 |
| offset + redo | 2758 / 62 | 2809 | 11 |
| offset + undo + mvcc | 2955 / 60 | 3004 | 11 |
| offset + redo + mvcc | 2953 / 60 | 3002 | 11 |
| gcmoving | 2780 / 25 | 2795 | 10 |
| gcmoving + redo + mvcc | 2990 / 63 | 3042 | 11 |
| optimistic-validation + offset + undo | 2729 / 62 | 2780 | 11 |
| timestamp-ordering + mvcc + offset + redo | 2928 / 60 | 2977 | 11 |

All rc=0, 0 failed. The ignored counts equal the 11-27 final matrix's. The
added tests are exactly the 10 `byte_access` unit tests and, in Undo/Redo
builds, `in_place_offset_tests::a_home_only_commit_takes_no_publication_gate`
(name sets compared; no test removed). Every intermediate commit of the
branch passes `cargo check --lib --tests` for offset, offset + undo and
offset + redo + mvcc (`evidence/commit-check/`).

### Real-fsdax PMEM rows

The final matrix's PMEM rows (`--ignored optane_home dax_pmem_fsdax`, real
fsdax, `WASMTIME_TEST_REAL_PMEM=1`) run on object-table builds, which this
round does not change. Run here in offset builds (Zero, Undo, Redo), base
and fix (`evidence/pmem/`): 6 passed and 1 failed in all six rows, 0 skips;
the failure is the same test in base and fix,
`persist::tests::dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen`
(it compares a log entry with the object-table stream id; offset builds tag
the stream, byte 23 `0xc0`), so it predates this branch and is a test
expectation, not a fault.

### Wait profile of the final code at 8 workers

`evidence/diag3/` (final binaries, probe and wait timers on, node 0, 300
object or 1,000 linear-memory commits after 100 warm-up; the timers add
their own cost, so latencies are higher than in the sweeps). Largest steps
and waits per commit:

| cell | mean | largest steps | largest waits |
| --- | ---: | --- | --- |
| sv Undo, object | 253 µs | `sv.gc_observe` 119, `sv.object_images` 46, `dc.resolve_pin` 17 | `w_rt_objdir` 35, remap read lock 22, flush 17, byte access 12 |
| sv Redo, object | 289 µs | `sv.gc_observe` 138, `sv.object_images` 52, `dc.resolve_pin` 14 | `w_rt_objdir` 50, remap read lock 20, flush 19, byte access 13 |
| MVCC Undo, object | 159 µs | `mv.home_images_and_writes` 66, `lp.authority` 17, `dc.resolve_pin` 14 | flush 19, byte access 14, stripe waits 5 |
| MVCC Redo, object | 272 µs | `lp.image_chunk_cleanup` 76, `mv.home_images_and_writes` 72 | flush 25, byte access 15 |
| sv Zero, object | 7,122 µs | `dc.gate_wait` 6,101, `sv.publish_records` 223 | `w_direct_chain_gate` 6,098 |
| MVCC Zero, object | 6,145 µs | `dc.gate_wait` 5,288, `mv.publish_records` 216 | `w_direct_chain_gate` 5,286 |
| sv Zero / Undo / Redo, linear memory | 94 / 100 / 111 µs | `tm.log_images` 48-56, `lp.authority` 16-19 | flush 18-21, byte access 9-10 |

No serialising wait is left in the Undo/Redo and linear-memory cells: the
largest are the runtime object directory (`w_rt_objdir`, single-version
object cells), the remap read lock at one call site, and the persistence
calls themselves. The single-version post-commit GC observation
(`sv.gc_observe`, N1) is now the largest step of single-version object
commits; under MVCC Redo the image-chunk cleanup (`lp.image_chunk_cleanup`,
G1/G2 of the cost model) is. Both belong to other agents' work. Zero is
still dominated by the direct-chain gate (section 5).

## 5. Design note: a per-object publication gate for Zero on offsets

**Status: implemented** (the user's decision of 2026-11-28) in
`feat/zero-offset-gate-2026-11-28`; design, model mapping, safety argument
and numbers in `2026-11-28-zero-offset-gate.md`. What the implementation
changed against the proposal below: commits that birth objects or change
roots keep the exclusive gate too (not only relocations and recovery); the
MVCC coordinator publishes in timestamp order by making each publication wait
for every smaller outstanding reservation (rather than a separate watermark
advance); the model gained `GateProtocol.tla` for the exclusive parent,
births and the directory, ordered publication as implemented, recovery of
the clocks from the durable floor, and retention/moving GC. The text below is
the design note as written before the implementation.

### Why

Every Zero commit that writes an existing object on offsets is a
`NativeGraph` commit: it appends a new version record to the object's
physical chain. The direct-chain publication gate
(`TransactionRegionRuntime::begin_direct_chain_publication`, one
`direct_chain_publication_active` flag under the GC-state mutex) admits one
such commit per region runtime from admission to the end of the commit. At 8
workers on disjoint objects a Zero offset commit waits there for most of its
latency (section 3). Under MVCC the coordinator adds a second global point: a
publication with a reserved timestamp is the only outstanding reservation
(`PendingCommitRegistration::reserve_timestamp`, `next_timestamp(state) =
visible_timestamp + 1`), and every other publication waits for it. Both are
design-level limits of the thesis's main scheme on offsets, not tuning
issues: commits of disjoint objects cannot scale with thread count.

### What the gate orders today

Read from `state/direct_refs.rs`, `region_runtime.rs`, `direct_chain.rs`:

1. **Physical tails and forward-cell installs** of written objects
   (`prepare_direct_chain_plan` walks each base to its tail under the gate;
   `install_direct_chain_members` checks `previous.successor() == 0` and
   installs the successor). Needs exclusion **per written object** only.
2. **Chain timestamps.** Single-version: `DirectChainRegistry::next_timestamp`
   returns `timestamp_floor + 1` without reserving it; the floor advances in
   `finish_direct_chain_outcome` (`observe_timestamp`). Two commits outside a
   common gate would get the same timestamp. MVCC: the coordinator's single
   outstanding reservation.
3. **Registry births and member ordinals** (`register_object_members`,
   `forget_aborted_births`): the registry has its own mutex; ordinals are per
   object.
4. **Reference tails of unwritten objects** (`plan.existing`, the word a new
   record stores for an edge to an object the commit does not write). Under
   the global gate no other publication is pending, so the tail is always a
   decided member.
5. **Local-handle relocation** (`begin_direct_reference_relocation`): already
   requires exactly one attached Store; unaffected (a commit that relocates
   keeps a global admission).
6. **Recovery and quarantine**: an uncertain commit keeps the gate closed
   (`retain_quarantined_direct_commit_admission`) until recovery.

### Proposed protocol

- **Gates per object**: a commit holds the gates of its written objects (a
  sharded table keyed by `ObjectId`, acquired in ascending id order, held
  from admission to the end of the commit, together with a user permit).
  Commits that relocate local handles, or that need recovery, keep using the
  global gate, which excludes all per-object holders (a reader-writer split:
  per-object holders take the global gate shared).
- **Reserved, unique chain timestamps**: a reserving counter (fetch-add)
  replaces `floor + 1` in single-version builds; under MVCC the coordinator
  keeps a set of outstanding reservations instead of one, and its visible
  timestamp advances only over the contiguous prefix of decided reservations
  (committed, or aborted with an explicit release of the reserved value).
- **Reference tails stop before pending members**: the tail walk for an
  unwritten object stops before the first member whose publication is still
  pending (the registry knows each member's publication and outcome).
- Quarantine: an uncertain commit keeps its object gates and closes the
  global gate (as today), so recovery still sees no other publication owner.

### Model: `docs/shisoft/offset-forward-chain-model/write-set/WriteSetChain.tla`

Extends `ForwardChain.tla` with per-transaction write sets W(t) and reference
sets R(t), one gate per object, a reserving clock and an ordered watermark
(`Advance`), crash and recovery (cells rebuilt from predecessor words). Three
shapes of three transactions over two objects (`disjoint`: {a}, {b}, {a,b};
`overlap`: {a}, {a,b}, {a}; `same`: all {a}), and four transactions for
`disjoint`. Invariants: `GateExclusive`, `NoFork`, `Ancestry`,
`UniqueStamps`, `ChainOrder` (committed members of a chain carry increasing
timestamps), `ReadAgreement` (every member answers a snapshot read as the
per-object latest committed writer at that snapshot), `SnapshotStable` (a
snapshot at or below the watermark never changes), `RefDecided`.

| config | expected | result | distinct states |
| --- | --- | --- | ---: |
| `bad_floor_plus_one` | `UniqueStamps` violated | violated | 1002 |
| `bad_fork` | `NoFork` violated | violated | 436 |
| `bad_ref_pending` | `RefDecided` violated | violated | 1312 |
| `bad_watermark_max` | `SnapshotStable` violated | violated | 1606 |
| `safe_disjoint` | pass | no error | 87661 |
| `safe_disjoint_n4` | pass | no error | 2479208 |
| `safe_overlap` | pass | no error | 38987 |
| `safe_ref_pending_chain` | pass | no error | 81129 |
| `safe_reserve_at_stage` | pass | no error | 74898 |
| `safe_reserve_at_stage_disjoint` | pass | no error | 141520 |
| `safe_same` | pass | no error | 17299 |
| `witness_abort_gap` | reachable | reached | 1438 |
| `witness_concurrent` | reachable | reached | 43 |
| `witness_out_of_order` | reachable | reached | 2259 |
| `witness_ref_skips_pending` | reachable | reached | 1491 |

Findings:

- The per-object gate with a reserving clock and an ordered watermark keeps
  every chain and read invariant, crash included, in every shape.
- `floor + 1` without reservation (today's single-version rule) breaks
  `UniqueStamps` as soon as two disjoint commits overlap: the counter must
  reserve.
- Setting the watermark to the publisher's own timestamp breaks
  `SnapshotStable` (a smaller reservation commits later below it): MVCC's
  visible timestamp must advance only over decided prefixes.
- Choosing a written object's tail before its gate forks the chain
  (`NoFork`), as in `ForwardChain.tla`.
- Reserving the timestamp when the transaction stages (before its gates)
  still passes: per-chain order follows from the write-footprint validation
  at preparation, not from where the timestamp is reserved.
- A reference tail that may name a pending member breaks only `RefDecided`,
  the rule itself; every chain and read invariant still holds
  (`safe_ref_pending_chain`). In this model a reference to a pending member
  reads correctly because reads walk the chain from any member. The rule is
  kept as a conservative requirement for what the model leaves out: GC
  retention of aliases (`Retention.tla`) and recovery of an uncertain
  publication, where a committed record should not name a member whose
  outcome only recovery decides.

### What implementing it needs (not done here)

1. A sharded per-object gate table in `TransactionRegionRuntime` with the
   global gate as its shared/exclusive parent; `PreparedDirectCommit::acquire`
   takes the written objects' gates.
2. `DirectChainRegistry`: a reserving timestamp counter and per-object
   ordinals checked under the object's gate; `observe_timestamp` becomes a
   watermark over decided reservations.
3. MVCC coordinator: multiple outstanding reservations, publication in
   timestamp order (the `Advance` rule), and no waiting of unrelated
   publications for one reservation.
4. Tail walk for references (`prepare_direct_chain_plan`, `plan.existing`):
   stop before pending members.
5. Recovery: rebuild the reservation counter above every durable timestamp.
6. Re-run the forward-chain models with the write-set extension and the
   retention model with concurrent publishers; the offset suites, plus a
   multi-worker crash/cut test on disjoint objects.

It was not implemented in this task: items 2-3 change the MVCC coordinator
that every offset build uses and the recovery of chain timestamps, and could
not be verified fully (models, the 10 offset suites, crash tests and sweeps)
within it.

## 6. What is left

- **Zero on offsets is serialized by the direct-chain publication gate**
  (and under MVCC by the coordinator's single outstanding reservation). The
  per-object gate of section 5 is the design-level fix; implemented
  afterwards in `2026-11-28-zero-offset-gate.md`. Until then Zero offset commits do not scale with workers
  (0.3x from 1 to 8 workers, section 4), although each commit is now 25-45x
  cheaper.
- **One-worker linear memory, +2 µs per commit** (+5.6 %, section 4): the
  stripe path costs more per mapped access than the one uncontended
  `RwLock` did, over about 120 accesses per commit. Options: fewer mapped
  accesses per commit (many are block-table reads, now exempt, and
  header checks), or a per-handle fast path when a backing has one mapping
  user. Not done.
- **Home source pins in in-place commits** (`dc.resolve_pin`, 34 µs per
  commit at 8 workers in `p6-undo-object-w8`): each written object's source
  pin goes through the source-lease registry under the GC-state mutex. They
  keep the homes pinned between preparation and the publication binding,
  when no user permit is held. Binding the publication (and its user
  permit) before preparation would make them unnecessary for in-place
  commits; not done here.
- **Runtime object directory lookups** in `prepare_direct_commit`
  (`w_rt_objdir`, ~32 µs per commit at 8 workers on node 1): one shared lock
  per written object.
- **Single-version post-commit GC observation** (`sv.gc_observe`, N1,
  110-180 µs at 8 workers in every offset cell): owned by the object-scaling
  agent, not touched.
- **A fresh data chunk per direct batch**: every Zero offset commit still
  allocates a new 4 KiB chunk (two extra fences, one block per commit until
  GC). A space and fence cost, not a serialising point; packing batches into
  the current chunk changes the reservation's abandonment rule
  (`block_region/direct_append.rs`) and was left alone.
- **Per-mapping remap lock in write mode for every write**
  (`FileBackedMapping::write_bytes`, `memory_write()`): writers through
  clones of one mapping serialize on it; small in every profile here
  (`w_map_read@...`).

## 7. Evidence, reproduction and cleanup

Raw evidence stays on Selene under
`/mnt/nvme-scratch/shisoft/offset-scaling-20261128/evidence/`:

- `diag1/` (base, probe + waits, node 0), `diag2/` (WIP fixes 1-3, node 0),
  `diag-n1/` (attribution on node 1: `p3-*` per-stripe timers, `p4-*` after
  the commit-handle batches and shared reads, `p5-*` stripe-0 granules,
  `p6-*` after hashing and the exemption, `smoke-*`), `diag3/` (the final
  binaries at 8 workers, node 0).
- `sweep/` (one log per tree, cell, kind, workers and repetition) and
  `sweep.txt` (the analysis below), `runs.index` (every run's rc).
- `suites-fix/`, `suites-fix2/` (final code), `suites-base/` (base test
  lists), `suites-v1/` (an earlier code state, superseded), `pmem/`,
  `pmem-v1/`.
- `ab-final/` (final Zero A/B: `matrix.txt`, `table.txt`), `ab-final-v1/`
  (first striped version), `ab-probe64/`, `ab-build*/`, `ab-md5.txt`.
- `build-summary`, `binaries.md5`.

Scripts (copied to `evidence/scripts-root/` and `evidence/scripts-ab/`;
local copies in `~/.cache/wasmtime-offset-scaling-20261128/`): `ofs-sync.sh`/`ofs-push.sh`
(`rsync -rlc`), `ofs-build.sh <tag> <cells>` (release lib test binaries,
node 1), `ofs-run.sh` (one profile run, node 0), `ofs-sweep.sh` and
`ofs-sweep-all.sh` (the sweeps under `timing-guard.sh`), `ofs-sweep-an.py`
(medians, paired %, bootstrap CIs), `ofs-summ.py` (step and wait summary),
`ofs-n1diag.sh` (node-1 attribution), `ofs-suites.sh`/`ofs-suites2.sh`
(lib suites; the second builds CC-policy suites with `--no-default-features`
plus the defaults), `ofs-pmem.sh` (real-fsdax rows), `scripts/ofs-ab*.sh`
(Zero A/B, protocol of `2026-11-23-small-correctness-fixes.md`).

Reproduce a cell: `TREE=<tree> ./ofs-build.sh <tag> sv.offset.undo`, then
`./ofs-run.sh <out> ofs-<tag>-sv.offset.undo object 8 400
[WASMTIME_TX_COST_PROBE=1 WASMTIME_TX_PROFILE_WAITS=1]` under
`timing-guard.sh`.

Models: `docs/shisoft/offset-forward-chain-model/mapping-lock/`
(`run_striped.py`) and `docs/shisoft/offset-forward-chain-model/write-set/`
(`run_write_set.py`), run locally with TLC 2.19.

Cleanup on Selene (2026-11-28 05:29): removed the build trees (`wasmtime`,
`base`, `fix`, `fix2`, `fix64`, `fixs`, `chk-overlays`, `zt`), every target
directory, the binaries (`bin/`, `ab-bin/`; their md5 sums are in
`evidence/binaries.md5`, `ab-md5.txt`, `bin-final.md5`), the sibling
symlink to the shared `wasm-tools-transaction` (the shared directory itself
kept) and the empty PMEM data directory
`/mnt/wasmtime-optane-gc/wasmtime-dcpmm/offset-scaling-20261128`; kept
`evidence/` (59 MB). Two processes of the previous agent (an early suite
run on a tree modified mid-run, and a release build) were left to finish
and their results discarded (`evidence/suites-wasmtime/`, the `fix2`
binaries).
