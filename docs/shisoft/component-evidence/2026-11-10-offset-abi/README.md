# Native offset ABI qualification

This evidence covers the integrated native Wasmtime offset ABI and its qualified
file-backed profile. It includes actual compiler stack maps, composite root
publication, native-file cyclic object/array updates and recovery, MVCC snapshot
identity, extern root lifetimes, and exclusive nonmoving persistent GC. See the
[implementation and proposal comparison](../../2026-11-10-offset-addressing-integration.md)
for component boundaries and unsupported combinations.

## Final source verification

`report.json` records the final commands, exit statuses, test counts, log hashes,
and unchanged-input checks. `source-commit.json` verifies all 2,674 recorded
qualification inputs and 30 model inputs against implementation commit
`4ee24411465ce83e9308c7203cb468126779b919`. `inputs.json` hashes the Rust, Cargo and Python inputs
from the checkout, including new files. Each final row checks those same inputs
before proceeding. `verify.py` reproduces these checks with a fresh output folder:

```sh
python3 docs/shisoft/component-evidence/2026-11-10-offset-abi/verify.py \
  --target-dir /tmp/wasmtime-offset-target \
  --output-dir /tmp/wasmtime-offset-results
```

The runner executes both **full stable-ID library suites** (default and MVCC).
It executes an explicitly enumerated **supported offset subset**, with and without
MVCC and with `call-hook`, plus both native-file integration profiles and compiler
stack-map tests. The checked subset includes callback reentry/await/result hooks,
root-plan validation and LP ordering, real nested Wasm frames, scalar exclusion,
physical slots, native copying/DRC extern collection, direct readers, append and
graph publication, exclusive GC/crash cuts, component selection and ABI rejection.
Native-file integration tests both the cyclic graph and malformed root recovery.
It additionally checks real local and operand aliases through a file-backed
commit, with an i64 containing identical old pointer bits excluded from rewriting.

**This is not a green full offset suite.** The runner's filters are visible in
`verify.py`; it neither suppresses tests nor declares excluded fixtures passing.
It does not qualify all CC, logging, storage and addressing combinations or a
Kotlin/second-engine end-to-end pipeline. Ignored tests retain their normal status.
Logs are gzip-compressed; recorded hashes refer to uncompressed bytes.

## Historical failures

`historical/offset-full-original.log.gz` preserves the earlier complete offset
run: **1,860 passed, 281 failed, 18 ignored**. Its original test binary hash is
retained in `historical/offset-failure-ledger.json`. The ledger classifies every
failure and records later focused results separately. Its 268 policy/fixture
cases, 12 historical semantic failures and one unconfirmed mapping failure are
triage categories, not 281 waived tests. Fixes and explicit capability rejections
do not erase that original result or establish a later full-suite result.

Some older fixtures assume the discarded 32-bit ABI, 8-byte roots, moving GCRL2
records, unbound mock publishers, multiple attached Stores or unsupported backends.
Migration/qualification of those fixtures remains work. Genuine regressions found
in that run received fixes or explicit unsupported-carrier admission before the
final supported-profile checks.

The `pre-schedule-fix-*` artifacts retain the first final-verification attempt:
both stable-ID full suites passed, but the offset subset had 97 passed and one
failure because automatic-GC defaults still requested interleaving. The default
now follows the selected collector capability. The existing file-store reopen
and collection test exercises the corrected setup; final verification was rerun
from a new frozen input set. The `before-native-frame-extension-*` artifacts
retain a later all-tests-passing intermediate run that correctly stopped at its
input-freeze check when that one integration fixture was expanded; its exact
input difference is recorded in `historical/native-frame-extension.json`.

The `before-environ-test-fixture-fix-*` artifacts retain the subsequent run:
all six runtime profiles passed, then standalone environ unit compilation found
an old test using six removed `VMOffsets` accessors. That fixture now uses the
current `tables().at`, `memories().at` and `globals().at` API. No runtime layout
changed. `wrong-cranelift-package.log.gz` preserves an invocation corrected to
the actual workspace package name, `wasmtime-internal-cranelift`; it was not a
compiler test result. Final verification includes both corrections.

## Models and crash qualification

`models/direct-relocation/` retains all 21 expected TLC outcomes for the existing
finite stopped-relocation model: three safety exhaustions, 13 deliberate unsafe
counterexamples and five witnesses; the main safe case has 5,084 distinct states.

`models/nonmoving-checkpoint/` retains five exact expected outcomes for the GCIP1
main-seal authority model: one safety exhaustion (56 distinct states) and four
unsafe counterexamples. It models two successful seals and two crashes. Input
hashes and commands are in each model's `report.json`.

The native GC tests exercise three consecutive checkpoints, exact in-place
source reuse, cyclic field-byte preservation, dead-chunk reclamation, ordinary
LP retirement, and corruption rejection. Four child-process crash cuts cover
before/after the first seal and before/after a reused seal. Each cold recovery
is followed by reads, a mutating Wasm transaction and another GC. Checkpoints
remain in the combined main log; an unsealed GCIP1 witness grants no retirement
authority. Orphan pre-seal control records are authenticated before a recovered
append is admitted.

These are finite protocol checks and filesystem/process crash tests. They do not
prove the Rust implementation, all interleavings, power-cut/sector atomicity,
device persistence or DAX hardware behavior. The checked offset GC is nonmoving
and exclusive; stable-ID moving/interleaved GC remains its separate policy.

## Review improvements

Astra reviewed the implementation against the local thesis proposal, and a
separate focused review checked host/stack root safety. The review led to:

- Receipt-derived destinations for deferred MVCC table-growth slots, before
  mapping installation; a compiled regression checks repeated updates.
- Explicit exclusive offset-GC capability/configuration validation, with a
  no-write refusal test, instead of claiming interleaved COW retention qualified.
- Physical root generation/address/identity validation before recovery rebinding.
- Raw host-buffer tokens across safe reentry/await, relocation deferral during
  unchecked slice borrows, and result registration through the return hook.
- Store-owned extern bindings, semantic MVCC extern snapshots and exact native
  extern table root disclosure, without altering native collector algorithms.

Follow-up reviews found no remaining concrete blocker within those bounded
scopes. That is not a general soundness proof or qualification of unsupported
carriers. Native exception payload TRefs and store-free converted-extern object
fields reject before unsupported publication. Durable extern bindings last until
Store drop; unregister remains future work.

## Scope and preservation

Physical payload reads do not use a live scan or ObjectTable address resolver.
ObjectTable identity, CC, layout and inventory metadata still exists. Full-graph
COW is intentionally conservative and currently requires one region and one
attached Store; it is not a memory-overhead or performance result. The independent
Zero/Redo/Undo logging package remains separate from production runtime selection.

`checkout-preservation.json` records the main checkout's unchanged pending diff,
unchanged lockfile and dependency provenance. `artifact-hashes.json` hashes the
archived evidence. All implementation commits are local on
`explore/logging-addressing-2026-11-09`; no merge, push or upstream review occurred.
