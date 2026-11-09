# Interrupted-cycle measurements

This Linux-only, ignored library test measures the public
`Store` collector. It changes no production code or storage format. The driver
invokes an exact ignored child test in fresh processes; a normal suite run does
not execute either test. The default uses exclusive collection; opt-in MVCC
interleaving adds committed and aborted application transactions during open
retained-E marking.

Exact driver:

```text
runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_measurements
```

Exact internal child (invoke through the driver):

```text
runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_child
```

## Parent-owned execution

Only the parent coordinator runs Cargo, sequentially. Example parent command
from the worktree root, with a fresh ledger path and an existing ext4 directory:

```sh
WASMTIME_GC_INTERRUPT_LEDGER=/mnt/ext4/gc-interruption-smoke.jsonl \
WASMTIME_GC_INTERRUPT_STORAGE_DIR=/mnt/ext4/gc-storage \
WASMTIME_GC_INTERRUPT_CASES=chain \
cargo test -p wasmtime --lib --features transaction,cranelift,wat,gc-copying -- \
  runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_measurements \
  --ignored --exact --nocapture --test-threads=1
```

Add `transaction-mvcc` to the feature list for that configuration. A saved test
binary can run the same driver without Cargo:

```sh
WASMTIME_GC_INTERRUPT_LEDGER=/mnt/ext4/gc-interruption-full.jsonl \
WASMTIME_GC_INTERRUPT_STORAGE_DIR=/mnt/ext4/gc-storage \
WASMTIME_GC_INTERRUPT_ARRAY_LEN=4096 \
WASMTIME_GC_INTERRUPT_MARK_BATCH_CUT=true \
WASMTIME_GC_INTERRUPT_PROVENANCE='parent build command, source revision, binary hash, filesystem and host' \
/absolute/path/to/wasmtime-test-binary \
  --exact runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_measurements \
  --ignored --nocapture --test-threads=1
```

The harness checks child exit codes and the exact matching terminal ledger
record, so a wrong binary that runs zero tests cannot silently pass. A valid run
ends with `{"record":"complete","format":"transaction-gc-interruption-v4"}`.
The JSONL ledger is created exclusively and appended by serial children. Records
are flushed and synced before intentional exits. Native files live in a temporary
subdirectory under `STORAGE_DIR`; the driver removes it on return. The external
ledger survives. Keep ledgers outside these native storage subdirectories.

## Settings

Every setting uses the `WASMTIME_GC_INTERRUPT_` prefix.

| Suffix | Default | Meaning |
| --- | --- | --- |
| `LEDGER` | required | Fresh JSONL filename; existing paths are refused |
| `STORAGE_DIR` | OS temporary directory | Existing parent for native storage |
| `CASES` | `chain,shared-cycle,largearray` | Distinct comma-separated workloads |
| `NODES` | `64` | Nodes in each live graph; minimum two |
| `ARRAY_LEN` | `2048` | Reference slots in `largearray`; other cases use two |
| `RESTARTS` | `3` | Planned incomplete-marking process exits; zero runs both arms without marking cuts |
| `MIN_WORK_PER_EXIT` | `1` | Positive u64 minimum selected-checkpoint work advance in each marking-exit child |
| `PHASE_CUTS` | empty | Ordered distinct subset of `closing,sealed,relocated,retired`; closing/sealed require MVCC interleaving |
| `GC_BUDGET` | `stress` | `stress` for small slices; `normal` for public default budgets with one slice per API call |
| `REUSE_ROUNDS` | `2` | Additional completed cycles after the primary comparison |
| `LOG_BLOCKS` | `128` | Initial native log capacity in 512 KiB blocks |
| `MAX_CALLS` | `100000` | Safety limit per GC drive or control-reservation search |
| `RECOVERY_CUT` | `true` | Run the separate pending-publication recovery fixture |
| `MARK_BATCH_CUT` | `false` | After each committed marking exit, fail one new batch attempt in another child |
| `MVCC_INTERLEAVING` | `false` | Opt-in retained-E transaction churn; requires `transaction-mvcc` |
| `CHURN_ROUNDS` | `4` | Committed rewrite/allocation rounds and matching aborts per arm; range 1–10000 |
| `HISTORY_EVERY_BATCHES` | `32` | Full census interval during ordinary driving and subthreshold interrupted waiting; positive. First batch, planned exits, recovery, churn and completion always take full snapshots. One restores per-batch observation. |
| `PROVENANCE` | `unspecified` | Parent-supplied build/source/binary/host label |

