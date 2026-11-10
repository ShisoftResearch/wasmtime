# Logging and addressing component models

These are four finite TLA+ feasibility experiments, not implementations, performance
results or a refinement proof of Wasmtime. They complement the executable Rust
probes in the sibling directories. No runtime or durable format changes.

Run with Python, Java and a local TLC jar:

```sh
python3 experiments/transaction-components/models/check.py \
  --jar /path/to/tla2tools.jar --output-dir /tmp/component-tlc-run
```

The output directory must be fresh. The runner freezes models, configurations,
manifest, runner and jar, hashes inputs and logs, and requires exact outcomes.
Parser errors, incomplete states and timeouts cannot satisfy a fault control.
Expected counterexamples use TLC's actual invariant-violation return code and
must contain the required ordered events. `CHECK_DEADLOCK FALSE` permits terminal
states; no progress or fairness theorem is claimed.

## LoggingProtocol

One immutable initial object version, two later version opportunities, arbitrary
abort/retry transitions and at most one crash. There is one writer and one fixed
retained E version. The model separates body persistence, accepted decision,
current RAM installation/acknowledgment and cold recovery. Whole-object records
are self-contained; deltas depend on predecessor bodies. Reclaim uses dependency
sets, never a safety assertion. Prepared bodies are not accepted publications.
An accepted but unacknowledged decision survives a crash.

The model assumes indivisible durable records and decisions, immutable payloads,
correct version/dependency metadata, and a valid initial baseline. It does not
model checksums, tears, physical proof/layout retention, multiple streams, CC,
allocation, an actual graph trace, or restart after losing one of its assumed
atomic records. Required predecessor sets deliberately remain protected; this
is a proposed storage obligation, not evidence that current GC handles deltas.
The Rust probe separately explores persistence subsets before fences.

| Case | Expected outcome |
| --- | --- |
| WholeSafe | Accepted versions decode, E survives, idle reads match accepted state. |
| DeltaSafe | Same properties with transitive predecessor dependencies. |
| EarlyDecision | Publishing before body persistence violates `AcceptedDecodable`. |
| DropDeltaBase | Removing an intermediate base violates `AcceptedDecodable`, even though E itself remains. |
| OverwriteE | Overwriting the retained predecessor violates `RetainedEAvailable`. |
| RestartedDeltaWriter | Negated witness reaches crash, recovery and a later accepted writer. |

## AddressPublication

One logical object, two possible application versions, one relocation and one
possible crash. A registered alias contains the logical ID. Physical A/B records
hold versions 0/1; C is a copy. A newer application version may commit between
copy preparation and relocation publication. Installing a copy compares its
expected version; a stale copy is discarded. Recovery selects accepted evidence,
not the mere presence of copied bytes.

The copy and its certificate are atomic abstract durable facts. The model assumes
valid same-object source records, one maintenance operation and valid caller
exclusion. It omits exact source generations/incarnations, physical reuse,
retained E dependency closure, multi-object roots and allocation. It does not
grant permission to remove an E-protected source: `RetireSource` abstracts only
the mapping/publication part of the full retirement checks. Actual GC must also
discharge all retained-source obligations. The Rust probe covers address reuse
and source-tuple mismatches in a separate simplified model.

| Case | Expected outcome |
| --- | --- |
| AddressSafe | Current mapping is present, current and authorized; logical alias remains usable. |
| StaleCopy | Installing an old copy after a newer commit violates `MappingCurrent`. |
| EarlyFree | Removing the source before replacement publication violates `MappingAvailable`. |
| RawAlias | A raw-location alias breaks after relocation/source removal; this control has no writer. |
| UnpublishedCopy | Recovery accepting a tentative copy violates `MappingAuthorized`. |
| RecoveredRelocation | Negated witness reaches accepted relocation, crash and reconstruction of that copy. |

## NameReuse

The naming component compares monotonic non-reused indices with one reusable
slot qualified by its allocation generation. Both preserve logical names across
a physical move. Two generation values are supported; normal generation-based
allocation refuses further reuse instead of wrapping. The monotonic scheme
issues fresh indices. Retired names are ghost history checked by the invariant,
not a set consulted by the allocation action. A stale name is not a registered
root and must not regain validity for a later object lifetime.

| Case | Expected outcome |
| --- | --- |
| MonotonicNames | Fresh names remain distinct from all retired names. |
| GenerationNames | Qualified slot reuse remains distinct; exhaustion blocks allocation. |
| ReusedIndex | Reusing an unqualified index violates `FreshName`. |
| WrappedGeneration | Wrapping a generation violates `FreshName`. |
| QualifiedSlotReuse | Negated witness reaches successful reuse with a different qualified name. |

This model assumes a valid allocator state and abstracts serialization, namespace
binding, durable generation authority, crashes, root lifetime and storage reuse.
It cannot justify recovering generation counters from incomplete storage or
reclaiming a live referenced object. The executable naming probe separately
tests codec and API behavior, also without a durability implementation.

The first three models contain five complete safety searches, nine fault controls
and three reachability witnesses. Their original seventeen-case gate was saved
at commit `d60fc6b9c4`.
No total-memory bound, throughput claim or arbitrary combination qualification
follows from these models.

## SwitchablePolicies

This fourth model has two objects, one transaction and at most one crash. It
compares Zero (authoritative COW without additional value logging), Redo
(after-images before decision, home installation after), and Undo (before-images
before home mutation, durable new home before decision). Table-On/Off can switch
at quiescent boundaries. A rebuilt enabled index must name the accepted version;
Off has an empty index. This representation checks index validity, not asymptotic
RAM consumption or actual scan implementation.

Six configurations check all logging modes and initial table choices. Each also
explores further On/Off switching. Their graph overlap is intentional: a table
mode does not change the transaction's durable outcome. Seven fault controls
remove required value ordering, undo protection, redo replay, retained E, or index
refresh. Two negated witnesses require actual Repair transitions before recovery
finishes, establishing redo installation and undo rollback are reachable.

The model assumes atomic durable bodies/images/decisions and a pre-existing
immutable E copy. It omits byte tears, physical source proofs, repeated crashes,
multiple writers, GC reclamation and variable layouts. It permits stuttering and
makes no liveness claim. Actual file-backed process tests cover more histories
and repeated recovery, also without proving hardware persistence semantics.

The combined manifest now has **32 expected outcomes**: 11 complete safety-search
configurations, 16 injected fault controls and five reachability witnesses.
Counterexamples from deliberate faults/witnesses are distinguished from real
parser, timeout or invariant failures.
