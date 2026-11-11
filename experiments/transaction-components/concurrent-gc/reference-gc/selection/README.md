# Exact collector binding in the existing RGC6 context byte

Design GO before writer semantic edits. TLC matched 17/17 outcomes (4 safe,
7 faults,6 witnesses). This separate refinement leaves the original22 frozen
model inputs/results unchanged. No runtime edit, Cargo run or commit by this lane.

This refinement applies ONLY when a PGC checkpoint/context is present. Every
modeled initial state includes a stored marker; there is no C-only/absent-context
state in the 17 cases. A complete PGC checkpoint is covered while it still exists;
completion alone does not imply its metadata must remain forever.

With a checkpoint present, the previous boolean marker mapped both Retained and
Reference to0. Changing its sidecar and requested collector could therefore allow
the incompatible checkpoint. Exact context identity now binds that checkpoint to
the selected algorithm. This matters especially for a partial Reference import:
its SEEN|DONE subset is not a retained traversal cursor/finished closure. A
retained tracer could regard an imported root as already scanned and omit its
unimported children. The Reference protocol instead retraces ALL captured roots.
The selection model checks kind separation; the original22 protocol model checks
partial-import retracing. These are separate, complementary obligations.

After required PGC evidence has been safely forgotten, common C-only storage may
have no checkpoint kind to compare. Normal sidecar selection/type checks and C
publication/reclamation checks still apply, but the model does not bind historical
collector identity after that context is absent. Do not add a C-only kind record,
retain obsolete GC metadata, or introduce a pause merely to make a tamper fixture
reject in that state. No cryptographic sidecar binding is claimed.

## Accepted native contract

Use the existing byte254 as an explicit three-value code: RetainedGraph0,
ParallelSnapshot1, Reference2. Keep RGC6 magic, 340-byte size, all other offsets,
reserved bytes and existing sidecar tags (Reference6table/7offset) unchanged.
The enum's Rust declaration order differs: encode/decode with explicit matches,
never a discriminant cast. Reject unknown context marker bytes above2.

Carry TransactionPersistentCollector through context construction/capture and
closing. Closing must decode/preserve the exact collector kind; it must not
collapse Reference to a false boolean or default Retained. Replace the obsolete
private parallel_runtime_context boolean helper with an exact-kind decoder;
update all its producers and consumers without compatibility aliases.

When a PGC context is present, recovery/open/adoption requires context kind ==
selected collector, for both complete and incomplete checkpoints, before
accepting that checkpoint as runtime/reclamation authority. Checked-storage tag equality remains required separately. Reference
still rejects interleave=true even when complete. Unfinished Reference and
Parallel still require Roots, root_cursor0,pending0. Retained's legitimate durable
traversal cursors remain supported. These are independent checks; exact kind
does not prove shape or root/source correctness.

Do not reinterpret experimental Reference0 as Reference when selected=Reference.
That compatibility fallback would recreate the ambiguity: a genuine Retained0
context plus a changed Reference sidecar could be accepted. Existing Retained0
and Parallel1 semantics remain; experimental pre-marker Reference files need
recreation rather than an ambiguous compatibility reader.

## Concrete source hooks

* state.rs::paged_runtime_context_for_mode and advance_gc_capture: replace the
  private parallel bool with the actual collector; context[254] uses exact code.
  Keep retained-only convenience fixtures explicit rather than inferred false.
* state/retained_closing.rs context rewriting: preserve decoded exact kind.
* state.rs::decode_paged_runtime_context and recovery kind comparison: accept
  only0..2 and compare decoded enum with the actual selected enum. Recovery
  already has the actual selector from Store reopen/current-cycle paths.
* interruption_measurement_tests/history.rs contains another c[254]<=1 parser;
  update its kind range so Reference context is not accidentally dropped.
  Update Reference-specific fixtures that constructed false/Retained contexts.
* persist/direct_trace_rebind.rs requires context[252..260] allzero. Keep this
  check: exclusive Retained0 is the only supported moving-rebind policy. It
  correctly rejects Reference2; broadening that guard would weaken the chosen
  nonmoving Reference contract.
* Checked-storage sidecar tags6/7 and Reference capability/scheduler behavior do
  not change. Generic completed-mark import, acknowledged publication, source
  leases and physical reclamation remain the previously reviewed contracts.

## Model coverage

All three originating collectors, all requested selections, sidecar tampering,
complete/incomplete phases, root cursor/pending bits, interleave and context
rewrite are explored. Sidecar tampering changes requested collector and sidecar
kind while the validated checkpoint marker stays fixed. Exact equality
rejects crosskind adoption even after that tamper. Unknown byte3 is rejected.
Complete Reference interleaving is separately rejected; incomplete import shape
is checked independently. Legitimate retained scan cursors are accepted.

Faults demonstrate the old boolean collision, ignoring the context marker,
legacy Reference0 fallback, omitted Reference import shape, omitted complete-
Reference noninterleave check, an old <=1 parser rejecting valid Reference2, and
closing rewriting the kind to0. Witnesses reach accepted Reference complete and
partial states, Parallel partial, Retained nonzero cursor/pending, rejected
sidecar tampering and preserved Reference2 after closing rewrite.

The model assumes a PRESENT checkpoint/context is validated and immutable except
for the intended fact-preserving rewrite. It does not claim cryptographic
resistance to coordinated arbitrary modification of all checkpoint bytes and
sidecars. Generic manifest checks, physical source identity, full-trace/partial-
import safety, publication uncertainty, actual byte codec/CRC and feature builds
remain native obligations or the existing22 model's scope. The context uses a
small abstract code, not a proof of the entire byte layout. There is no latency,
liveness or new concurrency claim. Marker change is a selection-contract
refinement, not another graph algorithm or publication protocol.

Reproduce with the recorded JAR hash and:

    python3 evidence/inputs/check.py --jar /path/to/tla2tools.jar --output-dir /fresh/output

Frozen configs/model/runner, JAR identity, exact commands and full compressed
logs are in evidence. RESULTS.md lists state counts. Astra findings and source
receipt accompany this proof. Parent owns writer edits and native qualification.

Astra final model review returned GO. The Reference rewrite witness is a
helper-level identity-preservation check; it is not a claim that noninterleaved
Reference reaches native F closing. GenericValid abstracts all other existing
manifest/page/cursor checks.

Native qualification scope correction: a tamper test run after a full GC may
find that PGC metadata was legitimately forgotten. Selecting a different
compatible collector after changing the sidecar in that C-only state is not a
counterexample to this checkpoint-present lemma. The meaningful negative fixture
must first acknowledge a partial Reference import and verify that its PGC proof
still exists before changing sidecar/selection. Use a test-only helper/fixture,
not a production hook or artificial proof retention. Parent owns that correction
and its execution. No native semantic change follows from this scope correction.