`ARRAY_LEN=2048` names a slot count, not a >64 KiB record guarantee. The parent
can use `4096` for a larger encoded record if capacity permits. Budgets are identical in both primary arms. `stress` uses 256 inspected bytes
and one work unit per slice, eight slices per batch, metadata work eight, and
one slice per API call. `normal` uses public default budgets with `max_slices=1`
so each API call yields at a host boundary. `MIN_WORK_PER_EXIT` requires the
selected committed work frontier to advance by at least that amount in each
marking-exit child; call counts and attempted tracing do not satisfy it. Increase graph size
or reduce restarts if the run rejects an exit because marking already finished;
the driver never silently substitutes a completed cycle for a marking cut.

## Workloads and sequence

Each arm starts with its own fresh native files. Guest transactions create one
graph and then replace it with another, leaving ordinary obsolete object data.
All current node values are `10000 + index`; old graph values are negative.
Numeric identities are learned once from seeding and saved in an independent
oracle; every expected value, edge and array slot is constructed independently.

* `chain`: nodes point toward node zero, whose next edge is null.
* `shared-cycle`: the chain closes into a ring, and every node also shares an
  edge to node zero.
* `largearray`: the chain plus the configured reference array. Every slot aliases
  the head except the last, which aliases the tail.

Four persistent globals retain the head twice, tail, and reference array. The
oracle checks exact numeric identities, all values/edges, cycle closure, shared
edges, every array slot and the persistent root-ID set on repeated cold opens.
After completion it also checks the exact live object set and guest-visible
values and reference equality. During exclusive unfinished marking, guest instantiation is
blocked, so checks use the existing object-table and root metadata APIs without
completing the cycle. MVCC churn uses guest instantiation only when the public
report explicitly admits transactions.

The uninterrupted arm opens once and drives the cycle to completion. The
interrupted arm repeatedly cold-opens the **same files**, verifies the graph,
and continues the same epoch. Each planned exit requires a public report with
at least one durable batch in that child, a committed work frontier advanced by at least `MIN_WORK_PER_EXIT`, and a
selected checkpoint in `Marking` with pending objects. Completion before a cut
is an error. `RESTARTS=0` still runs both arms, including the configured MVCC
churn rounds; no marking or failed marking-batch cuts occur. Normal budgets must
still admit every configured churn transaction before completion. Each child calls `std::process::exit(73)`, skipping Store Drop.

With `MARK_BATCH_CUT=true`, every successful `mark_exit` is immediately followed
by one additional cold child, stage `batch_cut`, on the same files. It requires
the selected checkpoint to match the preceding acknowledged marking exit. The
child arms the existing first matching `MappingIoFaultKind::FenceData` / `After`
hook and makes small GC calls until the injected error returns. Every successful
call before the error must remain in the same epoch and publish zero batches.
After the error, the selected checkpoint must still be `Marking` and match the
entire previous committed manifest reference, work, roots and progress; the
application publication frontier, root IDs, values, edges and aliases must also
remain unchanged. It records `batch_cut`, syncs the ledger, and exits with code
75 without dropping Store. The next child must cold-recover that same older
checkpoint before continuing. Thus each pair contains a prior committed marking
batch followed by one failed checkpoint attempt; phase-exit counts are separate.

The first native fence can occur while initializing a new data extent, before
`flush_gc_dependencies` reaches its pre-log-publication fence. The record claims
only the actual mapping-I/O error return, raw before/after PGC occupancy and
unchanged selected authority. It does **not** claim that every staged page was
flushed, that the fence necessarily came from dependency flushing, or that a
syscall was killed. This optional case observes interrupted checkpoint attempts
without adding production hooks or a broader fault matrix. V1 committed-batch
exit ledgers remain development baselines. This harness emits V4 only; it does
not implement compatibility readers.

After eventual completion, both arms perform two independent cold-process
reopens with full oracles. `primary_complete` and `comparison` describe only
this primary sequence. Additional whole cycles then measure retirement and
physical generation reuse, followed by two further cold-process checks. The
separate recovery fixture runs only in the interrupted arm and is excluded from
the primary comparison.

## MVCC transaction churn

