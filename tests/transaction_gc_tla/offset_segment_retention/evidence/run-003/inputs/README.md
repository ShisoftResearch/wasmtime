# Direct-offset segment retention and root reuse: bounded gate

Models the **implemented** protocol changed by `04a7acaabd`, not the proposed
segment-owned redesign in [`../offset_direct_barrier`](../offset_direct_barrier):

1. `transaction_mutator_poll` may keep the admitted segment and its receiver
   frames after revalidating collective admission in place
   (`retain_direct_mutator_segment_at_poll`); otherwise the unchanged
   release-then-resume handoff runs.
2. `cached_direct_reference_for_record` serves an MVCC root's physical word from
   a live segment's frame at the object's current record offset, and
   `cached_direct_identity_shared` maps a raw word to identity, instead of a
   fresh admission, source lease and frame parse.

## What is modelled

Three record slots (fresh / current / old) with nonwrapping block generations,
two objects, one mutator segment, an MVCC writer that publishes a new version
into a fresh slot, and GC. Generation change is the only form of reuse, and it
mirrors `region_runtime.rs`: GC begin needs zero user permits; a retirement
intent needs GC active, durable GC pending, no retained-graph phase and zero
permits (`lock_source_maintenance`); an intent is retired (generation+1) or left
quarantined. Admission is the published fast flag: open iff no GC is active and
either no durable GC is pending or the retained graph is in its open trace.
Warm reads check admission and then load in a separate step, so admission can
close in between. Segment begin and poll retention refuse outstanding intents.

Safety invariants: `SegmentExcludesGC`, `NoFactsWithoutSegment`, `ReadMemorySafe`
(a load uses the slot's current generation), `ReadIdentityCorrect`,
`RootMatchesSlowPath` (a root hit returns exactly the word the leased path
would compute at that moment), `AccessOnlyWhileAdmitted` and
`PollKeepsOnlyAdmitted`.

| Case | Expected |
|---|---|
| `safe_retain` | exhausts (new protocol) |
| `safe_handoff_baseline` | exhausts (old always-release poll) |
| `safe_root_identity_redundant` | exhausts with the root identity comparison removed |
| `bad_release_before_clear` | `ReadMemorySafe` |
| `bad_gc_ignores_permit` | `ReadMemorySafe` |
| `bad_root_match_object_only` | `RootMatchesSlowPath` |
| `bad_retain_unchecked` | `PollKeepsOnlyAdmitted` |
| `bad_no_read_check` | `AccessOnlyWhileAdmitted` |
| 5 witnesses | warm read after a retained poll; correct read after reuse; root hit after the writer moved the object; closed-admission poll fallback followed by reuse; root miss path |

Witnesses keep every safety invariant and append one deliberately false
reachability invariant. Negative controls check only their named invariant.

## Result

[`evidence/run-001/checks.json`](evidence/run-001/checks.json): **13/13 expected
outcomes** (3 safe / 5 negative / 5 witness) on the Optane host. Safe cases
exhausted 218,310 distinct states in total with zero queued. OpenJDK 25.0.5.0.3,
TLC jar SHA-256 `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`
(the jar used by the barrier gate). Inputs, configs and raw logs are retained.

The root identity comparison is redundant under this model: within one live
segment a slot cannot change owner, because reuse needs zero permits. It stays
in the runtime as defence in depth.

## Reproduce

```sh
JAVA=/path/to/java TLA_JAR=/path/to/tla2tools.jar python3 -B check.py
```

Each run writes a fresh `evidence/run-NNN/`. Explicit case names run a subset.

## Limits

No liveness or fairness claim. Retaining the permit across polls means a GC on
another Store fails to begin (it never waits) for the whole segment instead of
possibly winning the old release-to-resume window, which previously made the
mutator's resume fail and trap. No weak-memory, crash or Rust aliasing model:
the fast flag's close/publish ordering is imported from the existing authority
protocol, and caches are volatile (a crash discards them). Moving relocation,
multi-Store attachment and the full retained-graph tracer are abstracted to the
admission conditions above. This is bounded design evidence, not a refinement
proof of the Rust implementation.
