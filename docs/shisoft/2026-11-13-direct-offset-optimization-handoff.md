# Direct offset optimization handoff

Status (2026-11-14): **concluded.** Read-path optimization of direct offsets
is closed; see [Conclusion](#conclusion-2026-11-14) for the safety-cost
measurement and what is left. The section
[2026-11-14 update](#2026-11-14-update) below supersedes the performance
numbers and the "next steps" in the rest of this document, which is kept as
the 2026-11-13 record. The format-level barrier redesign is still not
implemented. The research branch `research/offset-poll-retain-2026-11-13`
(through `a2758f2d25`) is merged into `transaction`.

2026-11-23: one further step on MVCC global reads, recorded in
[its own note](#2026-11-23-note-mvcc-global-reads).

## Conclusion (2026-11-14)

Question: is the remaining cold-transaction gap to the object table the price
of safety? Measured with two diagnostic, **unsafe** build switches that skip
the checks existing only because a word names storage:

- `transaction-diag-unchecked-direct-admission`: segment admission proof,
  guard/source binding checks, storage-owner validation. Shared user permits,
  CC and language permissions remain.
- `transaction-diag-unchecked-direct-authentication`: block proofs, chunk
  framing, header consistency, chain-position, timestamp and identity checks.
  Record extent bounds and all decoding remain.

Both are compiled out of normal builds (`UNCHECKED_DIRECT_*` constants in
`transaction/mod.rs`); the bench crate exposes them as `unchecked-admission`
and `unchecked-auth`. Never enable them outside measurement.

Optane host, same tree and toolchain, interleaved, medians of 5:

| Cold one-read transaction | Single ns | Instructions | MVCC ns |
|---|---:|---:|---:|
| Offsets | 6186 | 35,475 | 5274 |
| Admission checks skipped | 5912 | 34,625 | |
| Authentication skipped | 6122 | 34,861 | |
| Both skipped | 5795 | 33,874 | 4911 |
| Object table | 4179 | 27,125 | 3605 |

The checks explain **19%** of the single-version gap (391 of 2007 ns; 1.6k of
8.35k instructions) and 22% under MVCC. During an interleaved GC cycle
(`retained_collector_baseline`) a read transaction moves 7.58 → 7.18 µs
against 4.4 µs for the table (12% of that gap); writes and GC steps are
unchanged. Warm cases move only within code-layout noise.

Remaining extra instructions with both switches on (sampled self time):
receiver-cache/frame-memo bookkeeping +1.9k, allocator +1.6k, commit/roots/
workspace +1.4k, CC version re-check +1.0k, segment setup +0.75k, chain
navigation +0.7k, header parsing +0.7k; the table spends 1.4k more on
handle↔identity and payload work.

A last round tried three safety-neutral reductions: one `gc_state` lock for
permit plus collective generation, a fast admission check for collective
scopes, and a single selected-facts materialization. Together they saved 85
instructions (0.2%) with no measurable time change, so they were reverted.
The remaining cost is spread thinly over per-transaction structure; there is
no further local win of note.

Takeaways:

- Safety checks are cheap (~0.4 µs per cold transaction). The 64-bit word is
  not a latency cost (warm reads favor offsets 0.66–0.94×); its cost is
  footprint, unmeasured here.
- Short transactions are inherently somewhat slower with offsets (a protected
  segment per transaction, physical chain selection), but most of today's
  1.45× is per-transaction structure that only the segment-owned reader /
  fixed-prefix record redesign can remove. That redesign is not scheduled.
- Validation of the final tree (switches off): full debug `wasmtime` lib
  suites for offset single-version and MVCC match the `fin` failure lists,
  except the two known timing-sensitive GC tests swapping places under load;
  both passed 3/3 in isolation in both builds.
- Evidence: [direct-offset-safety-cost-2026-11-14](direct-offset-safety-cost-2026-11-14/)
  (benchmarks, GC fixture, profiles, scripts, `apply_unchecked.py`). Server
  tree `~/.cache/wasmtime-unchecked-direct-20261114/`.

## 2026-11-14 update

Branch `research/offset-poll-retain-2026-11-13` (worktree
`.worktrees/offset-read-cost-2026-11-13`), on top of `659b76fab4`:

| Commit | Change |
|---|---|
| `04a7acaabd` | Keep the admitted segment across cooperative polls; numeric ABI shortcut on **both** policies; reuse live-segment frames for MVCC root words and raw→identity |
| `6e1d864a0e` | TLA+ gate for the implemented retention and root reuse (`tests/transaction_gc_tla/offset_segment_retention`) |
| `13434b84db` | Receiver caches 8→32 (both policies); commit skips leased resolution of persistent words; stack-map validation once per code image; segment-routed first root reference; type check without registered `GlobalType`; MVCC prune visits each chain once per call |
| (commit after `13434b84db`) | Cross-segment frame memo; skip the no-op commit stack walk without transaction-local objects; own-write reads routed from the receiver cache; model gate extended to 19 cases |

### Cross-segment frame memo

Cold transactions re-parsed the same records in every new segment (two
`resolve`s, six block proofs and two certificate lookups per transaction in
the fixture). `DirectUserAddressSpace` now owns a 64-entry memo of the facts
`resolve` derives (framing, block proofs, immutable version metadata, live
chain certificate), tagged with a runtime **collective generation**:

- `TransactionRegionRuntime::collective_generation` is bumped under `gc_state`
  by `close_user_admission_fast` (every GC begin, durable latch change,
  retained phase change, quarantine/recovery), by
  `begin_direct_reference_relocation`, and by the two zero-permit stream
  allocator restores. It saturates; `u64::MAX` is never reusable.
- `begin_collective` reads it with the admission proof
  (`collective_source_admission_generation`). A segment adopts a memo entry
  only for the same generation. Leased scopes never use the memo. Forward cells
  are never memoized; every navigation re-reads them.
- Argument: two admissions that see the same generation are separated by no
  GC admission, so no retirement, reuse, relocation, recovery install or
  certificate-position change can have happened, even with zero permits held
  in between. Inside one segment the same facts were already reused.
- The segment's starting geometry is carried the same way (geometry only grows
  and `geometry_for` refreshes on demand).

The model ([README](../../tests/transaction_gc_tla/offset_segment_retention/README.md),
`evidence/run-004`) passes 19/19: 4 exhaustive safe cases (27.9M distinct
states), 8 negative controls (no bump, generation ignored, plus the original
five) and 7 witnesses, including a carried memo hit after storage reuse. It
also shows bumping on GC begin alone would suffice.

### Commit stack walk

`preserve_transaction_commit_references` walked every stack frame and host
root and built a fixup plan whose visitor never rewrites a slot; its only
effect is marking escaped volatile/local objects. Without transaction-local
objects, finalization cannot retain anything from those marks, so the walk
is skipped. Its configuration preconditions (interpreter, guest debug, async
fibers, untyped continuation payloads, borrowed raw callback buffers) are
still checked (`ensure_transaction_stack_root_capability`).

### Own-write reads

A read of an object the transaction staged built a collective scope (a
`gc_state` lock, an `Arc` session, a frame clone) only to learn it was staged.
The receiver cache already holds the frame's authenticated identity under
the same live segment, so the staged check now happens there.

### Results

Optane host (CPU14/NUMA0, FileBacked fsdax), ns per iteration, medians of
3 runs (5 for scalar_precast). `2026-11-13` is the frozen baseline from the report above;
`13434b84db` and `final` were built from this branch with the same
toolchain and measured interleaved. Table builds contain the same
representation controls (numeric ABI shortcut, cache size).

| Case | Offset single 11-13 → final | Table single final | Offset MVCC 11-13 → final | Table MVCC final |
|---|---:|---:|---:|---:|
| scalar_precast | 138 → **68.4** | 95.4 | 129 → **71.2** | 83.3 |
| scalar_cast | → **677** | 946 | → **483** | 529 |
| alias | 5161 → **1856** | 2850 | 4256 → **1234** | 1498 |
| round_robin | 4218 → **1369** | 1986 | 3523 → **934** | 1103 |
| array_scalar | → **753** | 1062 | → **530** | 591 |
| host_alias | → **871** | 1575 | → **557** | 676 |
| own_write | 979 → **757** | 711 | 863 → **643** | 631 |
| volatile | → **415** | 497 | → **519** | 576 |
| cold_transactions | 12851 → **6041** | 4210 | 12944 → **5216** | 3601 |
| array_large | → **69.2** | 103.3 | → **69.3** | 93.7 |
| recover (ns/read) | 130 → **69** | 94 | 128 → **70** | 90 |

Changes from `13434b84db` to final: cold_transactions 8577 → 6041 (single)
and 6865 → 5216 (MVCC); own_write 970 → 757 and 848 → 643. Other cases
are within ±3% except offset-MVCC volatile, which executes 1% more
instructions (+57/iteration, 507 → 519 ns). Table-MVCC moves of 2–4% have
identical instruction counts (code layout). Loop-only instructions per cold
transaction (offset single): 47.1k → 35.5k; table 27.1k.

An attempt to pass the staged identity through the read libcall saved 14
instructions on own_write but added about 30 to the warm MVCC loop; it was
reverted.

### Validation

- Full `wasmtime` lib suites for the four builds (offset/table ×
  single/MVCC) on the final source: no new failures against the unmodified
  baseline lists. Two timing-sensitive GC tests
  (`automatic_gc_pressure_large_postcollection_refresh_prevents_repeated_collection`,
  `public_same_store_gc_completes_resident_sweep_after_forget_and_defer`)
  failed intermittently under full-suite load and passed 3/3 in isolation
  on both final and unmodified source.
- New unit tests: memo reuse only within a generation (GC, durable latch),
  leased scopes bypass it, memoized anchors still navigate live forward
  cells, and the generation advances on every closure kind.
- One existing test's expected resolution count was changed (1 instead of 2)
  because the memo now serves the predecessor frame; its budget assertions
  are unchanged.

### What remains

- Cold transactions are still about 1.45× the table. The remainder is spread
  over segment creation (~0.9k instructions), memo lookups and exports,
  borrowed-view setup and pin, and the duplicated CC version check
  before and after selection. Closing it needs the segment-owned
  reader of the barrier redesign (fixed prefix, mapped decision record), not
  more caching.
- own_write is within 2–7% of the table.
- The format-level redesign, its RW alias and the JIT fast path remain
  unimplemented.

### Server state

Work tree `~/.cache/wasmtime-offset-opt-20261113/` (`src-next` = final
source; binaries `bin/c7` = `13434b84db`, `bin/fin` = final; results in
`results/final-fin.txt`, test logs `results/test-fin-*.log`). Model toolkit:
`~/.cache/wasmtime-segment-model-20261114/`.

## 2026-11-23 note: MVCC global reads

One pre-freeze step on a leftover from the rounds above: "MVCC global reads
resolve through the object table's latest location". Branch
`perf/mvcc-global-read-2026-11-23` (base `d47f7c73a7`); code `35305b4de7`,
tests `cde2a9326c`. The rest of this document is unchanged history.

**Before.** A `tglobal.get` of an MVCC pglobal object reference received the
identity its snapshot selected (`GlobalSnapshot::PersistentObjectRef`) and
materialised it into a word: the object table's record source for the
identity (`persistent_record_source`), then the word of that record from a
frame the live segment had authenticated at that record offset for that
object (`cached_direct_reference_for_record`, the memo of `04a7acaabd`), or a
collective resolution that caches the frame. It then resolved the word back
to an identity (`transaction_snapshot_value` → `direct_object_id_for_ref` →
`cached_direct_identity_shared`), only to validate it, and discarded the
result.

**Now.** The second step is gone for a version that names an identity:
`Visibility::global_version_is_identity` (default `false`; MVCC:
`PersistentObjectRef`), guarded by `MULTIVERSION` so single-version builds
fold it away before code generation (`live_transaction_global_snapshot_for_read`,
`vm/libcalls.rs`). The word names the object by construction; it is a name,
not an access, and every later use (cast, field read) checks admission and
authenticates or resolves it. A stored word (single-version pglobals, a
staged volatile handle) is still validated. Object-table MVCC builds skip
the same handle-to-identity lookup.

**Not applied: an identity-keyed memo instead of the record lookup.** The
memo is keyed by the record offset the object table names, so a hit returns
exactly the word the leased path would build (`RootMatchesSlowPath` in
`tests/transaction_gc_tla/offset_segment_retention`, whose negative control
`bad_root_match_object_only` is precisely an identity-only match). Looking
the identity up in the receiver frames would return whichever alias of the
object the segment met first: a parent field's older alias, or a record
another Store has since superseded. Reads through any alias still select the
snapshot's version, and a bounded TLC run of the model with
`Fault = "MatchObjectOnly"` and every safety invariant except
`RootMatchesSlowPath` exhausts without error (8,966,637 distinct states;
Genoa evidence `tlc-objonly/`): inside a live segment such a hit is memory-
and identity-safe. But the word is then held across host calls and polls,
where the segment permit no longer protects it and only the snapshot or
the alias's original source keeps a superseded record; the model has no
held words, and the argument was not made. Measured as probe `v2`, it would
save about 230 more instructions per read (scalar_cast 4197 → 3966). The
forward-chain rule (no ObjectId-to-latest-address directory) concerns reads
that start from an alias; an MVCC global read starts from an identity, and
the object table lookup is the Store-local identity-to-record map that
gives the current record.

**Measurements.** User instructions per guest iteration of the focused loop
(Genoa, `perf stat` with the harness FIFO gates, history 8, parents 16,
medians of 3; cold: per transaction):

| Zero offset + MVCC | base | now | Δ |
|---|---:|---:|---:|
| scalar_cast | 4362.7 | 4196.8 | −166 (−3.8%) |
| array_scalar | 4923.1 | 4757.1 | −166 (−3.4%) |
| round_robin | 8179.5 | 8013.5 | −166 (−2.0%) |
| alias | 10926.6 | 10760.6 | −166 (−1.5%) |
| own_write | 5859.0 | 5692.8 | −166 (−2.8%) |
| cold_transactions | 30625.5 | 30459.6 | −166 (−0.5%) |
| scalar_precast | 854.3 | 854.1 | 0 (one read per 1000 iterations) |
| volatile | 4940.4 | 4940.4 | 0 (no pglobal read) |

Single-version offset and table: identical instruction counts in all eight
cases. Optane host (CPU 14, fsdax data dir, full protocol: cold 3×20 and
warm 3×6 pooled, A/A copy, idle check per batch), ns per iteration (warm) or
per transaction (cold), medians, vs base:

| Case | base | now | Δ [95% CI] | A/A |
|---|---:|---:|---:|---:|
| mvcc scalar_cast | 521.3 | 481.2 | −7.7% [−10.6, −5.1] | −2.0% |
| mvcc array_scalar | 555.7 | 529.5 | −4.7% [−8.3, −3.6] | +0.4% |
| mvcc round_robin | 973.3 | 948.1 | −2.6% [−3.6, −1.6] | +0.3% |
| mvcc alias | 1268.1 | 1244.2 | −1.9% [−2.6, −1.2] | +0.4% |
| mvcc scalar_precast | 83.9 | 82.9 | −1.3% [−2.6, +0.5] | −0.5% |
| mvcc cold_transactions | 5262 | 5292 | +0.6% [+0.1, +1.3] | −0.2% |

The other eight Zero cases are within −2.5…+0.3% (worst offset round_robin
+0.3%); all 14 are within 3%. MVCC cold transactions execute 0.5% fewer
instructions, below what the A/B resolves; pooling three more cold batches
(6×20) gives +0.5% [−0.0, +1.2] against an A/A of −0.4%. Table cold
transactions read −2.3% with per-function identical code: layout, not this
change.

Machine code (release CGU 16 at one build path; per-function normalized
objdump diff): harness offset and table, and cli-table, identical; cli-offset
differs only in which of the identical `Error::cause` bodies identical-code
folding names (3 symbols); harness mvcc and cli-mvcc differ only in
`live_transaction_global_snapshot_for_read`. All 27 `.cwasm` identical.
Without the `MULTIVERSION` guard (first version `d6db98f77f`), cli-offset had
four genuinely changed functions from a different inlining decision; a
comment-only control showed the line shift alone changes nothing.

Tests: `transaction/global_read_tests.rs` (every build; the two-Store cases
MVCC only): repeated reads in one transaction, aliases across new versions
and a new root, reads after two completed GC cycles (relocating in
offset-moving builds), reads on both sides of a host call while another
Store commits, and 20,000 reads in one segment while it commits
concurrently. Evidence: Genoa `~/.cache/wasmtime-global-read-20261123/evidence`,
Selene `/mnt/nvme-scratch/shisoft/global-read/evidence` (READMEs there).

## Where the work lives

Primary checkout: `/home/shisoft/Dropbox/Code/Research/wasmtime`, branch
`transaction`. The research checkpoint through `659b76fab4` was fast-forwarded
into this branch, including accumulated GC/component/offset work and evidence.
Its pre-existing Kotlin/toolchain and transactional-memory growth changes were
restored as uncommitted work; do not reset them or include them in another
commit. They are additional changes beyond the frozen measurement source.

That checkpoint merge was followed on 2026-11-14 by merging
`research/offset-poll-retain-2026-11-13` (through `a2758f2d25`: the cross-segment
frame memo, the unsafe diagnostic switches, the GC policy comparison and the
conclusion above). The optimization work is concluded; the research branches
and worktrees are kept only as history.

Current research checkout:
`/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13`

Branch: `research/offset-read-cost-2026-11-13`.
Latest measurement/report commit: `2d92a6b4e4`.
Exact runtime source compiled on the server:
`969209e770b93249c3f44f55bd35e1ad6634f7c4`.
The later changes are measurement tooling, collection fixes and documentation;
they do not implement the proposed new reader.

Start with these artifacts, now also available under the primary checkout's
`docs/shisoft/`. Absolute links retain the research locations used by the study;
the exact measured source remains the frozen Git revision above.

- [Optane report](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/REPORT.md): results, mechanisms, CPU samples, all endpoint cases and qualifications.
- [Aspect ledger](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/ASPECTS.md): 26 measured, combined or unexercised aspects.
- [Evidence and reproduction](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/EVIDENCE.md): raw archive, validation receipts, frozen inputs, scripts and excluded attempts.
- [Registered snapshot results](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/direct-offset-read-cost-optane-2026-11-13/SNAPSHOT.md).
- [Proposed barrier redesign](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/2026-11-13-direct-offset-barrier-redesign.md): bounded model gate and implementation obligations; still a proposal.
- [Integration constraints](/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13/docs/shisoft/2026-11-13-offset-barrier-integration-notes.md): existing compiler, ABI, mapping, atomic access and boundary behavior.

The original design-only checkout is
`.worktrees/offset-barrier-redesign-2026-11-13`, branch
`research/offset-barrier-redesign-2026-11-13`, commit `d6ce0f3808`.
The design and model artifacts are also present in the measurement branch.
If a worktree disappears, inspect the named Git branch and recreate an isolated
checkout; the committed artifacts are not dependent on its cache directories.
For example, from the primary repository:

```sh
git show research/offset-read-cost-2026-11-13:docs/shisoft/direct-offset-read-cost-optane-2026-11-13/REPORT.md
```

## What direct offsets currently do

A persistent raw reference contains a byte offset relative to an admitted
storage backing, a 13-bit allocation generation, and low tag bits `10`.
The record is four-byte aligned. Its logical identity is still used for
permissions, staged writes and concurrency-control validation.

Allocation generation distinguishes successive uses of reclaimed storage.
For example, an old `(offset 4096, generation 5)` must not read another object
that later occupies `(4096, 6)`. This is not an MVCC version. Generation checking
is a stale-reference defense, not a substitute for keeping legitimate aliases
valid. Raw-word decoding remains at read entry; storage generation and range
facts are authenticated when resolving/certifying a view. A protected cached
view avoids repeating that storage-metadata traversal on every field.
Generation must not silently wrap into a previously admissible reference.

Updates produce new physical versions. Old offsets can follow forward links;
authenticated shortening can skip intermediate links. MVCC selection also uses
predecessors and visibility metadata. Forward cells are rebuildable hints backed
by durable authority: recovery must not trust their persisted contents.
Live roots, heap edges, host references, workspaces, raw stack roots and retained
E references must remain valid before old storage is retired or reused.

The common scalar read currently follows this route:

```text
Wasm tstruct.get / tarray.get
  -> shared runtime builtin and transaction checks
  -> decode the direct reference
  -> find a receiver in the small cache
  -> check active context, staged priority, read permission and selection key
  -> validate retained source admission
  -> project and decode a tagged value from the selected mapped payload
  -> single-version witness validation or exact-version recertification
  -> Rust value / live ABI conversion and scratch result
  -> Wasm typed result extraction
```

The receiver cache currently has eight entries and uses a linear search.
The staged-object lookup is a `BTreeMap`; read permission is a `BTreeSet`.
These checks still occur on the cached path. Native mapping/payload lifetime
is retained by the segment and its cached view. A warm scalar hit does not
acquire a fresh per-object pin or walk the version chain.

A miss/refill can authenticate frame identity/generation, validate storage
geometry, select a version, pin/certify its payload and install a borrowed view.
Long navigation uses an explicit slower path. A reference-valued result can also
need child identity validation or resolution. Staged and volatile cases retain
their dedicated ordinary-value behavior.

The durable value slot is **20 encoded bytes**. The live scratch
`ObjectValueAbi` is a distinct **24-byte** representation. Avoid conflating them.
Both addressing policies use the shared builtin/scratch ABI today. Existing
reference-result shortcuts can already return a live ABI value directly.

Source entry points in the research checkout:

| Concern | File |
|---|---|
| Reference codec and generation | `crates/wasmtime/src/runtime/transaction/direct_address.rs` |
| Cached/direct read orchestration | `crates/wasmtime/src/runtime/transaction/state/direct_chain_read.rs` |
| Segment lifetime and receiver cache | `crates/wasmtime/src/runtime/transaction/state/direct_mutator.rs` |
| Borrowed payload projection | `crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read/borrowed.rs` |
| Version selection and physical resolution | `crates/wasmtime/src/runtime/transaction/persist/direct_address/user_read.rs` and `user_read/collective.rs` |
| Shared builtin and scratch return | `crates/wasmtime/src/runtime/vm/libcalls.rs` |
| Wasm lowering and typed ABI extraction | `crates/cranelift/src/func_environ.rs` |
| Logical root identity to physical handle | `crates/wasmtime/src/runtime/transaction/state.rs`, `transaction_ref_handle_for_object_id_avoiding` |
| Diagnostics and protected helper kernels | `crates/wasmtime/src/runtime/transaction/read_cost.rs` and `read_cost_snapshot.rs` |

## Verified results and what they mean

The canonical performance host is `shisoft@192.168.89.253` (`shisoft-selene`),
Xeon Platinum 8276M. Native cases use CPU14 and NUMA allocation policy0;
orchestration uses CPU2. CPU70 is the SMT sibling. Private allocations sampled
at readiness are on node0; pre-existing shared code pages can remain on node1.
The existing schedutil governor and SMT settings were not changed.

The actual backend is checked **FileBacked on Optane XFS fsdax**. Effective file
DAX and each case's storage device were verified. This is not the separate
native CLWB/SFENCE backend, cold-media latency or a power-loss experiment.
The local AMD/NVMe study is exploratory; do not pool it with server results.

Fresh scalar reads after 64 setup updates, one initial cast:

| Workload | Offsets ns/read | Table ns/read |
|---|---:|---:|
| Single-version, fixed16 transaction batch, five repetitions | 251.03 | 195.68 |
| MVCC, fixed16 transaction batch, five repetitions | 233.11 | 139.54 |
| Single-version, two-second bare window, three repetitions | 153.42 | 122.24 |
| MVCC, two-second bare window, three repetitions | 141.58 | 81.35 |

These include guest loop, wrappers, decoding, polls/refills and transaction
boundaries. They are not physical load latency. Table lookup is amortized by
its receiver/segment cache. Fresh table MVCC reads additionally reuse decoded
historical Rust payloads; recovered table reads use mapped current records.
An encoded-offset versus decoded-table comparison includes that representation
advantage, not only addressing.

The matched fixed/duration control explains why short and sustained windows
must remain separate. Single-version offset stat runs use about 548.54 versus
548.09 cycles/get and 1205.45 versus 1205.45 instructions/get, but cycles/ref-cycles
changes from 0.999 to 1.643. This strongly supports frequency boost as the main
wall-time explanation in this control. No verified GHz value is claimed.
Sustained stat cycles/get are approximately 548 versus 429 for single-version
and 512 versus 312 for MVCC offsets/table: extra CPU work remains.

Important findings:

- Cached scalar reads hit their borrowed view **98.44%** of the time. Refills
  account for about 1.56%. In this fixture, cooperative polls occur about once
  per 64 iterations; that is not a universal per 64-read or wall-time guarantee.
  The implementation budget is 64 poll checks, each covering bounded source
  operators, not a promise about libcall duration.
- Remaining work includes context/staging/permission checks, receiver lookup,
  payload decoding, result construction and shared ABI transport. Inlined work
  remains combined in CPU sample groups; do not invent exact ns for each check.
- Repeated global-get/cast/read is a separate hotspot. Offset MVCC takes
  **2273.53 ns/iteration**, versus **233.11 ns** with the root/cast outside the
  inner loop. Counts show roughly one source lease/frame materialization per
  iteration. It converts logical identity back to a physical handle. The
  difference is not an isolated cast cost.
- The protected fast-admission helper measured **4.65 ns**; it is only one
  primitive, not the whole read barrier. Hot direct encoded decode measured
  **31.18 ns**, table encoded decode **23.49 ns**, and decoded Rust projection
  **9.49 ns** in the same offset-feature binary. Helpers have their own loops,
  guards and batch-frequency behavior and are **nonadditive**.
- At 64 updates, deliberately repeated full physical selection/read measured
  **63.60 us** for a genuine old registered cut and **2.25 us** for the current
  cut. Counters establish 64 versus 0 predecessor hops. Cached field hits avoid
  repeating this selection. The safe selected-record projection helper is not
  the endpoint's cached immutable-view reader.

Validation accepted **723 main cases**, **105 smoke cases**, **two perf pilots**,
**182 snapshot cases** and **48 duration controls**: 1060 accepted native cases.
The 36 profiles contain 121,162 samples with no lost/throttle/unthrottle records.
All 500 checked event rows ran at 100% availability, including pilots/controls;
420 belong to the main hardware campaign. All 12 final binary hashes and 4,453
compile-input hashes were checked. The downloaded archive's 26,436 payload files
were independently verified locally, and all 4,453 source hashes match Git tree
`969209e770b93249c3f44f55bd35e1ad6634f7c4`. Astra's bounded final review found no
blocking claim or methodology issue. This is benchmark qualification, not a new
full-system correctness proof.

## Design status and resumption order

Astra's segment-owned barrier proposal is **not implemented**. Its bounded core
TLA gate passed 48/48 expected outcomes: six exhaustive safe cases, 24 intentional
negative controls and 18 reachability witnesses. The final receipt is
`tests/transaction_gc_tla/offset_direct_barrier/evidence/run-006/checks.json`
in the research branch. This establishes bounded design evidence; it does not
prove native Rust aliasing, OS mappings, arbitrary concurrency, all backends,
full GC correctness or performance parity. New runtime changes need model
checking first where the protocol changes, then native qualification.

If the user resumes, use the existing proposal and the new measurements:

1. Choose one implementation slice and freeze the baseline/source/representation
   controls. Compare against the current optimized object-table path.
2. Establish the offset-only fixed-prefix/publication-decision format and stable
   mapping/atomic-alias contract under the model/native gates. Qualify allocator,
   scanner, copy, publication and recovery behavior before relying on the format.
3. Implement the admitted segment-owned reader and small segment-local selection
   memo. First encounters within its prefix should avoid per-object scopes,
   leases, pins, Arc operations, mapping locks and block-proof cache work. Retain
   dynamic staging/permission/CC checks initially. Bounds, visibility, selection
   and error semantics stay explicit. Keep object-table mode free of an
   offset-only forwarding chain.
4. Address repeated root/reference materialization under a reviewed context,
   staging and invalidation contract. Typed projection/ABI specialization is a
   separate refinement; preserve shared wrappers initially for a fair baseline.
5. Only then consider a JIT fast path or hoisting additional checks. Give both
   policies equivalent representation/ABI controls, as well as actual end-to-end
   comparisons. A failure to match table cost is a failed performance gate.

Do not remove permission, staging, liveness, bounds, generation or semantic
version checks to make a benchmark green. Hoisting needs a proof that the bound
context cannot change undetected. Preserve exact single-version witness
validation and MVCC snapshot semantics, all supported component/collector
combinations, reference identity, recovery and future aliases. Invalidate
memoized native addresses before releasing admission at polls, host calls,
reentry, traps, aborts, publication, workspace changes and mapping refresh.
A generation check cannot replace correct forwarding, root normalization or
retirement of retained E/history. Retain the project's no-backward-compatibility
policy. Original Wasmtime GC remains outside this work's scope.

## Machines and evidence locations

| Location | Purpose |
|---|---|
| Server `/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113/` | Frozen source/parser/compiler, binaries, results and reproduction/analysis scripts |
| Server `/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/offset-read-cost-i8s6et5f/` | Accepted campaign's owned Optane data and placement witness |
| Local `/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113-mirror/` | Downloaded server evidence and independent verification |
| Local `/home/shisoft/.cache/wasmtime-offset-read-cost-20261113/` | Original local study, server deployment scripts and collection history |
| Research `docs/shisoft/direct-offset-read-cost-optane-2026-11-13/` | Committed canonical report, archive, source/verification receipts and reproduction scripts |

Server campaigns and analysis have completed; no new job is scheduled by this
handoff. `analysis-complete.json` records completion. The user enabled
`kernel.perf_event_paranoid=2` through `/etc/sysctl.d/99-perf.conf`; normal-user
counters, sampling and explicit `--user-callchains` DWARF stacks were validated.
No reboot was performed. Do not change that setting or restart server jobs as
part of another task without a relevant request.

Preserve failure history when reproducing: inherited-affinity launch rejection,
perf 6.8 source-line decoding timeout and the initial kernel-callchain permission
failure are excluded partial attempts. Qualified profiles keep raw IPs/symbols
and offline Rust demangling, with no usable source-line attribution. Source
revisions, parser/compiler/locks, actual storage backend, CPU/NUMA placement,
duration, frequency state and observer overhead all matter. Never overwrite a
finished campaign or reuse its old hashes for a rebuilt binary.

The optional diagnostic features are `transaction-read-cost` and
`transaction-read-counts`. Primary timing builds compile the event counts out.
Do not use their enabled timings as the performance baseline or add helper
kernel times to end-to-end costs. Native ELF/storage images are not inside the
committed archive; their paths/hashes and reconstruction commands are recorded.

Merge preservation backup: `/home/shisoft/.cache/wasmtime-transaction-merge-8h31amlq/`.
It contains the original tracked patch, untracked-file archive, merged-content
expectations and restoration checks. Git backup refs retain the original HEAD
and stashed work. All 23 tracked local changes and 256 formerly untracked files
were verified after restoration; the handoff itself became tracked on merge.

No upstream PR, issue comment or review was opened. Continue new project work
on transaction.