Set `WASMTIME_GC_INTERRUPT_MVCC_INTERLEAVING=true` on a binary built with
`transaction-mvcc`. The driver rejects this setting on an exclusive-only binary.
The original three workloads and both arms remain, with an additional bounded
semantic workload in each arm. At each durable marking publication that
admits transactions, at most one remaining churn round runs before the next GC call.
The harness requires a selected `Marking` checkpoint, and fails if completion
prevents admission. A planned marking exit requires a newly committed round when rounds remain at
child entry. With `RESTARTS >= CHURN_ROUNDS`, each round after the first therefore
runs after cold recovery, under the same retained E epoch. The uninterrupted arm
performs the same fixed number of rounds across marking calls. Completion fails
if any configured round remains unperformed. Subsequent children continue that
same epoch.

Each committed transaction rewrites the existing head value to `1000000 + round`,
moves reference-array slot zero from head to tail, and allocates one new node.
The new node has value `round`, a next edge to the previous extra node (null in
round one), and a shared edge to the original head. A fifth persistent global
roots the latest extra node, retaining the entire extra chain. Original graph
IDs, all unchanged edges, cycle closure and other array slots remain checked.
The captured E roots remain the original three distinct IDs; current persistent
roots add the latest extra ID.

After each commit, a second transaction attempts a different head rewrite and
another allocation, then traps. The harness requires the committed persistent-ID
inventory to remain unchanged, and rechecks every expected payload, edge, root
and array slot. `application_churn` records count committed transactions and
`aborted_attempts` separately, carry the full updated `oracle`, and include
`before` and `snapshot` marking observations. The oracle stores `head_value` and
`extras` (oldest ID first), and is synced before any planned process exit. No cut
is injected between an application commit and its oracle update.

Every later validation exposes `head_value`, `extras`, `extra_count` and
`array_slot_zero_moved`, alongside the original value/edge/identity checks. Final
exact-live-set checks include all extra nodes. Cold recovery, failed batch
attempts, completion and subsequent reopens must preserve the committed latest
values and numeric IDs; the trapping transaction must never become visible.
Application and observer work remains outside GC-call and cold-open timers.

## Recovery interruption

The fixture reuses the existing integration-test mapping fault hook. A subsequent
GC cycle reaches an encoded pending control publication; the first actual
`FenceData` operation succeeds but its acknowledgement is replaced with an
injected error. The child records that error and exits without dropping Store.

A fresh child arms the same hook **before** `open_transaction_storage`. Adoption
of that pending publication reaches a real fence inside open. The injected
mapping-I/O error returns from open; the child records the duration/error and
then calls `std::process::exit(74)`. Cleanup internal to the failing open may
already have run. This covers recovery interruption at an uncertain I/O outcome,
not a kill inside a syscall, an instruction-level crash, or a power failure.
Another cold child resumes, completes collection, and repeats the value/identity
checks. A missing or unexpected fault fails the run. `RECOVERY_CUT=false`
explicitly reports `not_covered`; it never claims a post-open exit interrupted
recovery.

## Ledger scope

`cold_open` times only `open_transaction_storage`; engine/module compilation,
Store construction, observer scans, oracle checks and ledger sync are excluded.
These are cold **process** opens; the OS page cache can remain warm. Per-child
public report totals include every successful GC API invocation, including calls
with no publication. For `batch_cut`, successful-call totals and the final failed
call's elapsed time/count are separate; the failed call returns no report, so its
metadata bytes, slice count and batch count remain `null`. Primary summaries
include the extra child opens, successful-call reports, raw post-error occupancy,
and separately counted failed attempts and durations. They do not invent
failed-call byte totals. `gc_progress` samples are emitted at durable publications and
completion. The primary summary adds disjoint child totals, uses the maximum
measured API duration, and separately sums all cold opens, including final
verification opens. Parent wall times include process startup, compilation,
observers and ledger I/O. None is a hard pause bound or device-traffic measure.

Physical samples use the Store's existing owned `gc_page_reader`, following the
raw counters in `durable_gc_measurement_tests/physical.rs`. They report native
block states, payload occupancy, mapped capacity, PGC stream log-entry/log-block
counts and data-extent counts/blocks. `pgc_data_extent_tail_bytes` sums the raw
extent-header append positions (`tail_block_delta * block_size + tail_in_block`),
including headers/padding. It measures observed mapped extent tails, not
checkpoint dependency bytes, authenticated page payload, or proof of a complete
flush. Before/after counters are reported without inventing failed-attempt byte
attribution. Counts include all physically present
active/sealed PGC history; data extents can contain staged pages. Log entries are
raw entries with validated CRCs, not a selected-checkpoint dependency count.
Metadata is a subset of state totals; payload counters exclude Metadata. File
length and Linux `st_blocks * 512` are reported separately. Reading a snapshot
does not open an ownerless Native handle or initiate allocator repair.

