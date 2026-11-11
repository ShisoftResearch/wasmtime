# Reference native integration review

Final source verdict: GO; no remaining blocker found in the tracer, mandatory
source preparation, exact completed-mark import, sequence handling or recovered-
state admission. The previously flagged Reference validation gap is now closed
by the actual collector selector at private recovery entry points. No runtime edits or Cargo/test runs by
this reviewer. Parent reports three production checks passed; test qualification
is parent-owned. Exact reviewed hashes are in native-integration-review.json.

## Recovery format and exact selection binding: resolved

The actual TransactionPersistentCollector selector and methods live in one
always-compiled transaction/collector.rs, re-exported from transaction/mod.rs.
The existing public feature-gated API is preserved. There is no duplicate enum
or recovery bool pair. validate_gc uses the internal always-compiled state
configuration type; components and feature-neutral recovery import the shared
selector. State entry validates algorithm.validate_gc before side effects.

Native qualification exposed a missing binding in the earlier accepted boolean
context: both Retained and Reference used byte0, so changing only a Reference
sidecar to select Retained could pass checkpoint selection. The previous source
review's reliance on sidecar tags did not establish independent checkpoint kind
binding. The separate selection/ model checked17 outcomes BEFORE the writer
change; it now supplements, rather than changes, the original22 protocol proof.

Current accepted RGC6 encoding uses existing byte254 with explicit matches:
RetainedGraph0, ParallelSnapshot1, Reference2. Rust declaration order is not used.
The 340-byte size, magic, offsets, reserved fields and sidecar tags6/7 remain.
decode_paged_runtime_context permits only0..2; runtime_context_collector returns
the exact selector. Unknown marker values fail before matching/adoption. There
is no old Reference0 compatibility fallback. Genuine Retained0/Parallel1 remain
valid. The previous parallel_runtime_context helper/private capture bool is gone.

Capture receives the actual selector and writes its exact byte. Closing decodes
and preserves the existing kind while adding final-view context. This helper
preservation is reviewed even though noninterleaved Reference does not execute
F closing. The history decoder now accepts byte2; direct_trace_rebind retains
its all-zero mode restriction, correctly permitting only exclusive Retained0.
No moving Reference policy is inferred from the broader decoder range.

prepare_durable_gc_recovery and recover_paged_gc_from receive the actual
collector. Store reopen, current-cycle recovery and the stress fixture pass that
selector; retained-specific internal test helpers explicitly choose Retained.
Recovery requires runtime_context_collector == selected algorithm for COMPLETE
and INCOMPLETE checkpoints before accepting continuation or reclamation authority.
WITH A PGC CONTEXT PRESENT, this closes the sidecar-only crosskind alias:
Reference2 cannot be adopted as Retained0 after a sidecar change. The independent checked-storage tag equality
is retained; no test expectation was weakened to accept mismatches.

Unfinished Reference/Parallel require Roots, root_cursor0,pending0. Reference
additionally rejects interleave=true even when complete. These checks precede
RuntimePagedGc installation, retained-body reconstruction and shared runtime
state adoption. The interleave guard can follow structural context validation
without authorizing that incompatible context. Generic manifest/source checks
and selected-control authority still apply; exact identity is not a root proof.

The source guard tests were read, not executed. Metadata fixtures check malformed
Reference retained cursors and complete interleaving before cycle installation,
valid partial-import root enumeration, and crosskind partial-context rejection.
The real graph test holds actual GC/MVCC admission, captures two roots over three
objects, acknowledges one imported identity, cold reopens, verifies ALL captured
roots remain required, completes the full three-object trace and reads value42
plus alias1. Imported DONE bits never replace traversal. Parent/worker owns test
execution. The corrected FenceData injection is a fixture qualification issue;
this source review does not claim its runtime outcome.

## Tracer and graph adapter

durable_gc/reference.rs holds only Vec pending and BTreeSet live, scans all root
callbacks and every edge callback before deduplicating the popped object, and
returns a complete set only after each stream End. Graph errors, Yield,
nonadvancing Item cursors and zero work return errors. FULL_READ uses u64::MAX
for both independent fields, so no representable per-callback bytes/work value
exceeds the supplied budget. A cycle or alias cannot cause repeated object
traversal; slots themselves are still read. Null/scalar slots are represented
by Item None. Native membership checks reject dangling object IDs.

state/reference.rs reads the captured root stream, validates membership, fully
prepares each object on first cursor, refuses preparation that makes no progress,
and calls retained edge_at for the stream. Prepared frame release occurs only
on validated End. No worker, edge memo or cross-object prepared-frame cache is
introduced. The adapter is private to the full-budget tracer; it does not promise
the generic trait's small-budget behavior for arbitrary outside callers.

## Import, acknowledgment, sequence and recovery

advance_reference_trace completes the generic trace BEFORE creating/importing
any marks. Its fresh live set does not use recovered durable DONE bits to prune
traversal. Reimporting every computed ID is idempotent. Shared import requires
Roots/pending0/no flush conflict; exact discovered count is checked at finish.
A full count check is not itself a substitute for graph tracing; here the full
trace precedes it. Existing partial imported IDs are acceptable only from the
same protected captured E; extras would fail the final union count check.

