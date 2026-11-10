# Offset addressing integration status

The exploration now has a working file-backed collector harness that can compile
with stable object names or direct persistent offsets. Its GC/addressing contract
keeps rewriting optional: object-table relocation changes mappings; offset
relocation rewrites fields and roots. Live scan lookup has been removed from the
logging policy package.

The [offset harness](../../experiments/transaction-components/offset-store/README.md)
and [TLA+ sidecar](../../experiments/transaction-components/direct-offsets/README.md)
validate this first stopped relocation protocol. They do not switch Wasmtime's
transactional reference representation. Wasmtime retains its production object
table, retained-graph collector and original native WasmGC implementations.

## Implemented and checked

The harness uses real extent files and a sequential main checkpoint journal.
Direct lookup decodes an extent/byte offset and reads that record. It retains no
per-object lookup map. GC closes the graph with a temporary relocation map,
rewrites all direct fields plus durable, E and registered RAM roots, publishes
one complete checkpoint, and then deletes obsolete extents. Recovery validates
and flushes its selected authority before reclaiming anything. It can discard an
incomplete or torn final append only after validating the preceding graph.

The table-only build excludes the offset rewriter module and exports no
`DirectReferenceRewriter`. Its policy does not implement that extension. Read-only
external references are sufficient for table relocation; offset relocation
requires writable external slots and rejects incompatible admission without
changing storage.

The [seven-profile qualification](../../experiments/transaction-components/offset-store/evidence/report.json)
passes, including 26 comparison tests and deliberate compile errors. Tests include abrupt process exits during collection and repeated
recovery, cycles, aliases, E roots, volatile roots, many extent files and interrupted
checkpoint writes. TLC matches 21 expected outcomes: three safety exhaustions,
13 unsafe counterexamples and five reachability witnesses. The safe case explores
5,084 distinct states. These are finite models and filesystem/process tests,
not power-cut hardware experiments or a proof of Wasmtime.

## Required before production offset references

1. Define a compile-selected transactional reference representation. Today's
   ObjectId/handle ABI and its permission/lifetime mechanisms cannot silently
   become physical offsets. Preserve identity separately from the address that
   relocation changes, with explicit null, type and bounds handling.
2. Generalize the collector's graph access boundary to use the selected addressing
   and layout policy. Keep read-only tracing common and associate the relocation
   strategy; only direct addressing receives the writable-reference capability.
   The existing ObjectTable adapter remains a real implementation of stable-name
   relocation, without dummy rewrite functions.
3. Supply actual Wasm safepoint and root adapters: identify live locals, operand
   slots and registers, as well as host handles and transaction workspaces. The
   harness's registered host cells are test adapters, not compiler stack maps.
   Moving is forbidden with incomplete root disclosure; unknown roots also
   prevent reclaiming their possibly reachable storage.
4. Connect offset fixups to real tstruct/tarray layouts, persistent globals,
   transaction returns, suspended workspaces, permissioned references, E capture
   and recovery records. Audit every reference-bearing location. Scalar values
   must never be rewritten as pointers.
5. Bind relocation publication/recovery to Wasmtime's existing combined main log
   and retained-graph authority. Preserve interrupted-cycle progress and source
   protection, rather than substituting the harness's whole-graph restart.
6. Integrate the independently tested logging policies through the storage
   contract. The offset harness currently has one append-and-publish protocol;
   its existence does not make the logging package's Zero/Redo/Undo modes
   production Wasmtime options or test their complete cross-product with offsets.
7. Run end-to-end Wasm/Kotlin and recovery tests in both addressing builds, with
   and without MVCC. Add real frame/alias rewrites, scalar exclusion, stale-offset
   rejection and crash tests around the combined relocation publication.

The first direct-offset moving mode pauses transactions. Interleaved relocation
is a separate design requiring barriers or temporary forwarding authority; it
must not inherit the current stable-ID collector's capability flag. Storage
extent numbers do not wrap or reuse addresses in the harness. Any production
reuse scheme needs incarnation/ABA protection and new model checks.

## Runtime module work

The [runtime module report](2026-11-10-wasmtime-component-modules.md) covers the
actual Wasmtime refactor and policy fixes. Both full library suites pass
(2,059 and 2,198 tests), as do all 14 concurrency/visibility configurations.
This is separate from direct-offset prototype qualification.

## Local commits and evidence

- `058431a1e2`: actual Wasmtime visibility/admission modules and policy fixes;
  [runtime evidence](component-evidence/2026-11-10-runtime-modules/README.md).
- `432e0e2b52`: remove live scan lookup and update the logging qualification;
  [indexed policy evidence](../../experiments/transaction-components/policy-store/indexed-evidence/README.md).
- `938010b339`: direct-offset/table collector strategies, file-backed harness,
  root rewriting, crash recovery and finite models;
  [collector evidence](../../experiments/transaction-components/offset-store/evidence/README.md).

All work is in `explore/logging-addressing-2026-11-09`. The original `transaction`
checkout and its pending edits were preserved. No merge or push was performed.