An owned recovery metadata scan selects committed authority. The paged reader
then reports the full encoded manifest reference, epoch, sequence, phase, committed root cursor, discovered and
pending counts, cumulative work and next pending ID. Captured root IDs and GC
birth frontier are distinct from current persistent root IDs and the selected
control authority's stream-birth floor/carried-root counts. The stream-birth
floor is not an object liveness count. Application publication frontiers and forgotten-commit totals are also observed
to reject application changes during a batch cut. `checkpoint.next_pending_cursor` is null exactly when `next_pending_id` is
null; otherwise it contains `{object_id,cursor}` recovered from the committed
entry for that one pending object. This is an adapter-defined scan cursor; the
current retained reader uses the next logical field/element ordinal. The generic
core does not prescribe byte units. It is not an all-object cursor census. Same-object
cursors cannot regress within the same immutable view; completed objects may
disappear from this observation. The root cursor remains a separate field.

`control_retired_bytes` comes directly from public reports, and reclaimed chunk
reports remain separately scoped. `generation_reuse` compares identical durable
incarnation/region/block keys across samples and records generation advances;
`not_observed` is an honest outcome of a finite configured reuse workload. No
storage bound or unlimited-crash guarantee is asserted.

`snapshot.history` is the sibling owned-reader `pgc-history-v1` observation.
It inventories validated physical addressed PGC history, walks the selected
manifest metadata closure, and partitions records into `selected_closure`,
`other_published_manifests`, `other_published_dependencies` and
`unreferenced_images`. Each category and `total` reports `records`, `record_bytes`
and `payload_bytes`. Record bytes include 44 bytes of storage/envelope framing;
payload bytes exclude it. Shared dependencies count once. Raw extent tail bytes
balance validated record bytes plus extent headers and unknown residual bytes.
Historical dependencies may have retired gaps, counted separately. Unknown
residual bytes and unreferenced images do not establish reclaimability or failed
attempt attribution. These categories describe GC metadata images, not every
object/control/reader dependency needed to prove a complete live-byte bound.
Observer history scans run after recovery measurement has finished.

`cold_open` and `recovery_interruption` each carry `recovery_measurement`, taken
with the observer enabled only around `open_transaction_storage`. Explicit
tokens propagate its shared accounting into owned recovery workers; worker
guards must finish before the sample is sealed.
The serialized sample includes `valid` and these integer fields:

* `gc_record_reads`, `gc_record_bytes`: actual complete raw addressed GC-record
  reads, before CRC validation, including repeats.
* `unique_gc_records`, `unique_gc_record_bytes`: distinct addressed records read.
* `repeated_gc_record_reads`, `repeated_gc_record_bytes`: repeated addressed reads.
* `manifest_scan_steps`, `manifest_scan_work`, `manifest_candidates`: successful
  manifest-scan progress and candidates observed during open.
* `certificate_groups`, `certificate_frames`: committed certificate-capture
  observations during open; repeated captures across passes are counted.

Samples must be valid and satisfy `reads = unique + repeated` and the same byte
partition, using checked arithmetic. Uniqueness uses the complete 80-byte GC
reference within that single open. These count instrumented GC recovery operations in the scope and its explicitly
propagated worker scopes, including those reached before
a failed open returns. They exclude observer scans and do not measure total native/application replay CPU or device traffic.
The separate `native` counters describe observed entry/cursor/reduction/hydration
visits; ordinary bulk, cursor and addressed scalar entry visits partition into unique physical entries
and repeated visits within each open. Ordinary examined entries cannot exceed
retrieved bulk entries, and application cursor commits cannot exceed cursor
commit callbacks. Endpoint, supersession and control-attempt counters describe
additional scoped operations; they are not added to that entry partition. CRC validations cannot exceed entry
visits, and hydration successes cannot exceed attempts. These counters count
work visits, including rereads, rather than distinct application transactions.
The same record can be read repeatedly for validation or selection; such repeats
do not by themselves establish repeated tracing of an object graph.

