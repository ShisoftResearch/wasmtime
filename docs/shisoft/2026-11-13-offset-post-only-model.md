# Post-only semantic validation and cold frame adoption

**GO for the bounded phase-2 contract below.** The fresh complete gate passes
66/66 cases: 30 exhaustive safe cases, 17 deliberate invariant-breaking controls,
and 19 reachability witnesses. Safe runs generated 94,085 states, found 54,050
summed distinct states, and left zero queued states. Nothing was written to the
repository; no Cargo builds or commits were made. Inspected production inputs
remained unchanged at `b0d5b2f6e70e52067d2e4971d36dbd96c8b2e265`.

| Module | Safe | Negative | Witness | Safe generated | Safe distinct |
| --- | ---: | ---: | ---: | ---: | ---: |
| PostOnly | 17 | 7 | 13 | 92,894 | 53,114 |
| Frame | 13 | 10 | 6 | 1,191 | 936 |

Single-version pre-witness validation is conservative under the existing cold
immutable-body, exact selected-version, actual-guard, and private-owner contracts.
Physical safety does not require a current semantic witness before speculative
immutable decoding. Accepting or exposing the decoded result does require a valid
semantic observation within this read. This conclusion does not apply to mutable
payloads, decoder callbacks with effects/reentry, MVCC protocol changes, or reads
that expose their result before validation.

Use this sequence for the single-version warm payload path:

1. Retain actual owning User admission, call the existing live fast-admission
   check, preserve staged-value priority and local read permission, and verify
   the unchanged transaction/snapshot/workspace/selected-version context.
2. Decode through the same privately adopted view. **Hold the decoder's Result**;
   do not propagate a body-dependent decode/projection error with `?` yet.
3. If the previously saved witness passes `validate_object_read_witness`, the
   read linearizes at that post-decode Acquire observation. Return the held
   result through the ordinary cleanup/projection path.
4. Otherwise call `capture_object_read_witness(tx, granule, view.read_version())`.
   The expected version must be the exact version attached to this selected body.
   `None` means strict fallback and discarding the speculative result; `Err`
   means error with existing owner cleanup. `Some(future_even)` means save the
   witness and accept the held result. This read linearizes during canonical
   validation while the authority mutex is held.
5. No extra atomic reload is required after a successful capture. Another writer
   may invalidate its stamp before capture returns; that does not retroactively
   invalidate the already certified owned result. Every subsequent read must
   perform its own post validation or exact-version recertification.
6. End the mapped callback and semantic validation before child projection or
   receiver insertion/eviction. Preserve all phase-1 cleanup and invalidation
   behavior. Do not convert a failed capture into acceptance of decoded bytes.

The existing capture implementation checks admission/poison, pending terminal
work, transaction abort state, epoch exhaustion, exact current semantic version,
terminal-owner conflict, and canonical CC validation. It returns the authority
guard's future even epoch, rather than loading a newer unrelated raw stamp.
Those checks remain required. This gate does not authorize simplifying them.

Holding the Result matters: an older selected body can have a malformed requested
field while a newer version has replaced it. If decoding that stale field returns
an error before semantic validation, the caller may see a stale trap instead of
falling back. The model includes a passing delayed-error variant and a negative
control for exposing a stale decoder error early. Canonical CC errors themselves
still propagate normally; they are distinct from speculative decoder errors.

For frame/identity hoisting, the minimal contract is:

- Every new or replacement `DirectFrameFacts` insertion authenticates collective,
  actual guard identity, nonce, source, and exact persistent raw key once. The
  grant must be borrowed from the **destination cache's actual segment**, not
  merely supplied by a caller who has another matching frame/grant pair. A failed
  insertion must not install the frame. Existing cold resolution remains
  responsible for authenticating physical headers and stored logical identity.
- Private ownership binds the immutable frame to that receiver and segment. No
  safe path may transplant it, change its raw key, or retain it across boundary
  invalidation. Clear all frames before releasing the actual permit; fresh
  admission after relocation/reclaim requires fresh cold facts.
- Warm child projection may read `frame.identity()` after parent decoding and
  semantic validation, keeping the comparison against the identity encoded in
  the child's reference. It does not grant child payload permission. The parent
  entry's actual admission sample and continuously held guard cover this
  non-reentrant operation; a second immutable binding check is unnecessary.
- Standalone `cached_direct_identity` must borrow the cache in place, retain its
  actual guard, and call the actual runtime's fast admission check before using
  cached identity. It needs neither a selected payload snapshot nor object-read
  permission merely to identify the protected physical object. Keep existing
  error/unwind cleanup, including failed runtime/context preflight, when removing
  the detached-cache helper; the phase-1 RAII owner is applicable here.
- No frame insertion/eviction may span a mapped parent callback. Cold resolution
  and warm cached-child comparisons still reject a mismatched encoded identity.

