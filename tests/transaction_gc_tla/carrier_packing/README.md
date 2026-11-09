# Finite control-carrier packing checks

This model changes only the partition of existing ControlCarrier frames into
RecoveredGcRecord payloads. There is no new wrapper, schema, compatibility
reader, per-group authority, or native persistence ordering. A singleton uses
the same frame loop as every other group. Existing cut, lifecycle, semantic
proof validation, and retirement models remain authoritative for those topics.

## Representation and protocol

`Required` is a fixed sequence of 4--6 facts. A frame contains scope, batch,
ordinal, class, canonical key, value, and modeled encoded length. `Partition`
greedily concatenates up to `Pack` unchanged frames, with a 65,536-byte payload
target. A frame exceeding the target stays a singleton. The 70,000-byte fixture
is below the model's **finite example bound** of 131,072 bytes; that bound is
not an existing or proposed production limit. Production retains its existing
u32 framing and native checked-space/representability requirements.

Each group has one existing GC wrapper and LP. Its outer sequence is the first
frame ordinal. Reader checks require a nonempty payload, complete consumption,
the same scope and batch on every frame, contiguous ordinals and matching outer
sequence, and exact final total, class counts, unique typed canonical keys, and
digest. The final envelope total is the fact count, never the group count.
`Accepted` does not consult a new encoded group count. Digest comparison is over
the concatenated frame sequence, independent of grouping.

Every group and the final seal use the same nine protocol stages:

1. Write body, flush body, fence body.
2. Write LP, flush LP, fence LP.
3. Write visible count, flush visible count, fence visible count.

The next record starts only after acknowledgement of the current record. The
seal follows all groups. An interrupted unflushed body may persist any modeled
prefix, including inside a frame or between frames. LP and visible-count writes
can also persist before their fence. A crash discards volatile program position;
recovery exposes only actual visible, committed, whole groups. It chooses new
authority only after a durable seal and successful closure checks. The old
authority stays live until complete new authority permits reclamation.

Recovery retries the *same immutable current group*, from its beginning, at the
same reserved identity. It never acknowledges or advances by a partial frame.
Already durable identical bytes remain durable. Exact retry/idempotence and
exclusive reservation ownership are preconditions inherited from the existing
protocol, not new capabilities established here.

## What is checked

The eight nominal safety configurations cover groups 1/2 for four facts, groups
1/2/3 for six facts, and the five-fact singleton-oversize example, plus byte-only
packing (Pack=N) for six facts and for the five-fact oversize example.
Pack=1/2/3 are comparison cases; production has only the byte target, represented
by Pack=N in these finite fixtures. No global cost optimality is claimed. They allow up
to two crashes at any stage, including before acknowledgement and after seal
visibility. No fairness or unbounded liveness claim is made.

Invariants check whole-body durability before LP/acknowledgement, all-or-nothing
recovery exports, exact complete proofs for acknowledged or selected new
authority, preservation of facts across reclamation, group size bounds, seal
publication after all groups, and exact no-crash append/fence counts. Additional
reachability controls demonstrate actual completion and recovery selecting new
authority, avoiding a vacuous safety claim.

One positive configuration includes eleven valid or malformed frame fixtures
with all checks enabled. The deliberate negative controls change actual actions
or acceptance predicates and must fail these specific invariants:

| Deviation | Expected invariant |
| --- | --- |
| Acknowledge before the first body fence | `AcknowledgedWhole` |
| Skip a group and accept an unchecked seal | `NoLostFact` |
| Missing final fact and omitted closure checks | `NoLostFact` |
| Expose an interrupted, uncommitted group prefix | `RecoveryWholeGroups` |
| Read only the first frame of a committed packed payload | `RecoveryExactFrames` |
| Reclaim old authority before complete new authority | `NoLostFact` |
| Omit scope or batch check | `AuthorityScope` |
| Omit ordinal or outer sequence check | `AuthorityOrdinals` |
| Omit digest check | `AuthorityDigest` |
| Omit class count check | `AuthorityCounts` |
| Omit canonical key uniqueness check | `AuthorityKeys` |
| Accept trailing unconsumed payload | `AuthorityFraming` |