Exact live-checkpoint bytes, obsolete GC bytes, staged/abandoned-page bytes,
total native/application replay entries remain explicitly unavailable (`null`).
Accepted logical graph-work ordinals are reported separately below.
The native protection census below observes actual object and metadata images,
but conservative control/recovery fences still prevent a complete runtime live
dependency closure. The harness never
subtracts manifest size or selected metadata from total PGC occupancy to invent
those numbers. Observer scans add CPU/RAM/I/O overhead outside GC/open timers;
there is no component-RSS, device-write or page-cache-cold claim.

Full history census rereads retained metadata, so taking it after every batch
can make the diagnostic overhead grow quadratically over a long cycle.
`gc_progress` observations are sampled at `HISTORY_EVERY_BATCHES`, including
interrupted drives still waiting for `MIN_WORK_PER_EXIT`, with a first sample
and an eventual completion sample in each invocation. A test-only in-memory
committed-progress getter prefilters possible marking exits: phase `Marking`,
pending work, and strict work growth meeting the configured threshold. Each
candidate then receives a full native census and the existing selected-manifest
checks before an exit is accepted. The prefilter neither establishes native
authority nor authorizes any GC action. Phase cuts, cold opens, failed checkpoint
attempts, churn and final verification retain their mandatory full snapshots. Public call/batch/byte/time
totals still include every executed GC call. Reported history/occupancy peaks
are sample maxima, not exact instantaneous peaks. Sampling changes observation
frequency only; it does not change GC slices, batch publication or retirement.

## V4 accepted logical tracing

`progress.trace` on each completed drive and top-level `batch_cut.trace` use
`gc-trace-work-v1`. Each sample has checked u64 `callbacks`, `total_work`,
`root_work`, `object_work`, `bytes`, `distinct_ordinal_work`,
`repeated_ordinal_work`, and `valid=true`. Total work equals both root plus object
work and distinct plus repeated ordinal work. Every `views` entry carries
`{epoch,generation,publication_cut,birth_frontier}` and sorted, disjoint, merged
half-open `{start,end}` spans. Span lengths across views equal distinct work.
Only completed non-Yield logical callbacks after committed in-memory work
increases contribute; callback errors and partial decoder CPU do not.

The auditor adds only terminal `mark_exit.progress.trace`, `batch_cut.trace`,
`phase_exit.progress.trace`, and `complete.progress.trace` before `primary_complete`. It never adds sampled
`gc_progress` as new work. It unions ranges by the full view identity across
those processes to compute primary unique and repeated logical work. It also
separates within-child repeats from cross-child repeats. Different immutable
views remain separate even when their ordinal ranges coincide.

Failed marking-batch attempts preserve the selected checkpoint. Their accepted
logical ordinals are therefore discarded from that checkpoint's authority.
`failed_batch_accepted_work` counts all accepted work in those child scopes;
`failed_batch_unique_logical_work` unions their ranges. The reported
`discarded_work_revisited_later` is the unique intersection with subsequent
successful drive scopes, excluding overlap only with earlier work. These are
logical work measurements, not wasted CPU, native decoder effort, or bytes that
can be reclaimed.

Run Python arithmetic checks without a native ledger:

```sh
PYTHONDONTWRITEBYTECODE=1 python -m unittest discover \
  -s tests/transaction_gc_measurements -p audit_interruption_tests.py
```

Real-ledger acceptance and corruption controls require a freshly generated,
complete native v4 ledger; the test script first audits that source unchanged:

```sh
PYTHONDONTWRITEBYTECODE=1 python tests/transaction_gc_measurements/audit_interruption_tests.py /absolute/path/to/fresh-v4.jsonl
```

Arithmetic-only checks cannot establish a positive native-run verdict. Historical
artifacts are neither upgraded nor rewritten; v3 and earlier ledgers are rejected.

## Native replay coverage and protection

The run header and each recovery sample contain `native_coverage`. Version one
labels `native_log_entry_retrievals_and_replay_work` as
`complete_for_labeled_sources_in_explicit_context`, over `begin_finish`, for
`bulk_log_entries`, `addressed_log_entry`, and `committed_cursor_raw_entry`.
The context is `calling_thread_and_explicit_token_descendants`. Explicit
exclusions are headers/nonentry physical I/O, work outside the observation
interval, unpropagated threads, and original GC graph tracing. The auditor checks
this declaration, including the exclusions, without turning it into a total CPU,
transaction, or physical I/O claim. Successful entries preceding a failed bulk
read remain counted; ordinary examined entries are separately bounded by bulk
retrievals. CRC matching is entry integrity only, not payload validity.

