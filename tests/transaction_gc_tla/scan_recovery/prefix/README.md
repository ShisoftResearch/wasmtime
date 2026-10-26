# Closed-prefix bootstrap and self-prefix rollover

This separate gate covers transactional/persistent GC only. Copy/graph models,
configs, manifests and runners remain frozen and unchanged. Native WasmGC is
outside the scope. There is no object map, cache, radix, working-buffer cap,
spill mechanism, legacy reader, format fallback or runtime change here.

## Fixed executable protocols

`PrefixBootstrap.tla` has three application blocks with sequence/slot identities
0, 1, 2 and generations 1/2. Block 0 is a complete object-only transaction;
block 1 is a complete mixed object/root/layout/undo transaction; block 2 is the
retained suffix. Fixed transaction boundaries are the exclusive next-block
positions 1 and 2, ordinal 0. The receipt carries incarnation 9, region 7,
stream 1, the closed exclusive position, closing generation 1 and capture epoch.
These are semantic identities, not byte encodings. No cut inside a transaction
is valid.

The object-only and mixed-blocked trajectories trim just block 0. The carried
trajectory trims blocks 0 and 1. Each discharge is a distinct immutable token:
object 0/value 10, object 1/value 17, root/value 17, layout/value 7 and undo/value
42, qualified by source block and capture. A root or undo carrier is not inferred
from an object carrier. Exact equality rejects a stale capture or missing class.
The model assumes a correct carrier supplies the named fact independently of
the removed source; it does not prove a root/layout/undo replacement codec or
construct those carriers. Without these independent carriers the mixed block
must remain, even when its object has a copy certificate.

Receipt bytes progress 0..2 before a possibly accepted publication. A separate
fixed physical discovery anchor becomes installed only for a committed receipt;
retirement waits for that installation. In a concrete implementation the anchor
must itself be persistently discoverable outside the application prefix being
removed (for example a self-identifying retained GC-role envelope); it cannot be
a pointer stored only in that prefix. This model treats anchor installation and
its read as atomic, independently located durable facts, not a new object index.
Accepted receipt publication without anchor installation leaves the old complete
application stream authoritative. The construction can crash after any step,
including that lost-ack interval. It does not model torn anchor bytes.

Recovery discovers/validates the anchor and receipt **before** opening the
application stream. A valid receipt transfers the closing-LP fact; recovery does
not dereference the deleted closing block. Removed physical slots can be reused
at generation 2. Remaining expected application blocks must have generation 1.
The scan starts at the exact receipt position, or at zero without a receipt, and
requires every consecutive block through sequence 2. An unexpected interior gap
or an unreceipted nonzero start is an error. There is no search for a convenient
later start and no fallback format. Fixed malformed fixtures separately test a
gap, nonzero start, interior cut, wrong scope, wrong anchor generation and an
uncommitted anchored receipt. Recovery must terminate with explicit error and
without admission for each fixture.

`PrefixRollover.tla` has two immutable control bundles, serials 1 and 2,
at fixed physically enumerable slots (control sequence 0 and 1), generations
1/2, and two possible commit seals. Discovery scans these two locations without
first traversing the old control log. The committed seal is the atomic LP for
a complete bundle; bytes progress 0..2 beforehand. Serial 1 initially carries
the old object-0 trim fact and progress cursor 1. Serial 2 carries that **same**
old fact plus separate new object/root/layout/undo facts, all four exact
application-class cuts at 2, and progress `{epoch=7,cursor=2,phase=copy,reserved=3}`.
The old fact keeps capture 1 while newly captured class facts use capture 2;
rollover cannot silently rewrite the old proof to a later capture.

The new bundle also transfers the exact old control-prefix closure
`{incarnation=9,stream=3,exclusive=1,ordinal=0,closingGeneration=1}` and expected
predecessor serial 1. Once the new seal is committed and resolved, old bundle,
seal and data can be removed and their slot reused at generation 2. Recovery
selects the **highest discoverable committed seal first**, independently of
body availability, completeness or generation. Only then does it validate that
selected bundle's body and semantic fields. A missing, incomplete, generation-
mismatched or corrupt newest body is an explicit error even when the older
bundle remains readable. Recovery never falls back to an older readable bundle.
It validates the selected bundle without loading its retired predecessor. A rejected attempt recovers serial 1; a committed
attempt with lost acknowledgement recovers serial 2. The counterexample witness
for independence reaches serial 2 with only its own bundle/seal remaining and
the predecessor slot already reused. Current GC progress is carried in the new
bundle, not in an ever-growing required predecessor chain.

