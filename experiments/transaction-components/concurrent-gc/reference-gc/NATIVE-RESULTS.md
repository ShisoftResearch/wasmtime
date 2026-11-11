# Native qualification

Twelve feature profiles completed with **1,075 passing test executions**, zero
failures. Counts include repeats across profiles; they are not distinct tests
or a claim that the entire Wasmtime suite ran. Per-profile commands, Rust source
hashes, machine/filesystem metadata and exact logs are in native-results.json
and native-logs/. All source snapshots matched throughout the serialized matrix.
The full-graph algorithm test exhaustively compares 1,052,741 graph/root cases.

All-three table/offset profiles ran with and without MVCC; Reference-only ran
those four combinations. Moving-offset builds with and without MVCC verify that
Reference remains nonmoving. Retained-only and parallel-only builds verify the
preexisting incremental collectors without Reference compiled. Shared admission,
recovery, lifetimes, control, relocation and pressure regressions run in applicable
incremental builds; Reference-only fixtures use its synchronous capability.

Three production library checks passed: all collectors plus moving/MVCC,
Reference-only offsets/MVCC, and a build without transactions. Commands and log
hashes are in production-checks.json. Scoped Rust formatting and git diff --check
passed. The root CLI manifest forwards transaction-gc-reference after the matrix;
this adds feature plumbing only. The final library Rust sources are unchanged
from native-results.json. Root Cargo.toml therefore has a later hash; the frozen
matrix manifest hash describes the exact tested input, not the final CLI alias.

## Integration history

Failed integration runs are retained in native-logs/integration-history/:

- Initial test compilation found an exhaustive selector match missing Reference;
  the match was completed.
- The initial I/O fixture targeted fence_all, but actual GC writes use fence_data.
  The corrected child-process failure targets Write1Before, Write8After and
  FenceData1After. Strict injected-error assertions remain, and children exit
  before teardown; parents reopen and check graph values/aliases.
- A negative selector fixture assumed a completed cycle always retained PGC
  metadata. Common cleanup can safely supersede that proof with C-only control.
  The corrected fixture acknowledges a real partial Reference import first,
  verifies a present PGC context, then changes selection/tag. It rejects the
  mismatch; there is no new metadata retention or deliberate pause.
- The subsequent v4 run passed all 24 selected tests with two ignored measurement
  helpers. The final broader matrix above supersedes those small smoke runs.

Exact collector marker binding required a design iteration. The original
boolean could conflate Retained and Reference partial marks. A separate 17-case
selection model ran before the writer change, and current context byte254 is
Retained0/Parallel1/Reference2. This supplements the original 22-case protocol
model, for 39 expected outcomes total. Intentional negative/witness outcomes are
not production failures. Reviewed source and proof limitations are documented in
NATIVE-REVIEW.md and selection/.

No timing claim follows from these debug checks. The minimal Reference tracer
shares source validation, durable mark import, storage maintenance and recovery
with the other collectors. It removes tracing optimizations, not safety checks.
