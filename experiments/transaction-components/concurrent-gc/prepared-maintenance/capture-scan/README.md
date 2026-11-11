# Reuse the first scan for a fresh E capture

**GO for the narrow fresh-only path, including staged failure handling.** The
finite TLA+ model matched all 23 expected outcomes across one exhaustive safety
run, fourteen fault counterexamples, and eight successful reachability witnesses.
The safe run explored 2,796 distinct states to depth 18 with an empty queue.
The model covers the capture protocol. The ledger records native verification
and benchmark results. [Optimization ledger](../../OPTIMIZATION.md)

The optimization removes one repeated `with_recovered_region_snapshot` call
when starting a fresh cycle. It preserves the separate physical
`max_observed_pgc_epoch` scan and uses an optional internal capture input.

## Native conditions and ownership

In `state.rs::durable_persistent_gc_with_collector`, the first snapshot callback
already runs after `stabilize_gc_log_history`, under the exclusive persistent
GC permit. Reuse is available only when all of these hold:

- There is no `paged_gc` and no `gc_capture` at the first scan.
- The recovered snapshot selects no PGC manifest.
- `gc_maintenance_replay` is false.
- The same exclusive permit and storage attachment remain in force until
  `start_paged_gc_capture` consumes the result.
- No recovery, replay, publication, control selection, or other authority
  transition intervenes.

In that callback, construct the same owned data the second scan would produce:
application frontier, anonymous commit count, validated `RetainedObjectCut`
encoding, and `RetainedGraphView`. Keep mapped-storage validation,
`total_application_commits`, `RetainedObjectCut::capture`/encoding,
`RetainedGraphView::new` validation, and existing retired-format rejection.
The view owns its inventory, layouts, and mapped-source handles so it can
outlive the callback's `RecoveredRegion`.

Stage a local `Option<Result<PreparedCaptureCut>>` until the call to
`start_paged_gc_capture`.
`Some(Ok(...))` supplies the owned first-scan data. `Some(Err(...))` supplies a
deferred error. `None` uses the existing snapshot path. Keep the option local
to this admission closure, consume it once, and never retain it in resumable
state or across a return. This makes the validity boundary structural; the
logical stamps in the model do not require new runtime or durable fields.

A selected manifest, maintenance replay, existing paged/capture state, or any
intervening authority transition follows the existing scan path. Preserve
the previous-epoch and next-txid handling on that path. A missing proof during
maintenance replay fails before the no-manifest RAM reset. The fallback
requires a mapped snapshot before allocating an epoch. This rejects an
unsupported backend earlier if it returns without invoking the callback.
Checked file-backed stores supply the snapshot, including for an empty heap.

## Failure ordering is part of the contract

The old no-manifest path clears `durable_gc_pending` **before** the second
snapshot's capture validation can fail. Returning a newly introduced capture
error directly from the first callback would leave that latch set. The model's
`FaultEarlyError` reaches this mismatch in one transition.

The first callback therefore stores the result of a nested preparation
operation and returns success for that staged result:

```text
first snapshot callback:
    perform existing first-scan checks and selection
    if eligible fresh E:
        staged = Some(prepare_owned_validated_cut(snapshot))  // Result, no propagation

existing no-manifest path:
    require no maintenance replay
    runtime.set_durable_gc_pending(false)?

at the call to start_paged_gc_capture:
    Some(result) -> propagate error or pass the owned cut
    None         -> existing scan and preparation
    retain existing max-observed-epoch scan and fresh epoch/floor logic
```

Stage **all newly moved fallible preparation work**, including creation of a
reader or mapped view, count validation, cut encoding, and retained-view
construction. An eager `?` for those operations before the reset would have
the same parity bug. Existing errors from the original first scan, including
its mandatory format checks and backend scan errors, keep their original
propagation behavior; only the newly moved second-scan work is staged.

If the RAM reset fails, propagate its error before looking at the staged
result, exactly as the old path would. On a staged validation error after a
successful reset: pending is false, no epoch has been selected or burned, and
no capture metadata has been written. Drop the staged result on every error
and recapture on the next invocation.

`region_runtime.rs::set_durable_gc_pending(false)` updates admission RAM and
clears the retained phase under its lock. It neither publishes authority nor
releases the surrounding exclusive permit. That is why the owned E snapshot
remains valid across a successful reset. If future code changes either fact,
the reuse proof must be revisited; the model includes faults for both a changed
authority and a released permit.

## Epoch observation and later failures

No selected manifest does not mean no PGC records. Immutable provisional pages
can remain after preparation/publication failure. Keep
`GcPageReader::max_observed_pgc_epoch` after consuming the prepared result;
that scan observes provisional allocation attempts independently of manifest
selection. Preserve `fresh_gc_epoch(previous, gc_epoch_floor)` and the immediate
`epoch + 1` process floor burn before later preparation can fail.

The model starts with observed maxima 0 or 2, independently of selected
manifest presence. A witness takes the one-scan fresh path with no selected
manifest, observes 2, and publishes epoch 3. Omitting the scan violates
`EpochFresh`; omitting the burn violates `EpochBurned`. Capture preparation
failure and lost publication acknowledgement also have retry paths. An
acknowledgement-lost manifest is selected on retry and therefore forces the
legacy recovery/fallback path rather than reuse of the previous prepared cut.

## Evidence and limits

[Model](FreshCaptureScan.tla), [checks](checks.json),
[frozen results](evidence/report.json), [hashes](evidence/freeze.json).
The evidence directory contains frozen model/config/runner inputs and full
compressed TLC logs. Fault configurations intentionally require TLC exit 12,
the named violated invariant, and a real counterexample trace.

| Fault group | Checked boundary |
| --- | --- |
| Early propagation / dropped staged error | Reset-before-error parity and validation |
| Existing state / selected manifest / replay bypass | Fresh-only reuse eligibility |
| Reuse after authority transition or failure | Exact snapshot at consumption |
| Borrowed, invalid, or mixed components | Owned coherent validated cut/frontier/view |
| RAM reset changes authority / permit release | Stable exclusive interval |
| Provisional floor skipped / epoch burn omitted | Fresh epoch allocation |

Witnesses reach successful one-scan reuse, deferred validation failure after
reset, reset-error precedence, authority-transition fallback, replay fallback,
successful retry, lost-publication-ack fallback, and fresh epoch selection above
unselected provisional records.

The finite model includes selected/no-manifest states, replay on/off,
no/paged/capture state, build/reset/floor success and failure, one authority
transition, and one retry. It abstracts the existing legacy recovery branch
as a successful authority transition followed by fresh fallback. Existing
first-scan errors abort unchanged.
All valid cut components carry an abstract store/authority/frontier/permit
stamp. Real byte decoding, root tracing, mapped-lifetime correctness, admission
locking, count overflow, epoch overflow, and physical I/O ordering remain
native responsibilities. Preparation writes and manifest publication are
abstract atomic events. The model checks safety and reachability under finite
bounds. The new path performs synchronous cut validation and encoding and the
physical epoch scan.

Reproduce using the exact TLC jar identified in `evidence/freeze.json`
(TLC 2.19 was used):

```sh
python3 check.py --jar /path/to/tla2tools.jar --output-dir /tmp/fresh-capture-check
```

Use a new output directory. The staged capture error and RAM reset error
ordering is exercised by TLC. Native tests exercise fresh collection, crash
and reopen, and provisional epoch observation.