## Reader-selection correction

Parent review identified that the original `Discover` action filtered seals by
readable bodies before choosing the highest serial. That encoded an unsafe
newest-readable fallback. The original 59-check run is preserved as superseded
evidence; its writer fault controls did not establish rejection by the reader.

Revision 2 separates committed-seal discovery from body validation. `found` is
exactly the physically discoverable committed seal set. `selected` is its highest
serial. `Validate` checks that same selected body's presence, expected generation,
complete bytes and integrity before admitting it. It never retries an older
serial. Four additional fixed durable fixtures retain both committed seals and
a complete, readable generation-1 old bundle while the latest body is:

| Fixture | Latest body | Required outcome |
| --- | --- | --- |
| MissingNewest | Absent | Select serial 2, explicit error, no admission |
| IncompleteNewest | Progress 1 of 2 | Select serial 2, explicit error, no admission |
| WrongGenerationNewest | Generation 2 instead of 1 | Select serial 2, explicit error, no admission |
| CorruptNewest | Failed integrity predicate | Select serial 2, explicit error, no admission |

Each fixture has safety and fair-termination checks, a newest-readable fallback
control targeting `NewestCommittedSealSelected`, a validation-bypass control
targeting `MalformedNewestRejected`, and its own reachability witness proving
rejection while the old readable bundle remains. `OldReadableInBadFixture`
checks that premise. The original `EarlySeal` and `ReuseNewBundle` controls
remain writer-invariant checks; they are not counted as reader rejection tests.
The integrity predicate abstracts validation failure; it does not prove a CRC
algorithm. Committed seals themselves are valid, independently discoverable
identities in these fixtures; corruption of seal bytes is outside this model.

## Bounds and remaining integration obligations

These are fixed trajectories, **not all possible logs or graphs**. Bootstrap
uses 3 blocks, 1 receipt, 1 anchor, 5 independent discharge tokens, byte progress
0..2, phases run/discover/open/scan/done, construction pc 0..5, and at most one
crash. Rollover uses 2 bundles, 2 discovery slots/seals, 5 cumulative fact tokens,
byte progress 0..2, phases run/discover/validate/done, pc 0..5, one uncertain
publication and at most one crash. Four additional malformed-newest scenarios
start directly in discovery with both committed seals and the old bundle still
readable; these do not run construction. A crash clears volatile discovery/scan state;
it retains durable bytes, seals, physical generations and retired blocks.
Unresolved construction need not resume: recovery validates the authority
selected from committed discovery identities and terminates with admission or
an explicit error. Fairness covers enabled finite construction
and recovery actions; malformed cases terminate in required error.

The two modules and earlier copy, graph and rollover-component models are
**not a machine-checked composition**. This gate checks finite physical
bootstrap enumeration, exact cut/class facts and predecessor independence. It
assumes the enumerated control locations are available from persistent region
metadata, and assumes atomic validity of committed seal identities / anchors;
bundle-body validation is separate and can fail. It does not prove
production region discovery, allocation of unbounded control slots, torn/CRC
handling, flush ordering at the byte level, a general log parser, semantic
validity of carrier bodies, concurrent writers or Rust refinement. The physical
sequence number of a reused slot is not accepted without its expected generation.

The two-bundle replacement demonstrates removal of required predecessor history,
not an asymptotic size bound on cumulative live facts. Actual runtime receipt /
progress rollover, class-carrier construction, safe physical discovery and
repeated reclamation remain required within the GC goal; this gate does not
justify retaining an indefinitely growing control stream as a final solution.
No native collector behavior is part of this protocol.

## Results and reproduction

Revision-2 frozen run matched **79/79: 28 positive checks, 41 fault controls and
10 reachability witnesses**, in 44.731 seconds. Positive searches all drained
their queues; state counts below apply equally to safety and liveness:

| Scenario | Generated | Distinct |
| --- | ---: | ---: |
| Bootstrap object / mixed | 117 | 106 |
| Bootstrap carried | 112 | 102 |
| Bootstrap gap | 16 | 12 |
| Bootstrap nonzero | 13 | 10 |
| Bootstrap interior / scope / generation / uncommitted | 10 | 8 |
| Rollover normal | 58 | 54 |
| Rollover missing / incomplete / generation / corrupt newest | 7 | 6 |

