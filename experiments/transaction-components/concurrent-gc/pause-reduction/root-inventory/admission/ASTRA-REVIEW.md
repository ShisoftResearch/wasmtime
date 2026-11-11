# Astra source and model review

Source verdict: bounded GO. No native-GC low-tag-2 contamination found in
supported inventories: global/table filters require transactional Any; passive
segments use the same mask; raw call buffers select transactional Any slots;
host object cells come from validated transaction refs, and extern cells use
explicit Extern encoding. Native VMGcRef roots are separate.

Offset persistent references can use the existing Gc source lease API under
actual exclusive permit. It remains valid with retained protection and closed
user admission. Full rebase before normalization validates current payloads
(already allowing directory refresh), then clears MVCC history; it does not
rewrite roots or relocate physical sources. Close retained admission before the
fallible root loop; propagate persistent errors. Keep success-only memo insertion
after canonicalization. Table/nonpersistent known filtering remains unchanged.

Model verdict: GO for the bounded one-invocation abstraction. Persistent read
or Normalize failure reaches terminal Abort; no Advance follows. At Advance,
every persistent input was processed or cached from a rooted success. Typed
producer exclusion is an explicit source obligation. All 14 recorded outcomes
matched; model/checks equal frozen inputs.

Limits: terminal Abort models only this invocation, not later retries,
admission-latch/RAII behavior or full-rebase state. Native ? must exit before
collector advancement and cache remain call-local. SuccessCache checks Id(h)
rooted, weaker than exact raw canonical-success provenance (PA2 may share PA's
identity); EarlyCache has a valid first-failure counterexample but does not prove
every possible premature insertion detected. In safe actions insertion occurs
only after normalization succeeds. Table's required set is empty: this preserves
the old optional filter, not a new proof of table root completeness.

No reviewer edits, model runs or Cargo runs. Implementation remains parent-owned
and subsequent native integration is not approved merely by this design review.

## Native integration review: one latch/test mismatch

The integrated state.rs loop now executes after the real admission helper and
close_retained_gc_admission, before any capture/recovery or paged_gc.take.
Offset Ok(Persistent) requires shared runtime + actual GC permit, constructs
DirectAddressSpace and resolves via DirectSourceAdmission::Gc. Physical errors
propagate with context; no persistent error reaches known-helper fallback.
Nonpersistent decode outcomes/table ABI preserve known filtering. Success-only
fullbits insertion still follows canonical conversion. No blocker found in
these production changes. Source generation proof, lease lifetime, rebase and
canonical refresh remain within the reviewed exclusive-call contract.

One mismatch requires a test/contract decision: on a fresh initial cycle,
begin_gc_with_policy sets only gc_active. close_retained_gc_admission only
transitions existing OpenTrace to ExclusiveTrace; it does not set pending GC.
The new root error returns before start_paged_gc_capture sets pending. Permit
Drop clears gc_active, and user_admission_open is true when pending is false.
Therefore fresh root failure does NOT latch application admission closed.
The new root_source.rs first test's unconditional closed-admission assertion
should fail on this fresh fixture. This is a contract/test mismatch, not a
shown failure of no-publication/no-advancement safety.

The design handoff's earlier unconditional latch statement was too strong.
Existing OpenTrace errors do latch correctly because pending already exists;
normalization also runs before taking the cycle, so the saved cycle survives.
Preferred narrow correction: fresh-case test asserts Err before capture and
no gc_manifest/no advancement; a separate existing-OpenTrace fixture checks
unchanged authority plus closed admission and retry after dropping the bad root.
Creating pending state on every initial root error would be an additional
semantic change; the 14-case terminal-Abort abstraction does not prove it.
No runtime or test fix was made by this lane.

The tests were inspected: first test registers an invalid typed physical root
through the actual Store API, expects contextual Err/no manifest, then drops it
and retries. Second loops both collectors and keeps only a host root after
clearing persistent globals, drives through a closed seal interval and checks
root value plus child retention. It does not claim host roots survive Store
destruction/reopen. Parent qualification is in flight, not rerun here.

Astra independently found the same fresh-cycle latch mismatch and found no
additional blocker. Full rebase/refresh and earlier successful internal handle
allocations may precede a later root error; capture/manifest/tail do not.
No production edits, Cargo, test execution or commit by this lane. Exact source
hashes are in native-integration-review.json. Frozen model evidence untouched.

## Accepted scope correction and regression follow-up

The parent chose the narrow contract correction: no fresh error latch and no
native synchronization change. The corrected root_source.rs was inspected:
fresh invalid-root failure checks Err/no manifest/unchanged versions and value10
remains readable; a second failure after E completes before F checks unchanged
manifest and blocked user entry; dropping the invalid root allows GC retry.
Both collectors are exercised when available. This resolves the prior test/contract
mismatch in source; test execution and qualification remain parent-owned.

The separate latch/ model matched seven outcomes (2 safe,3 faults,2 witnesses),
checking fresh admission preservation and pending OpenTrace close. Already-closed
pending phases remain closed natively; the test's pending fixture is already
closed before error. The strongest common contract remains no collector advance
or proof write on persistent-root normalization error. Full rebase and internal
canonicalization maintenance can already have happened. Original14 frozen inputs
are unchanged. Read-only source hashes are in latch/native-review.json.

## Final source receipt: review closed

No remaining blocker found in current state.rs and root_source.rs. The production
normalization loop remains the reviewed fail-closed GC-permit implementation:
real permit/runtime required for physical roots, propagated physical errors,
normalization before capture/cycle take, original order and full-bit success
memo insertion after canonical conversion. Runtime coordination remains the
previously inspected fresh-vs-pending behavior; no fresh-error pending latch.

The corrected test preserves fresh application admission (value10 and no
manifest), then injects a bad root before F in an existing pending cycle,
checks unchanged manifest and blocked application entry, drops the bad cell and
completes retry. Host-only coverage now explicitly invokes both host_value=10
and host_child=7 after clearing all persistent globals, crossing a closed seal
interval, and verifies exactly two retained objects. The Val import is explicit.
Both collector alternatives are exercised when available.

README admission claims were checked: fresh error preserves admission; only an
existing pending cycle stays closed. Strong common guarantee remains no new
collector advancement/proof write on persistent-root normalization error.
Earlier rebase/internal refresh may occur; no zero-side-effect claim is made.

Exact current source hashes and changes since the earlier latch receipt are in
native-final-review.json. Parent reports both-table101 and both-offset101 green;
the nine-profile qualification remains in flight, not claimed complete by this
review. No runtime edits, Cargo/test runs, staging or commits by this lane.
Original14 and separate7 frozen inputs/results remain unchanged. Review closed.