Each malformed semantic fixture remains a finite model value, not a TLA parser
error. For scope/key/ordinal controls, the fixture's envelope digest matches its
malformed frames, so the corresponding check cannot be rescued by a digest
mismatch. The digest-specific fixture changes a value without changing the
expected digest. The suite requires TLC exit 12 and the *exact* invariant name
for every negative control; parser errors, timeouts, and other failures fail the
runner.

## Costs and reproduction

These are append and fence counts for the same facts, including one seal. They
exclude allocator/successor initialization, retries, copy preparation, and all
other runtime work. Each append means one GC wrapper and its corresponding LP.
Every record still executes three flush/fence pairs.

| Facts | Maximum frames per group | Groups | Appends including seal | Fences |
| --- | --- | --- | --- | --- |
| 4 | 1 | 4 | 5 | 15 |
| 4 | 2 | 2 | 3 | 9 |
| 6 | 1 | 6 | 7 | 21 |
| 6 | 2 | 3 | 4 | 12 |
| 6 | 3 | 2 | 3 | 9 |
| 5, including 70,000-byte frame | 3 | 3 | 4 | 12 |
| 6, byte-only target (4+2) | 6 | 2 | 3 | 9 |
| 5, byte-only with oversize (1+1+3) | 5 | 3 | 4 | 12 |

The runner also checks completion witnesses and extracts their actual counter
values from TLC traces, rather than reporting only this arithmetic table.
Cost with crashes is intentionally not bounded by the no-crash formulas.

Run from this worktree (choose a fresh external output directory):

```sh
python3 tests/transaction_gc_tla/carrier_packing/check.py \
  --output "$HOME/.cache/wasmtime-gc-tlc/carrier-packing-REVIEW-RUN"
```

The default jar is
`~/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar`,
SHA-256 `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
The runner freezes source and generated configurations outside the worktree,
records their hashes, pins TLC fingerprint/seed, and records actual commands,
exit codes, queue/statistics, logs, log hashes, and observed cost witnesses in
`report.json`. Source files are never used live after the snapshot.

## Scope and qualification

This is a finite safety/cost check of the packing adaptation, not a refinement
proof of Rust or the native storage implementation. Byte decoding, integer
overflow, CRC implementation/collisions, hash collisions, and physical I/O are
abstracted. Complete-frame units stand for arbitrary interrupted byte prefixes;
the model does not enumerate byte strings or all non-prefix persistence subsets.
LP/header atomicity and whole-body authentication use the existing protocol's
assumptions. Facts and the old authority are already semantically valid.

The two classes and canonical-key pairs are finite stand-ins for the existing
class-specific keys. Logical writer order is modeled; arbitrary physical scan
order, exact accumulator replay handling, multiple competing writers, aliases,
new epochs, allocation failure, and source leases require existing proofs and
runtime tests. No additional authority, address directory, cross-cycle cache,
spill mechanism, or fence reordering is justified by this model.

Runtime integration still must test unchanged individual-frame codecs, looping
decoding for both singleton and packed payloads, short/trailing/corrupt frames,
scope/batch and outer-sequence errors, exact group retries, and the seal's
unmodified accumulator closure. The finite evidence permits proceeding with
that implementation under these constraints; it does not replace those tests.

The checked frozen inputs, configurations, full text outputs, reports, and final
documentation are preserved in [evidence/evidence.tar.gz](evidence/evidence.tar.gz).
See [RESULTS.md](RESULTS.md) for the actual outcomes and frozen input hashes, and
[evidence/handoff.json](evidence/handoff.json) for the archive and final-source hashes.
Repository HEAD is not a qualification of these finite model results.
