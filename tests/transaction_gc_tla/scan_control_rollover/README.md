# Scan-native control authority rollover: component model

This is a finite prerequisite check for the revised scan-recovery design, not
an implementation of control-log rollover or a refinement proof of Rust.
No directory, object-location map, cache or fixed working-memory policy is used.

Run from the worktree with Java and TLC installed:

```sh
python3 tests/transaction_gc_tla/scan_control_rollover/check.py \
  --output /tmp/scan-control-rollover-check
```

The output directory must be new and outside the repository. The default jar is
`~/.local/lib/tla2tools.jar`; `--jar` selects another. The runner freezes executable
inputs, records hashes and exact commands, uses two workers and a 512 MiB Java
heap, and enforces a 120-second timeout per configuration. It accepts a negative
control only for its exact named invariant violation, not a parser error,
timeout or arbitrary process failure. Witnesses deliberately violate a negated
reachability assertion and are separate from safety checks.

## Scope

Three committed control generations (one initial plus two replacements), three
physical dependency pages, generations one/two, at most one rejected publication,
and one crash. Page 1 is shared by generations 1 and 2; page 2 by 2 and 3. Cut
coverage and current GC progress are independent scalar facts that must be
carried forward. A successor is self-contained: after selection it never needs
the preceding receipt body. An oracle remembers the latest commit solely for
checking recovery, while recovery itself discovers the maximum retained commit.

Publication and page flush are atomic abstract transitions. An accepted commit
can exist before acknowledgement; retirement stops during uncertainty. Recovery
selects the latest committed authority, validates exact dependency generations,
and preserves its cut/progress facts. Raw page reuse must not invalidate current
proof. Obsolete manifests and unneeded pages may be independently retired.

The positive check exhausts **171 distinct states** (207 generated, depth 16).
The first run matched **11/11** expectations in
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-first/report.json`:

| Kind | Cases |
| --- | --- |
| Safety | Safe |
| Fault controls | EarlyCommit, DropCut, DropProgress, DropShared, FreeUncertain, ForgetReceipt, ReuseCurrent, OldChain |
| Reachability witnesses | RolloverWitness, LostAckWitness |

`RolloverWitness` requires recovery from generation 3 with only its manifest
remaining and page 1 reused at generation 2. `LostAckWitness` requires a crash
after generation 3 commits but before its acknowledgement is resolved.

## What this does not establish

This is only an authority-retention component check. Manifest discovery is an
abstract set of committed records, not the production physical bootstrap scan.
It does not establish contiguous stream parsing, receipt class discharge,
transaction closure, digest/count verification of multi-record bundles, torn
writes, physical log-before-data retirement ordering, layout/root/undo safety,
multiple streams/regions, overflow, corruption handling, or allocator reserve.
The scalar cut/progress fault variants check the obligation to preserve those
facts; they are not parsers or proofs that the producer computes them correctly.
The copy-certificate and graph model remains separate in `../scan_recovery/`.
No liveness or throughput bound is claimed. Three generations do not establish
an arbitrary-history induction proof or a measured disk-space bound.

The implementation gate still needs the concrete bootstrap/closed-prefix and
bundle rules described in
[the rollover review](../../../docs/shisoft/2026-10-26-scan-control-rollover-review.md),
plus composition with committed-copy eligibility and nonobject dependencies.
Retaining the whole control stream is an intermediate option only: the final
completion plan requires safe replacement and actual retirement/reuse tests.

Independent execution also matched all 11 outcomes at
`/home/shisoft/.cache/wasmtime-gc-tlc/scan-control-rollover-independent-8c1bd83e370d`.
The coordinator verified every executable input hash against that report.
The preserved [report](../../../docs/shisoft/gc-evidence/2026-10-26-scan-control-rollover-tlc.json)
contains commands and source/log hashes. Independent execution does not expand
the model's scope.
