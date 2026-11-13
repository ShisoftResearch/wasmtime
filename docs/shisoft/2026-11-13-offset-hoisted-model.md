# Offset hoisted-view model gate — 2026-11-13

**GO for the conservative implementation contract below.** The fresh gate passed
112 cases: 46 exhaustive safety checks, 48 intentional invariant-breaking
controls, and 18 reachability witnesses. The safety runs generated 9,124 states,
found 4,144 distinct states across separate runs, and left zero queued states.
These are bounded, separate obligations, not a composed GC proof or a proof of
the Rust implementation. Production review and native qualification remain
separate work.

The inspected baseline was `26223e7c3b3b9ab42319fefc8b5cc85b737d188f`.
The parent reports committing the gate as `a54dea8860` before production edits.
The model, configurations, runner, and receipts were then frozen. This document
does not authorize weakening admission, concurrency control, or source retention.
This task wrote no production code, ran no Cargo builds, and made no commits.

The minimal safe implementation must satisfy all of the following:

1. **Cold construction.** Select and certify a terminal committed immutable
   application payload with the existing membership and visibility checks.
   Authenticate the native pin's exact backing, source offset, and length first.
   Then run `validate_range(payload_start, len)` under the actual collective
   permit, validating the entire payload against the admitted allocation/tail
   and every touched block. Successful completion is a whole-range certificate;
   the four-slot block-proof cache is merely an optimization used while producing
   it. Later eviction cannot undo an immutable certificate. Unsupported pins,
   unavailable block proofs, malformed block metadata, or incomplete extent
   validation must not mint a warm capability. Preserve the existing cold/error
   behavior; malformed input must not become an unchecked fallback read.
2. **Cold shape certification.** If shape work is hoisted, derive shape and
   element count through `project_object_record(header, array_length, Payload)`
   once. This must validate kind, header/array-length agreement, record length,
   divisibility, and count. The private count must imply that every allowed
   native `index * 20` projection fits the exact pinned payload, including the
   array length prefix. Checked cold arithmetic must establish the native
   integer bounds; the model's mathematical integers do not establish them.
3. **Adoption.** Before `cache_borrowed` inserts the view, validate the original
   anchor, selection key, collective binding, actual guard identity, nonce, and
   source. The key binds transaction, snapshot, workspace revision, and selected
   read version. Transfer the certified view into one private receiver entry
   belonging to that exact segment. Reject foreign adoption before byte access.
   Neither a caller-supplied key nor a mapping pin alone grants authority.
4. **Warm use.** Only the restricted receiver-owner path may call an unsafe
   `read_admitted(request)`. Borrow the actual matching segment guard throughout
   the mapped callback. Retain `runtime.validate_user_admission_fast`, current
   staged-object and read-permission checks, unchanged context, single-mode
   semantic witness pre/post validation, or the existing fixed-snapshot MVCC
   validation. Witness refresh must certify the selected semantic version;
   reading a newer atomic stamp cannot relabel an older body. The unsafe method
   is not an independently usable capability detached from these caller checks.
5. **Projection and results.** Keep request kind/index checks and the actual
   checked relative bounds in `ImmutableMappedRange::with_range`. Hoisted shape
   permits removing repeated header/divisibility checks. Certified array length
   may return metadata without exposing bytes. Value reads still use the
   bytewise/unaligned decoder and reject malformed tags/encodings. Return owned
   values only; no mapped reference or raw pointer may escape.
6. **Ownership and boundaries.** Invalidate capabilities at host, poll,
   workspace, transaction, snapshot, terminal, abort, and source changes.
   Discard dependent capabilities before releasing the guard. No receiver
   transplant, detached-cache restoration, pointer-address reuse, or nonce wrap
   may resurrect an earlier owner. Preserve the existing exhaustion behavior.
7. **Split cache borrowing.** Taking transaction/snapshot context once before
   borrowing `direct_mutator`, then borrowing disjoint state fields, is allowed.
   No callback may receive mutable whole-State access during decoding or child
   projection. A cleanup guard must clear the owned cache on error, trap, and
   unwind unless successfully disarmed. Finish the mapped callback and parent
   post-CC validation before child resolution or receiver insertion/eviction.
   Resolving a child's identity does not grant permission to read its payload.
   The existing detached helper may remain for other paths; this gate does not
   authorize changing those paths' restoration rules.

Under those conditions, warm per-field block scans, repeated allocation/tail end
checks, and repeated Weak/collective/source equality checks may be removed.
The immutable pin, the actual user guard, source admission, selection/commit
certificate provenance, context invalidation, and dynamic semantic checks must
remain. Do not extend the fast path to mutable forward/control cells, uncommitted
payloads, bulk payload requests, or uncertified child payloads.

Publication of unrelated data or writer remapping does not invalidate already
certified immutable bytes retained by their own mapping. Quarantine, retained
source transitions, pending admission work, recovery, and coordination poison
can change whether a *new* read may start. Preserve the actual runtime admission
check even when the private ownership binding is proven once. The model allows
an admitted in-flight callback to finish after admission closes: its actual guard
must still exclude destructive repair, relocation, reuse, truncation, and
reclamation. It does not permit repair to mutate protected bytes while that
guard lives. Fixed MVCC selection additionally depends on publication never
backdating a new commit into an already selected snapshot.

The inspected code explains the optimization boundary. Baseline
`user_read/borrowed.rs::read` repeats binding/context checks, allocation checks,
and a touched-block scan for each field. `collective.rs::check_borrowed_binding`
combines identity checks with live admission; removing the former must not remove
the latter. `user_read.rs::validate_range` validates blocks while cycling a
four-slot cache, so a completed scan is distinct from retaining every proof in
that cache. `state/direct_chain_read.rs` supplies staged/permission/context and
semantic checks and performs child resolution after decoding. The baseline
`state/direct_mutator.rs::with_direct_receiver_cache` uses take/restore because
its callback can access State; split borrowing can avoid that cost only by
eliminating that reentry opportunity and retaining cleanup semantics.

