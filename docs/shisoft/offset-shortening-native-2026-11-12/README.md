# Offset shortening qualification

Final frozen source: `462f8af2e9c268e5bf9f61db43cd100d826c2f6f`.
All eight profiles passed: **10,112 tests, zero failures, 98 existing ignores**.
Every profile verified unchanged hashes of 6,772 guarded source files.

| Profile | Passed | Ignored |
|---|---:|---:|
| Offset, MVCC, moving support: library | 2,715 | 25 |
| Offset, single version, moving support: library | 2,547 | 24 |
| Object table, MVCC: library | 2,476 | 25 |
| Object table, single version: library | 2,332 | 24 |
| Native nonmoving, single version | 10 | 0 |
| Native nonmoving, MVCC | 12 | 0 |
| Native moving, single version | 9 | 0 |
| Native moving, MVCC | 11 | 0 |

Exact commands, counts, source bindings and compressed-log hashes are in
[qualification.json](qualification.json). The complete guarded-file inventory
is [source-sha256.json.gz](source-sha256.json.gz). Raw logs are the adjacent
per-profile `.log.gz` files. Reproduce with
`experiments/transaction-components/offset-chain-comparison/qualify.py`;
`--case` can select native or library profiles independently. That harness
was removed in `53f32eb870` (2026-11-24); it is at commit `0a68873009`.

## What was checked

Native mapped-cell tests observe an actual A→B→C chain becoming A→C. A repeated
walk resolves two records instead of three, while the immutable predecessor
still selects B for an older snapshot. A 96-version walk retains at most three
walk leases. Other tests cover aborted members, forged first/backward links,
same-ID E anchors, capture exclusion, four-byte-aligned cells, competing
conditional writes, independent mappings, ownership errors and zero forced
flushes/fences for hint replacement.

The 28 registry tests check complete topology reconstruction, stale observed
tails, late batch failure without partial registration, pending/aborted rank
issuance, checkpoint prefix/suffix gaps, shared outcomes, stale revisions,
normalized replacement, epoch invalidation and checked counter exhaustion.

The native Wasm target verifies aliases, arrays and cycles through updates,
aborts, completed collection and repeated file reopening. A reader remains in
its transaction while another Store commits 64 struct/array updates. It must
retain its original pair; a new transaction must see the final pair. Existing
library scenarios also exercise crash/recovery, retained E, source retirement
and moving normalization. The original Wasmtime GC implementations are untouched.

These profiles cover the listed addressing, visibility and collector features;
they are not a new full matrix of every CC, logging and storage combination.
This is local native/file-backed qualification, not hardware power-loss or
Optane qualification. The separate frozen Optane campaign is unchanged.

## Model gate and development ledger

The implementation followed model commit `4997b00b99`: 15 exhaustive bounded
safety cases, 21 required mutant counterexamples and 28 reachability witnesses.
Astra reviewed that gate before runtime edits. Parent independently reran 19
critical checks, with matching results and state counts. The separate finite
models do not constitute an unbounded composition or Rust memory-model proof.

The [development archive](development-evidence.tar.gz) retains diagnostic logs,
earlier failed qualification attempts and the independent model rerun. Its
[index](development-evidence-index.json) binds every archived byte and records
the 19 rerun results. Earlier failures are excluded from the final pass count:

1. Raw-publication GC fixtures hydrated object winners without authenticating
   their physical chains. They now bootstrap proofs and cells from the genuine
   recovery planner under exclusive admission. Production checks stayed strict.
2. Fixture bootstrap needed a temporary sole Store attachment before State took
   ownership, plus an attachment on cold reopening.
3. Removing the outcome-only helper exposed one remaining recovery test caller;
   it now constructs typed complete topology, including the missing type import.
4. The nonmoving production build exposed an unguarded moving-only accessor.
   Normalized dispatch is now gated by the moving feature.
5. The 64-commit snapshot fixture exhausted its original 64 chunks. It now has
   512 chunks, with unchanged snapshot assertions, matching the comparison's
   256 MiB capacity.

Source review additionally caught acceptance of E-only anchors as live reads.
Live selection now requires a current ordinal; retained E reads use their exact
retained-view path. Shortcut writes remain disposable navigation hints: they
can dirty mapped pages, but require no durable log entry or explicit flush and
are never trusted during recovery. Shortening grants no reclamation authority.
