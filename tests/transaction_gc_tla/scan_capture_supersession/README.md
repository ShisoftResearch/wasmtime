# PGC supersession and abandoned-stream capture extension

This independent finite gate leaves the accepted scan_capture_inventory inputs
unchanged. It models a complete selected control seal as the sole PGC reset and
abandoned-stream discharge receipt. There is no postmark/abort receipt LP and no
fabricated final commit marker. This is not runtime activation approval.

## Bounds and abstraction

Two consecutive birth/capture/retire cycles (three authority generations counting
the original), three live objects (durable root 1 -> child 2, host/bridge root 3),
one immutable abandoned physical endpoint (block 7, generation 2, count 3) and
successor 4 per cycle; three independently retired header roles log/object/undo.
One nondeterministically placed crash total, including during partial retirement.
The next cycle reuses physical geometry with a fresh abstract stream identity
(the cycle number). No per-name persisted tombstone is modeled. Numeric floors
are fixed finite witnesses, not arbitrary-width arithmetic or storage bounds.

The complete producer's explicit predicates check copied reachable/host IDs,
root/table-clear/size/layout/linear/copy class set, exact observed endpoint and
successor, no writer lease, separate object/undo and epoch floors, resolved final
LP outcome, no live raw-copy token, settled source retirement intent, current
linear bytes already fenced, and no foreign execution owner. These predicates
are actual implementation obligations, NOT caller-supplied authority booleans.
The finite graph's transitive closure is explicitly {1,2,3}; no graph walker or
collector performance bound is proved. Resolve abstracts authenticated LP scan,
raw-reservation draining and physical intent reconciliation; bad scenarios leave
each obligation unresolved. Target 10 is rolled-back base; 20 is committed state.
The ackAbort scenario includes unknown LP outcome resolved to absent final LP;
normal resolves unknown outcome to committed state. This outcome belongs to an
earlier uncertain transaction; the captured endpoint still has an abandoned
provisional suffix, never a fabricated final LP. Endpoint bytes abstract its
immutable identity, not a claim that the earlier committed transaction aborted. Committed data must not be
rolled back by old aborted undo after reset.

Preparing and fencing are separate steps. Seal atomically selects an already
complete closure (underlying carrier/LP atomicity is an existing gate premise).
Before seal, original PGC/context authority remains allocated/restartable; after
seal, install/recovery resets PGC from new current facts. Physical retirement
occurs only afterward and can crash between any header roles. Old progress is
not required to reach terminal mark/postmark. Layouts remain an explicit current
class dependency, not discarded by reset. Old undo replay after selected reset
and stale-writer admission after sealing are negative controls. Partial-retirement
crashes have explicit reachability witnesses. New epoch floors preserve identity across repeated cycles.

## Cases and limits

74 named cases: 30 positive safety/liveness checks, 17 exact named-invariant
negative controls, 27 reachability witnesses. Invalid producer inputs must reject
without sealing; liveness means finite success OR explicit rejection, not a
promise that missing evidence can always be repaired. Witness invariants are
intentionally false at the named reached state; the runner checks exact failure
names/exit status. All inputs and jar are frozen and hashed before TLC execution.

The model abstracts incremental producer work into a few finite steps; it does
not license a hidden full-GC synchronous builder. Runtime must separately prove
chunked work progression and retain admission/dependency capabilities between
steps. It does not model arbitrary transaction histories, multiple concurrent
processes, source registry internals, partial metadata-cell writes, cryptographic
collisions, receipt corruption, or descriptor forgetting. Existing gates cover
some lower-level premises; implementation and actual-file tests remain required.
The immutable endpoint variant needs schema/certified-reader review: it cannot be
encoded as a Closed cut with an invented final LP, and cannot weaken the existing
strict transaction scanner.

## Reproduction

From the worktree root, with Java and ~/.local/lib/tla2tools.jar installed:

```sh
python3 tests/transaction_gc_tla/scan_capture_supersession/check.py \
  --workers 1 --timeout 60 \
  --output-dir ~/.cache/wasmtime-gc-tlc/scan-capture-supersession-parent
```

Use a fresh output directory. `freeze.json` binds source files and jar;
`report.json` binds each exact expected outcome and TLC log hash. The accepted
105-input gate is not changed or implicitly broadened by this extension.