The artifacts live in
[`tests/transaction_gc_tla/offset_hoisted_view`](../../tests/transaction_gc_tla/offset_hoisted_view/).
Each module has its own finite state space:

| Module | Safe | Negative | Witness | Safe generated | Safe distinct |
| --- | ---: | ---: | ---: | ---: | ---: |
| `Extent.tla` | 16 | 16 | 7 | 3,483 | 303 |
| `Owner.tla` | 24 | 25 | 6 | 2,226 | 1,653 |
| `Semantics.tla` | 6 | 7 | 5 | 3,415 | 2,188 |
| Total | 46 | 48 | 18 | 9,124 | 4,144 |

`Extent` uses six blocks and a four-entry proof cache, two reads, and an abstract
two-byte stride. Pin authentication precedes full scanning, shape certification,
and adoption. A dynamic comparator retains per-request cached-block checks;
the hoisted path does not inspect that cache. Independent read audit predicates
check actual allocation, tail, pin, block metadata, immutability, request shape,
and decoder behavior. These predicates do not decide whether a read is enabled.
The `SkipFullScan` fault skips the sixth block only after scanning the first five.
Consequently `extent_bad_malformed_uncached_block` reaches `ReadBlocks` failure
on a genuinely unvalidated malformed block, rather than an unrelated early
adoption error. A separate missing-certificate control fails
`WholeExtentCertified`. Unproven and malformed block scenarios also have safe
cold-refusal cases and witnesses. A short pin is tested against cold exact-pin
authentication; the modeled warm range check still uses the actual pin length.

`Owner` explores two reads and one boundary. It separates guard identity,
logical incarnation, nonce, source, anchor, transaction, snapshot, workspace, and
allocation generation. Safe boundary actions clear the owner before guard
release; relocation/reclamation is represented by changing generation while
unguarded. Reacquisition can then establish a new owner and produce a warm read.
Physical pointer reuse cannot substitute for the new guard incarnation. Its
admission labels share the same abstract closing transition: they cover the
caller obligation, not each runtime subsystem's implementation. Error cleanup
checks the actual remaining capability. The child-stage flag resets at every
Begin, so the no-child-with-mapped-borrow invariant checks the current read.

`Semantics` explores two reads and at most two authority changes, including
commit, permission revocation, and unrelated authority access. Read acceptance
uses witness observations or fixed-snapshot permission validation, not the
independent visibility specification. Negative controls cover omitted post
validation, incorrect witness refresh, missing odd publication, epoch ABA,
omitted MVCC permission validation, and backdated publication. `SkipPre` is
explicitly a retained-*protocol* control: it violates `PreProtocol`; the gate
does not claim that removing only pre-validation must also cause an accepted
wrong value when an otherwise sound fixed witness is still checked afterward.

The 18 witness configurations check **all safety invariants as well as** their
deliberately false `No...Witness` assertion. They establish actual warm access,
two-read reuse, warm access after proof-cache eviction and writer remapping,
metadata-only array length, malformed-value rejection, cold refusal, cleanup,
in-flight completion, reacquisition after relocation/reclaim, witness refresh,
and MVCC reading through a later commit. Expected witness failures are not
exhaustion claims. Negative controls isolate their named invariant so earlier
diagnostic failures cannot substitute for the intended counterexample.

The complete receipt is
[`evidence/checks.json`](../../tests/transaction_gc_tla/offset_hoisted_view/evidence/checks.json),
SHA-256 `4e70bf78a97bb57cc49f84149f7720dd3e64d3a979467e1fa0c7fbcc5918834d`.
It binds the runner, all TLA/configuration files, eight inspected production
inputs, every exact raw TLC log, commands, Java version, and jar. Before/after
hashes matched for model sources, production inputs, and jar. The jar SHA-256 is
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`;
Java was OpenJDK `25.0.5.0.3`, build `25.0.5.0.3+1-1-26.04.1-Ubuntu`.

The frozen runner uses one TLC worker, a 1 GiB Java heap, and a 90-second
per-case timeout. No state constraints, symmetry reduction, simulation,
fairness assumptions, or truncated safety searches are used. A safe pass needs
exit 0, no error lines, the exact successful completion message, exactly one
state-count line with zero queued states, and a finished-run marker. A negative
or witness pass needs exit 12, exactly the configured invariant violation and
behavior-prefix error lines, an initial-state trace, counts, and a finished-run
marker. Timeouts and parser failures cannot pass. Subset runs write a separate
receipt and never qualify the full gate.

Original invocation, from the recorded baseline with these model artifacts:

```sh
python3 tests/transaction_gc_tla/offset_hoisted_view/check.py
```

`TLA_JAR` may override the default
`~/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar`. The frozen runner
requires HEAD to equal the recorded baseline for a passing receipt; replay after
the model commit therefore requires a separate checkout of that baseline with
the frozen model artifacts overlaid. Do not rerun into the frozen evidence
directory during production work. The receipt does not certify later production
changes: compare those changes against this contract and validate them separately.

Remaining limits are deliberate. The separate models assume correct cold
selection and existing publication/source-exclusion protocols; they do not
compose those protocols with all GC schedules, prove weak-memory orderings,
verify native integer overflow or the 20-byte ABI, or prove Rust borrowing and
unwind behavior. The GO is for implementing and reviewing the stated API contract,
not for skipping implementation review, native tests, or performance measurement.