Every full snapshot contains `protection` in `native-protection-v1`. This is an
owned-mapping census of active/sealed payload extents; free/retired extents and
allocator metadata are outside its physical-byte scope. It captures current
resident object winners and retained E addresses, actual immutable record
images, source-registry refusal checks, native backend eligibility, completed liveness predicates,
selected PGC dependencies, and surviving log pointers. Here `current` means the
resident directory winner, not graph reachability.

Physical bytes partition into records, headers, padding and unknown residual.
Record bytes partition into directly protected, obsolete but protected, unknown,
and reclaimable records. Reason totals overlap and must never be summed as a
partition. Whole reclaimable extent bytes require a completely obsolete chunk,
no unknown bytes or fences, and backend eligibility; reclaimable records sharing
a protected chunk do not establish reclaimable physical extent bytes. The
auditor reconstructs all these totals from the emitted extent/record inventory,
checks physical identities, ranges and aliases, and reports independent sampled
maxima.

This capture declares `exact=false`: dependency, control, recovery and reader
cause coverage remains conservative. The other declared scopes are physical
inventory, object bodies, current, E, sources and retirement predicates. Explicit
fences include copy-stream recovery, surviving log pointers, non-object/non-PGC
records, and source-registry protections without separate reason attribution.
The read-only source probe uses the actual refusal conditions for leases
(including readers), overlapping retirement intents, quarantine, a full intent
table, and global serial exhaustion. It creates no retirement intent; these
combined refusal causes remain the lowercase `source` reason.
Unknown bytes remain protected; no unreferenced record is inferred garbage.
Coverage and exactness are validated independently of byte balances.

## Failed marking-attempt images

Every `batch_cut.failed_attempt_images` uses `pgc-failed-attempt-v1`. Actual
before/after captures compare validated PGC immutable image identities and
publication identities around the isolated append-only marking attempt. Produced
images carry storage incarnation, region, chunk, generation, offset, byte length,
digest, and publication status. The auditor checks unique identities and
nonoverlapping address ranges within each physical generation; digest changes
cannot conceal an alias.

`produced_record_bytes` equals both the sum of produced image lengths and the
partition into published, unpublished, and publication-unknown record bytes.
Publication-unknown bytes apply when publication capture is incomplete.
`preexisting_newly_published_record_bytes` and `disappeared_record_bytes` are
separate counters. `exact` requires isolated append-only execution, complete
image and publication inventories, and no disappearance. This marking fixture
also requires zero produced published bytes, zero preexisting newly published
bytes, and zero disappeared bytes, matching unchanged publication authority.

These counters cover PGC records in the observed attempt, including successful
pre-fault GC calls in that child. They do not establish complete object-copy
production, wasted device traffic, or reclaimability. Unpublished images remain
subject to protection; no reclamation conclusion follows from the failed API
return or the byte partition. Samples are archived in each audited batch detail.

## Operational retirement decisions

Terminal `mark_exit.progress.retirement_measurement`,
`phase_exit.progress.retirement_measurement`,
`complete.progress.retirement_measurement`, and top-level
`batch_cut.retirement_measurement` are required `native-retirement-decisions-v1`
samples. They record existing collector calls, excluding observer predicate
probes. Each event names its path (`whole_dead`, `pgc_history`, or `control`),
decision, full storage incarnation/region/chunk/generation key, native span
blocks and extent bytes, optional record offset, and record bytes.

The auditor accepts only the decision names emitted by those paths. It checks
native span sizes, record bounds, stable physical identities, per-decision
summary counts, probe bytes, and unique extent totals. For whole-dead and control
paths, `retired` must follow an observed successful backend result. Only
`retired` counts actual retired extent bytes. `backend_retired` is intermediate;
`backend_refused`, source/transition-guard refusals, and
`backend_error_uncertain` do not count as retired. Source/transition-guard events
aggregate source leases, readers, intents, and quarantine without inventing
separate reader attribution.