No depth limit, state constraint, simulation or symmetry reduction was used.
TLC exhaustive exploration uses fingerprints, not a collision-free proof.
All 83 executable-input hashes and 79 log hashes were verified. Process session
53055 is terminal, exit 0. The six-check revision-2 smoke (session 12503) is also
terminal, exit 0, with evidence at
`~/.cache/wasmtime-gc-tlc/scan-prefix-reader-smoke-1/`.

The earlier 59-check run at `~/.cache/wasmtime-gc-tlc/scan-prefix-full-1/` is
preserved as **superseded** evidence. Its original model hash was
`8012a92dba23169e778f2b2f92d29dfea5808537fe1d28ff2803cbfff8cd10b0`;
its passing writer controls did not rule out newest-readable reader fallback.
Original smoke logs, including a corrected precedence parse error, remain
preserved at `scan-prefix-smoke-1/` and `scan-prefix-smoke-2/` beneath that same
cache directory. They are not the current gate evidence.

From the persistent-gc worktree, select a **new** output directory:

```sh
python3 tests/transaction_gc_tla/scan_recovery/prefix/check.py \
  --workers 2 --timeout 120 \
  --output-dir /home/shisoft/.cache/wasmtime-gc-tlc/scan-prefix-reader-reproduce
```

The runner snapshots input bytes once (models, configs, manifest, itself and
jar), hashes those bytes, and executes the captured runner and TLC against the
frozen files. Outputs are outside git; nonempty reused output is rejected.
`freeze.json` records the exact input hashes and invocation; `report.json`
records Java/Python versions, exact per-check commands, expected/actual exit,
counts, log hashes and timings. Faults/witnesses require exit 12 with exactly
the named invariant; parser failures and timeouts cannot count as matches.
A final verification checks all snapshot hashes unchanged. `--check NAME` can
be repeated to select cases. JVM heap settings are tool settings, not product
working-buffer limits.

Evidence: `/home/shisoft/.cache/wasmtime-gc-tlc/scan-prefix-reader-full-1/`.

| Artifact | SHA-256 |
| --- | --- |
| PrefixBootstrap.tla | `36e504495257c67c936256192333836a57c5a296d1bffdb5d13d7c634cb8c896` |
| PrefixRollover.tla | `91a9fa9c1dbc5bb162577614a74b91717ac28ba0a30458424a9f47e624555c8a` |
| checks.json | `6eb9cfc3c22a32e484d3ed9ab6f42df72e3406779eaa625784528dcced6a5f70` |
| check.py | `f8f073431183bc38ea8090e182b135cf04cb729e3fa68f3d9de59a05f04b6e1e` |
| freeze.json | `6e49bd69ef48572a0f77dc8e7382e77d74b70773f4e0649fc68bd1dbd674ff6b` |
| report.json | `990630fad6435019aaf011323617439fc1144184f18a41e3434fd14fb7739ca8` |

## Named outcomes

### Positive checks

| Configuration | Expected outcome |
| --- | --- |
| BootstrapObjectSafe | Complete successfully |
| BootstrapObjectLiveness | Complete successfully |
| BootstrapMixedSafe | Complete successfully |
| BootstrapMixedLiveness | Complete successfully |
| BootstrapCarriedSafe | Complete successfully |
| BootstrapCarriedLiveness | Complete successfully |
| BootstrapGapSafe | Complete successfully |
| BootstrapGapLiveness | Complete successfully |
| BootstrapNonzeroSafe | Complete successfully |
| BootstrapNonzeroLiveness | Complete successfully |
| BootstrapInteriorSafe | Complete successfully |
| BootstrapInteriorLiveness | Complete successfully |
| BootstrapScopeSafe | Complete successfully |
| BootstrapScopeLiveness | Complete successfully |
| BootstrapGenerationSafe | Complete successfully |
| BootstrapGenerationLiveness | Complete successfully |
| BootstrapUncommittedSafe | Complete successfully |
| BootstrapUncommittedLiveness | Complete successfully |
| RolloverSafe | Complete successfully |
| RolloverLiveness | Complete successfully |
| RolloverMissingNewestSafe | Complete successfully |
| RolloverMissingNewestLiveness | Complete successfully |
| RolloverIncompleteNewestSafe | Complete successfully |
| RolloverIncompleteNewestLiveness | Complete successfully |
| RolloverWrongGenerationNewestSafe | Complete successfully |
| RolloverWrongGenerationNewestLiveness | Complete successfully |
| RolloverCorruptNewestSafe | Complete successfully |
| RolloverCorruptNewestLiveness | Complete successfully |

