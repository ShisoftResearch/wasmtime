# Stable host-owned GC cycle: model and source contract

Status: source contract for parent decision; no semantic native patch applied by
this reviewer. The optimization remains unmeasured. Models/evidence live outside
all frozen source trees.

## Why this one change

Independent verification of cost-study index
`80b9f76f6c411ed5f135f60398f9c2bb7478ea698de960f97ba256bd65237f13`
checked all 381 files (10,485,556 bytes), including raw outputs from both rounds.
Report status is `diagnostic-36-passed`, postchecks true. This is diagnostic
qualification, not the full component campaign or a new native full-suite pass.

Longest-window take + restore timings (milliseconds):

| Addressing / GC | Round 1 | Round 2 | Operation residual remaining, rounds 1 / 2 |
|---|---:|---:|---:|
| offset / retained | 683.523 | 717.063 | 42.811 / 41.440 |
| offset / parallel | 704.298 | 726.990 | 43.397 / 42.804 |
| table / retained | 268.552 | 257.431 | 16.471 / 16.987 |
| table / parallel | 285.942 | 284.921 | 18.407 / 18.404 |

The measured take/assignment spans account for roughly 94% of the previously
unassigned operation cost. `size_of::<RuntimePagedGc>()` is 56,416 bytes for
offsets and 55,168 for tables. These are type sizes, NOT observed copy traffic.
The timings include the existing context conversion/assignment work and timer
cost. They do not establish how much a Box will save or what LLVM copies.
Reference's single full call spends only about 0.01–0.02 ms in these two spans.

The initial offset snapshot remains about 128–134 ms: about 89–94 ms outside
its callback and 39–41 ms in PreparedCaptureCut for the incremental cases.
Boxing does not target those costs. First-call peak and remaining finalization /
retained-close costs remain explicit limitations. Nested spans are not added.
The same b382 binaries were used as the comparator in this cost study. The
next optimization comparison should use this unchanged **5e6/c84 instrumented
baseline**, keeping all timing markers, work/budget settings and case parameters.
Do not subtract a presumed timer overhead or promise the entire measured span
as savings. Extra timing/code layout changes themselves affect matched results.

## Minimal implementation contract

Base: `5e6e10d3899cb68f033c8d435ad3d4d98a7d9ec5` cost-measurement source.
Expected production changes: **state.rs only**, explicit Box import if needed,
`TransactionState.paged_gc: Option<Box<RuntimePagedGc>>`, and Box::new around
exactly two existing RuntimePagedGc construction expressions:

1. `recover_paged_gc_from`: existing Some assignment after all validation and
   frontier/pending updates. Retain its exact placement and assignment/drop order.
2. `advance_gc_capture`: existing local construction BEFORE the existing initial
   `flush_paged_gc`, then existing `self.paged_gc = Some(cycle)`.

One heap allocation per constructed fresh or recovered host instance. No new
allocation on take/restore/step. A cold recovery constructs a new host instance;
it does not persist a heap address or resurrect a previous allocation.
Keep RuntimePagedGc's fields/order unchanged; keep helper signatures taking
`&mut RuntimePagedGc` and use ordinary Box deref coercions. No Pin, unsafe pointer,
shared ownership, custom Drop, new cache, persistent format, or component API.
Do not change the payload-size measurement to pointer size.

All existing ownership sites stay at their exact lexical locations:

- `durable_persistent_gc_with_collector`: take; config-error restore; exhausted
  slice-budget restore; finalization/retirement-error restore; ordinary incomplete
  restore. No blanket restoration guard.
- Other errors intentionally destroy the local cycle. When appropriate the
  existing maintenance-replay flag is set BEFORE error propagation and drop.
- Complete success assigns None to an already-empty slot, constructs Ok(report),
  and destroys the unused local cycle at the original callback tail. Do not add
  an earlier explicit drop or move deallocation into the assignment timer.
- Fresh publication errors drop the local cycle and capture at their existing
  scopes; existing pending/recovery behavior stays unchanged.