Event visits and record probe bytes measure work and can repeat. Unique
proven-obsolete records deduplicate `(physical key,offset,record_bytes)`;
actual retired extents deduplicate their physical key and byte size. Both keys
include generation, so reuse remains a distinct physical incarnation. These
extracts are not disjoint storage partitions, and an obsolete record alone does
not prove that its containing extent can retire. Primary-cycle and all-cycle
terminal extracts are archived separately; cumulative progress samples are never
added as new events.

The snapshot's native capture `coverage` also declares selected-control closure,
uncovered-LP protection, the source/reader union, and allocator-tail eligibility.
The auditor checks these explicit capabilities while preserving the separate
conservative scope flags and the stated remaining unknown causes.

## Optional later-phase process cuts

The v4 run header always includes `phase_cuts`, even when empty. `PHASE_CUTS`
selects a distinct ordered subset of `closing,sealed,relocated,retired`.
Closing and sealed cuts require MVCC interleaving. Phase cuts run only in the
interrupted arm, after every marking/batch-cut pair and before the primary
completion child. Their stages are `phase_closing`, `phase_sealed`,
`phase_relocated`, and `phase_retired`, with restart indices starting at zero in
the selected subset's order. Each exits with code 76 and emits `phase_exit`.

Each phase terminal carries a full drive result, trace and retirement sample.
`incomplete_marking=false` distinguishes it from a marking cut; it does not
claim cycle completion. Its validation has `exact_live_set=false`, and its
`cut_report.transactions_allowed` must be false. The targeted predicates are:

* Closing: `after.runtime_closing=true`.
* Sealed: `after.runtime_finalized=true` and
  `after.checkpoint.final_union_sealed=true`, before relocation.
* Relocated: the cut report has `copied_objects>0`.
* Retired: the cut report has positive `control_retired_bytes` or nonempty
  `reclaimed_chunks`.

For relocated/retired cuts, runtime finalization is required only when MVCC
interleaving and an earlier configured sealed cut establish that context.
Subsets without sealed may target initial capture work. Every snapshot has
boolean `runtime_closing` and `runtime_finalized`; an exclusive configuration
reports false flags rather than claiming a retained-F observation. Each selected
checkpoint also has a boolean `final_union_sealed` decoded from RGC6 context.

All phase terminals contribute to primary report totals, cold-open counts,
full-view trace unions and operational retirement extracts. Their exact serial
schedule is audited. Cold replay after relocation/control publication can
legitimately replace PGC authority, retrace work or start another immutable
view. The auditor therefore keeps the same-epoch rule for marking cuts and
imposes no cross-phase checkpoint equality. Full view identities keep such trace
ordinals distinct. Small phase-cut jobs and large late-array jobs can be run
separately to bound diagnostic runtime; an empty phase list asserts no coverage
of these cuts.

## Selected PGC dependency visibility

Required `snapshot.protection.pgc_dependency_closure` records a one-pass traversal rooted
in the native recovered selected manifest, rather than a possibly newer or
stale in-memory collector reference. It contains `selected_manifest_ref`,
`resident_pages`, `complete`, `unknown` reference/cause pairs, and
`selection_error`. A successfully read referenced page remains positive
protection evidence even when its opaque payload prevents discovering children.
Missing or opaque dependencies remain explicit unknown requirements; an absent
image is never inferred reclaimable.

The auditor checks the selected reference against the snapshot checkpoint when
selection succeeds, validates full 80-byte references and unique unknown entries,
and checks completeness against unknown causes and selection failure. These
samples are archived separately from the physical census. Final v4 requires this
observation; earlier draft v4 ledgers without it are superseded development artifacts. A complete selected
PGC traversal does not establish a complete runtime dependency closure:
`scope.dependencies` remains false for unselected, opaque and other requirements.

## Qualified marking-cut depth

`primary_cut_progress` is reported only when primary terminal traces form one
immutable view with a contiguous ordinal union starting at zero, and every
marking cut belongs to that full view. Its denominator is the actual observed
unique logical work, including cross-process deduplication, rather than a
configured graph-size estimate or total work including repeats. Each cut reports
selected committed work, its fraction of that union and the raw pending cursor;
`max_cut_fraction` reports the deepest selected cut. Multiple views, incomplete
ordinal coverage, or no marking cuts yield null. Scan cursors are adapter-defined; the current retained reader uses the next
logical field/element ordinal, while the generic core does not prescribe byte
units. These fractions do
not establish CPU completion percentages or storage bounds.