### Fault controls

| Configuration | Expected outcome |
| --- | --- |
| BootstrapEarlyReceipt | PublishedBytesComplete |
| BootstrapObjectOnlyMixedTrim | PublishedClassesExact |
| BootstrapDropRoot | PublishedClassesExact |
| BootstrapDropLayout | PublishedClassesExact |
| BootstrapDropUndo | PublishedClassesExact |
| BootstrapStaleCapture | PublishedClassesExact |
| BootstrapAnchorStaged | AnchorCommitted |
| BootstrapRetireUncommitted | RetirementAuthorized |
| BootstrapOvertrimMixed | RetiredOnlyCovered |
| BootstrapReuseSuffix | LiveSuffixGeneration |
| BootstrapAcceptBadScope | SelectedReceiptValid |
| BootstrapAcceptBadGeneration | SelectedReceiptValid |
| BootstrapAcceptPartialCut | SelectedReceiptValid |
| BootstrapAcceptUncommitted | SelectedReceiptValid |
| BootstrapGuessNonzero | ReplayStartAuthorized |
| BootstrapSkipGap | ReplayStartAuthorized |
| BootstrapReadDeletedClosure | GoodRecoverySucceeds |
| RolloverEarlySeal | CurrentBundleDurable |
| RolloverDropBootstrapSeal | LatestPhysicallyDiscoverable |
| RolloverDropOldTrim | OldTrimFactsPreserved |
| RolloverDropRoot | ExactRootDischarge |
| RolloverDropLayout | ExactLayoutDischarge |
| RolloverDropUndo | ExactUndoDischarge |
| RolloverStaleRoot | ExactRootDischarge |
| RolloverObjectCutOnly | ClassCutsExact |
| RolloverDropProgress | ProgressPreserved |
| RolloverWrongGeneration | ControlClosureExact |
| RolloverWrongPredecessor | PredecessorExact |
| RolloverRetireBeforeSeal | RetirementAfterReplacement |
| RolloverReuseNewBundle | CurrentBundleDurable |
| RolloverChooseOld | RecoveryLatest |
| RolloverAcceptStaged | RecoveryLatest |
| RolloverRequireRetiredPredecessor | RecoverySucceeds |
| RolloverFallbackMissingNewest | NewestCommittedSealSelected |
| RolloverIgnoreMissingNewest | MalformedNewestRejected |
| RolloverFallbackIncompleteNewest | NewestCommittedSealSelected |
| RolloverIgnoreIncompleteNewest | MalformedNewestRejected |
| RolloverFallbackWrongGenerationNewest | NewestCommittedSealSelected |
| RolloverIgnoreWrongGenerationNewest | MalformedNewestRejected |
| RolloverFallbackCorruptNewest | NewestCommittedSealSelected |
| RolloverIgnoreCorruptNewest | MalformedNewestRejected |

### Reachability witnesses

| Configuration | Expected outcome |
| --- | --- |
| BootstrapWitnessClosureTransfer | NoTransferredClosureWitness |
| BootstrapWitnessMixedCarriers | NoMixedCarriersWitness |
| BootstrapWitnessLostAck | NoLostAckWitness |
| RolloverWitnessIndependentBundle | NoIndependentBundleWitness |
| RolloverWitnessLostAckCommitted | NoLostAckCommittedWitness |
| RolloverWitnessLostAckAbsent | NoLostAckAbsentWitness |
| RolloverWitnessRejectMissingNewest | NoBadNewestRejectionWitness |
| RolloverWitnessRejectIncompleteNewest | NoBadNewestRejectionWitness |
| RolloverWitnessRejectWrongGenerationNewest | NoBadNewestRejectionWitness |
| RolloverWitnessRejectCorruptNewest | NoBadNewestRejectionWitness |

Witnesses negate desired reachable states; they are distinct from unsafe fault controls.
All files are under this subtree: two models, 79 named configs, manifest,
runner and this README. No root-driver, runtime, Cargo, staging or commit work.