- `start_paged_gc_capture` and `finish_direct_moving_epoch` retain the exact None
  assignment positions. Other normal Store destruction remains automatic.
- `install_prepared_recovered_state` retains paired-field swaps, including
  durable_log before paged_gc; displaced state drops AFTER the shared locks.
  Moving a Box during swap must not drop its payload.

Source audit found no custom RuntimePagedGc/TransactionState destructor or
owned RuntimePagedGc destructuring outside these constructors. Existing code
already freely moves RuntimePagedGc; no self-address/Pin contract is introduced.
ParallelTrace's destructor joins its worker before later retained-view/raw-token/
control fields drop. Box destroys its T payload in unchanged field order, then
releases allocation storage. Raw cleaner tokens must still precede the native
exclusion field. No admission, recovery, visibility, publication, validation,
budget, error-disposition or transaction-policy branch is changed.

A borrow-in-place rewrite would avoid allocation but would require splitting
TransactionState borrows across methods taking `&mut self`, or moving the cycle
out differently. That expands changes to error/recovery paths. Box keeps the
current unique-owner transfer pattern and is the cheaper source change.

## Model and limits

`BoxCycle.tla` is a finite paired inline/boxed source-control model, not a proof
of Rust code generation or the complete collector. Inline IDs and boxed heap
handles project to identical payloads, owner locations, durable authority,
maintenance flags, ordered drop events, and per-transition observable events.
There are two allocation lifetimes, up to three resumed calls, one bounded work
step per call, and one crash. All choices of committed/uncommitted flush errors,
restores, errors, completion and owner destruction are explored within that bound.

Checked: unique ownership; every live allocation accounted for; identical
persistent state and payload; no host pointers in recovery; replay-before-drop;
completion local retained through Ok construction; ordered payload drops;
displaced recovered state destroyed after lock release. Drop dependency groups
abstract the unchanged Rust declaration order. Recovery consumes the selected
validated durable payload, not stale heap data; actual source validators remain
unchanged and are a source premise, not reimplemented in this model.

The common control locations are shared by both sides intentionally: this is a
representation refinement, not permission to change protocol transitions.
Boxed storage is modeled separately enough that lost restore, duplicate owner,
eager completion drop, missing replay, reversed token/exclusion order, stale
recovery, allocation publishing authority, and persisted heap pointer each fail
Safety. Named reachability checks confirm all important branches are reachable.
No liveness, real-time bound, allocator performance, C/Rust memory-safety proof,
or full concurrent GC protocol proof is claimed. Existing guards/validators
and exclusive source ownership are premises retained by the exact patch.

Allocation adds an abort-on-allocation-failure boundary. Crash is allowed before
and after allocation/publication and during destructor steps; crash does not
promise destructors. Durable recovery remains address-independent. No new
recoverable allocation-error API is invented. This is crash/durable-state
refinement, not equivalence of out-of-memory availability or resource usage.

Initial model parse and expression-precedence failures are preserved as
`*.parse-failed*` and `*.eval-failed*`. They were model authoring errors, not
native failures. Actual successful/fault/witness runs and hashes are recorded
in `receipt.json`; expected witness exits are NOT native test failures.

## Qualification after the parent accepts the design

Applied source review must confirm the exact small patch above, followed by
parent-owned compilation and native correctness tests across collector,
addressing and visibility variants. Existing meaningful tests include parallel
Store-drop worker join/reopen, Reference partial-import recovery, native capture
fault/no-effects, pending-publication recovery, moving cancellation/rebinding,
and repeated slice completion. Do not replace them with a Box-only unit test or
relax assertions. Fix any actual compiler/test issue before performance claims.

Then use matched fresh-data timing runs against 5e6/c84 with identical markers,
parameters, placement and work. Compare total GC plus all application work,
longest closed window/API/outside split, first peak, and take/restore spans.
No costly full matrix auto-launch and no benefit claim from this model alone.