`PostOnly.tla` explores two reads and at most two external authority changes.
There is deliberately **no PreProtocol invariant**. Writer locking, canonical
version mutation, pending terminal publication, publication completion, capture
locking, capture validation, capture unlock, and caller return are separate
steps. External changes may occur between successful capture and return. A
reachability witness returns a captured result after canonical authority has
actually been revoked, demonstrating the earlier valid linearization point.
A second witness recertifies again on a later read.

The independent `possible` history monitor observes every state from Decode
through Return. `AcceptedHasLinearization` requires an accepted body-dependent
result to have at least one valid body/version/authority observation during that
operation. It is not consulted by implementation guards. All seven post-only
negative controls violate this actual-result invariant, rather than merely
violating a prescribed placement of checks. The safe cases additionally verify
that the specific nominated post-load or canonical-validation point was valid.

The canonical-CC abstraction is tested in both `tracked` and `permissive` modes.
Tracked mode adds rejection of a changed saved read version. Permissive mode
allows a canonical success without that extra rejection, while still enforcing
revocation and the capture API's exact selected-version equality. This reflects
that the API must establish body/version binding independently of additional
policy rejection; the inspected validators allow success when no saved entry is
present. The wrong-expected-version negative uses permissive mode. It is an
abstraction-level counterexample, not a claim that every current CC policy and
registered transaction schedule can reach it in the full runtime.

`Frame.tla` explores two identity operations and one boundary. It checks foreign
guard/source/nonce/raw refusal, old-owner and allocation-generation reuse,
post-reclaim reacquisition, live admission, the encoded child identity comparison,
and parent mapping retention during callbacks. Child success is reachable with
both payload permission and selected-snapshot flags false. Boundary labels share
a single invalidation/guard-release transition; runtime wiring of each boundary
continues to rely on the phase-1 contract and implementation review.

The receipt is `evidence/checks.json`, SHA-256
`28655ce2df853e93dbd98def1cd22b30171f59063a040fc2089c9f6185973725`.
It binds source/config/runner hashes, exact raw TLC logs, Java version, jar hash,
commands, inspected production inputs, and observed repository commit. All
before/after checks passed. Witness configs include every safety invariant plus
the deliberately false witness invariant. Negative controls isolate their exact
named invariant. Safe runs require exit 0, no errors, exact successful completion,
finished-run marker, one count line, and zero queued states. Controls require exit
12, exactly the named violation and trace-prefix error lines, a trace initial
state, count line, and finished-run marker. Parser failures and timeouts fail.

The runner uses one worker, a 1 GiB heap, and a 90-second per-case timeout, without
state-space constraints, symmetry, simulation, fairness, or safety truncation.
Original full command:

```sh
python3 /home/shisoft/.cache/wasmtime-offset-hoisted-comparison-20261113/post-only-model/check.py
```

The first full attempt failed: adding the history monitor introduced an Init
indentation error, and all PostOnly cases exited 150. Its exact sources, configs,
runner, logs, and failed receipt are preserved under
`attempts/01-history-monitor-parse-failure/`. That attempt is research history,
not evidence of a passing gate. The repaired smoke log is
`evidence/smoke-fixed.log`; only the fresh complete receipt qualifies this GO.

This is a finite protocol gate, not a Rust/refinement or weak-memory proof. Cold
selection, immutable mapping, private ownership, global authority invalidation,
non-wrapping semantic versions, and source retention are assumed from phase 1.
Model arithmetic is mathematical. No performance improvement is claimed before
phase-2 implementation review, native qualification, and comparison with the
first frozen benchmark campaign.

## Repository archive

The parent independently verified all qualified model/config/log hashes and all
safe exhausted queues, then copied this completed outside-repository gate into
`tests/transaction_gc_tla/offset_post_only/` before the phase-2 production change.
The first frozen native/benchmark source was unchanged during the gate. Original
failed parser/semantic attempts remain under `attempts/` and never count as
passing cases. The original REPORT and receipts remain byte-identical there.
Replay needs the recorded baseline source at the runner's configured REPO path;
use a separate evidence directory rather than overwriting frozen receipts.

## Integration review decision

After both payload and identity paths borrow their cache in place, the old
`with_direct_receiver_cache` helper has no production caller. Astra confirmed
that removing its offset-only `restore_revision`, exhaustion checks and four
helper-specific tests requires no additional protocol: there is no detached
cache to restore. Preserve private ownership, actual destination adoption,
error/unwind cleanup, clear-before-permit-release, non-wrapping nonce advancement,
and clear-before-workspace-wrap. The table counter is untouched.

Identity alone needs no active payload context, selected snapshot or payload
permission. Tref cast and permission acquisition callers retain their existing
context checks. Actual identity hits still sample live admission; null words
and cache misses expose no facts and return ordinary fallback. Payload reads
retain active/thread/terminal validation and context-error cleanup.
