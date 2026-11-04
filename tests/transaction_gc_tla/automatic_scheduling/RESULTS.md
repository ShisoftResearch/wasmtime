# Automatic scheduling: checked results

All 39 expected outcomes matched: 23 invariant, 12 pass, 4 temporal.

Run: `/home/shisoft/.cache/wasmtime-gc-tlc/automatic-scheduling-hold-final-2026-11-04`

Frozen inputs: 47; TLC jar SHA-256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.

These are bounded component checks, not a Rust refinement or performance proof.

| Positive check | Distinct states |
| --- | ---: |
| BoundarySafe | 1146 |
| BoundaryProgress | 1146 |
| PeriodicAdequate | 31 |
| GatedAdequate | 31 |
| GatedPins | 292 |
| SafeExhaustion | 13 |
| OngoingCallsProgress | 29 |
| HoldSteady | 12 |
| HoldResourceProgress | 34 |
| HoldFreeProgress | 34 |
| HoldManualProgress | 36 |
| HoldCrashProgress | 22 |

Exact terminal-witness costs (toy blocks and transitions):

| Policy / offered work | Committed | Refused | Samples | Starts | Checkpoint writes | Requested blocks | Completed cycles | Peak blocks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| CostPeriodic | 3 | 0 | 0 | 1 | 1 | 2 | 0 | 8 |
| CostAdvisory | 2 | 1 | 5 | 1 | 3 | 5 | 0 | 8 |
| CostGated | 1 | 2 | 8 | 1 | 4 | 7 | 1 | 8 |
| CostReadsPeriodic | 3 | 0 | 0 | 1 | 4 | 7 | 1 | 7 |
| CostReadsSampled | 3 | 0 | 9 | 1 | 4 | 7 | 1 | 7 |

Periodic/advisory unit-demand witnesses exhaust checkpoint headroom. Gating
finishes the finite cycle but refuses offers and, at the configured watermark,
can still finish below the desired free-space level. Optional scans add cost
on the zero-allocation read trace without removing the periodic cycle.

Large calls, sampling gaps, fragmented free space, retained previous checkpoints,
and pinned sources are explicit counterexamples to universal headroom/progress.
Ongoing arrivals finish with mandatory rooted post-call work; skipping it starves.
Completion requires returning guests, further host opportunities, eventual pin
release and sufficient actual allocatable space. Exhaustion instead yields
observable refusal while preserving committed application results and sources.

Pressure hold prevents repeat cycles on unchanged geometry. Attempt-based probes
observe abstract external changes; explicit request/reconfiguration clears hold
for retry. Crash loses hold and forces a fresh probe. Watermark recovery permits
admission; changed geometry alone permits retry and supplies no space guarantee.

Raw compressed logs, exact configs/input hashes, commands and outcomes are in
the adjacent evidence bundle. README.md describes abstraction limits.
