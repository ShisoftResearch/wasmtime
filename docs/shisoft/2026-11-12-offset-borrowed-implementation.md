# Borrowed offset reads: implementation and experiment ledger

Baseline: `f9eb82b768`. This step keeps physical offset addressing and the
existing GC interfaces. It adds neither a handle directory nor an object-payload
cache. Original Wasmtime GC algorithms are unchanged.

## Model gate before runtime changes

Astra checked 107 expected outcomes: 25 exhaustive safe explorations, 48 negative
controls and 34 reachability witnesses. The initial borrowed/admission/mapping/CC
batch contains 57 cases; atomic publication/access/recovery adds 50. Inputs,
commands, logs and hash-bound receipts are committed in `1bc617077f`.
See [the model record](2026-11-12-offset-borrowed-model.md) and
[gate receipt](../../../tests/transaction_gc_tla/offset_borrowed_view/evidence/gate-report.json).
These component models do not prove the complete runtime, Rust/OS weak-memory
semantics, all CC policies, physical durability traffic or performance parity.

The transferred Alaska idea is to amortize reference translation and lifetime
protection over an execution interval. Its handle table is not adopted in offset
mode. [Alaska, sections 4.1–4.2](https://users.cs.northwestern.edu/~simonec/files/Research/papers/MODERN_AR_2024.pdf).

## Warm reads

Cold selection mints a private borrowed view only for a certified committed
body. Its immutable facts bind the original physical anchor, selected body,
transaction, snapshot, workspace, source, actual User guard allocation and
segment nonce. A separately owned native mapping generation survives ordinary
writer growth and fixed-window remapping. Cold acquisition verifies the mapping
pin's backing identity and exact physical extent.

A warm scalar/length access borrows that view and the actual guard. It checks
permission, context, object bounds and proofs for every touched block, then
decodes directly from the exact immutable payload subrange. It performs no
session/record construction, fact export, source lease acquisition, mapped-copy
backend call, per-field Arc clone/drop or cache lock. Primitive loads do not
become atomic merely because forwarding links are atomic. Result ABI encoding
still writes the returned value into Store scratch; both addressing modes now
reuse that buffer and avoid the unnecessary active-getter runtime Arc clone.

The cache is exclusively borrowed using `Mutex::get_mut`; its mutex remains for
boundary helpers and Store Sync requirements. Only cache storage is detached.
Authoritative transaction/workspace/mode counters stay with State. Restoration
requires an unchanged nonzero restore revision, advanced by every invalidation.
Overflow disables cached grants permanently. Error/unwind cannot restore facts
or poison a cache mutex held through decoding.

MVCC may reuse an eligible selection for the same fixed snapshot and workspace.
Single-version reads use conservative pre/post atomic authority witnesses;
changed/odd/zero stamps require full policy validation. Cold certification checks
the same semantic version and read authority under one authority guard, returning
its future even epoch. Pending terminal decisions cannot mint a witness. The
global stamp can cause cold retries for unrelated authority activity; it is not
a claim of minimal contention cost.

Missing proofs, unsupported mapping backends, pending records, bulk requests and
bounded-chain exhaustion retain strict cold handling. Reference-valued reads
still admit their targets. Host, suspension, abort, workspace and poll boundaries
invalidate capabilities. No GC service is added at existing no-reference polls.

## Atomic links and GC/recovery

TXCHAIN2 has 64 immutable auxiliary bytes and 16 reserved bytes. The eight-byte
cell is aligned within the reserved area even when the object is four-aligned.
Old magic/framing is rejected. Offset native artifacts use tag 9; unchanged
table and plain layouts retain tags 7 and 8.

Forward loads use Acquire; append and shortening use expected-value CAS with
AcqRel success/Acquire failure. Canonical registration remains under the existing
publication gate. Unexpected post-registration installation failure quarantines
live access. No rank rollback or lock-free multi-object commit is introduced.

Atomic cells use the actual pinned writable mapping, not the read-only payload
alias. Atomic accessors share backing exclusion; broad non-atomic scans/copies
take exclusive exclusion across independently opened aliases. All cell APIs
reject misalignment. Payload callbacks expose no mutable headers/cells and
perform no nested resolution. GC copies initialize the entire reserved area to
zero. Moving reservations, normalization, retained descriptors, cleanup and
recovery account for the complete allocation. Recovery ignores saved forwarding
bytes and rebuilds cells before admission. CAS does not replace durable commit
ordering or create an atomic snapshot of an entire chain.

## Integration findings

1. Initial native smoke: 10 selected tests passed. Subsequent tests add malformed
   pin, array, clear-only invalidation and exhaustion coverage.
2. Astra found that clear-only invalidation could restore a detached cache.
   The non-reusable restore revision fixes this under the checked contract.
3. Qualification v1 hung: root-target validation nested another mapped read
   inside an exclusive byte callback. A focused gdb-launched regression located
   the recursive lock. Recovery now decodes owned root targets before resolving
   them; the focused test finishes in 0.01 seconds. The aborted run is retained.
4. A callback audit found five further GC-record metadata checks inside payload
   borrows. A shared helper now validates metadata between the header and payload
   borrows, without duplicate prefix reads or broad payload copies.
5. Qualification v2 completed with 2,699 passes, 76 failures and 25 ignored
   subprocess entries. Most failures cascaded from missed eight-byte suffix
   assumptions in moving reservations, normalization, GC copy and retirement.
   Every identified allocation adapter and fixture now uses the TXCHAIN2 extent.
6. The native WasmGC historical-table regression caught eager offset decoding in
   the identity cache helper. Non-offset inputs are cache misses again, leaving
   actual classification/promotion and downstream validation intact.

7. Qualification v3 passed the offset/MVCC library suite; Astra then found an
   unguarded offset-format constant in the common table GC-copy build. It was
   corrected, and v3 was interrupted before completing a frozen matrix.
8. The complete v4 matrix passed 10,279 invocations with zero failures and 98
   existing ignored entries. Supplemental checks passed 30 tests under the six
   nondefault CC policies. The first supplemental command incorrectly enabled
   both default and selected policies; the compiler rejected that configuration.
   The corrected command explicitly retains other defaults and selects one CC.
9. The first 324-process campaign passed all oracles. Warm scalar paired median
   ratios were 0.189–0.207 versus prior offsets and 0.421–0.676 versus tables.
   Mixed alias loops remained slower than tables. Source `3a171dc835`, all data
   and the [stage-one report](offset-borrowed-stage1-performance-2026-11-12/REPORT.md)
   remain retained; the later iteration does not overwrite them.
10. Examination identified repeated target-header authentication in the warm
    reference projection. After parent decoding and CC checks finish, the final
    path borrows a target's exact cached identity facts under the actual guard
    and nonce, compares the embedded ID, and preserves the original raw ABI.
    It grants neither target permission nor target version selection. Misses
    and staged targets keep cold handling, and cache insertion follows record
    and byte-borrow destruction. Null/i31 projection needs no storage scope.
    Astra approved this reuse under the existing model contracts before the
    change; no new memory or publication protocol was introduced.

## Final qualification and comparison

Runtime source: `837ac02d80de4ff1e7fb5c65b161cb8d9cc10c7e`. The complete v5
matrix passed **10,283 test invocations across nine profiles**, with zero
failures and 98 existing ignored subprocess entries. Repeated supplemental CC
checks passed **30/30**. The six final binaries use identical harness, compiler,
sysroot and parser identities. **324/324 final benchmark processes** passed
graph, alias, checksum, collection and reopening checks. Earlier failed and
interrupted attempts are preserved separately and do not count as passing gates.

Warm scalar paired median durations are **79.6–81.4% lower than previous
offsets** and **32.9–58.0% lower than object tables** across the 18 cohort groups.
The measured loop includes checksum/control work and amortized boundaries and
polls; this is not raw load latency. Mixed reference-heavy loops and first use
still have costs above tables. No blanket update, recovery or PMEM performance
claim is made. See the [final summary](offset-borrowed-performance-2026-11-12/SUMMARY.md)
for scope, representative values and links to the full tables and evidence.