Recreating TxGcPageStore for each ID does not repeat durable sequence numbers:
entry/install only read committed pages and mutate the RAM overlay. They do not
append or publish. flush_paged_gc owns all page writes and copies next_sequence
and next_txid back to the cycle after each flush step. Only those writes consume
IDs. The common recovery reconstruction remains responsible for uncertain tail
writes; no independent Reference sequence allocator was added.

finish_completed_import sets working Marked; needs_flush sees Marked and the
outer shared loop flushes it. flush_inner converts Marked to Complete and commits
that authority before complete() becomes true. Cleanup only runs from committed
Complete and retains all shared selected-control/source-retirement checks.
Partial acknowledged imports remain Roots with no reclamation authority.

Recovery of incomplete cycles reconstructs RetainedGraphView from the saved cut;
durable_gc_recovery_required_roots enumerates ALL captured roots, regardless of
imported DONE bits, before resident winners are loaded. Reference retraces them.
Completed authority avoids reloading E bodies and validates mark dependencies;
old retired backing is not needed merely to replay a completed trace. Error exits
drop the taken in-process cycle and force the common recovery path on retry.

## Public capability, cfg and scheduler

Reference has feature-gated module/import availability and storage tags6/7;
retained/parallel tags are unchanged. Generic import helpers are cleanly renamed
completed names, without aliases. Reference bypasses moving-offset bootstrap
and automatic movement; explicit offset relocation rejects Reference even when
moving support is compiled. Table moving policy remains shared.

Public dispatch validates capabilities before root inventory/bootstrap. The
current state entry also now calls algorithm.validate_gc(config) before any
normalization or capture, covering internal entry bypass. Reference rejects
Some max_slices and interleave=true; its default full call still bounds only
common slice-sized maintenance pieces, not trace RAM/time. Scheduler default
consults compiled default capability; Reference-only default None/false and
incremental positive-Some validation match the accepted contract. Explicit
Reference in a multi-collector build needs a compatible explicit schedule.
No artificial wait/hold phase was added after required work completes.

Astra independently inspected the same native components and found no further
tracer/import sequence blocker. It flagged the same recovery-wiring gap before
the selector extraction. The 22-case model remains unchanged and does not prove
native feature combinations or uncertain I/O. Native tests were inspected for
intended coverage, not executed by this lane.

Astra independently reviewed the final extraction/recovery patch and returned
source GO: actual collector reaches both recovery entry paths; Reference plus
Parallel enforce unfinished shape; Reference noninterleave rejection also covers
complete contexts; selector imports remain feature-neutral. No further concrete
blocker found. Neither reviewer ran Cargo or native tests.

## Final exact-marker source review

Astra independently returned final bounded source GO: encoder/decoder, capture,
closing, current recovery, Store reopen and stress call sites carry exact kind;
Reference exclusivity and import shape remain enforced. No further concrete
tracer/importer/sequence blocker found. Exact reviewed hashes are in
native-selection-review.json. The model22 and selection17 frozen inputs were
verified unchanged. Pending native qualification remains parent/worker-owned;
neither reviewer edited production, ran Cargo/tests, staged or committed.

## Checkpoint-present selection scope; C-only fixture correction

The exact marker check applies when recover_paged_gc_from is given a PGC
checkpoint. Both complete and incomplete checkpoints are checked while present.
If full GC/control cleanup has safely forgotten the PGC metadata, there is no
remaining context kind for this check to authenticate. Common C-only storage
is governed by its normal shared storage/control semantics and sidecar selection
checks. The 17-case selection model starts with a present marker and establishes
no historical/cryptographic binding after it has been forgotten.

Native qualification's full-GC sidecar fixture could reach that valid C-only
state. Its acceptance under a changed compatible sidecar/selection is not a new
runtime defect and does not justify retaining GC metadata or adding a C-only
kind record. The negative fixture must instead publish/acknowledge a partial
Reference import, establish that PGC proof remains present, then change sidecar
and selected collector. This is test-only setup, with no new production hook.

The enum marker remains necessary for a present partial Reference checkpoint:
imported SEEN|DONE identities are a subset from a completed external trace, not
a retained traversal's completed source scans. Under the wrong algorithm, a
root already marked DONE could prevent scanning its unimported children.
Reference recovery must rebuild its own full worklist from every captured root.
Exact marker rejection and the existing partial-import retrace checks protect
different parts of that contract.

Parent reports v3 three-profile qualification each 23 pass/1 fixture failure/
2 ignored, including partial-import reopen, shape rejection and three I/O cuts.
Those reported outcomes are not independent executions by this reviewer. The
remaining full-GC tag fixture is being corrected; no runtime semantic change is
planned. Original22/selection17 frozen inputs/results remain unchanged. This
follow-up modifies docs only and calls for no new pause, kind record or metadata
retention.
