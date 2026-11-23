#!/usr/bin/env python3
"""Explicit-state model checker for log-block retirement.

Question: where should committed transactions' log blocks be retired, at
commit or at GC, under each logging scheme (Zero, Undo, Redo), and which
guards does each placement need to be correct?

The model is a small abstraction of the runtime's linear-memory commit
protocol and its recovery (`recovery/undo_recovery.rs`), the stream issuer,
and, for Zero, persistent GC's control capture (seals) and control retirement.
Every interleaving of every store's steps is explored, together with a crash
at every reachable state, followed by recovery and further transactions.

Durable state (survives a crash):
  log blocks: one transaction's single image entry each, with stream id,
    granule, version, before/after value, kind (undo or redo), commit bit,
    whether its image chunk is live, and who retired the block (if anyone);
  homes: one value per granule;
  seal (Zero): streams captured by the selected control seal, its birth
    floor, and the captured streams without a commit point (abandoned), which
    recovery under that seal discharges instead of rolling back.
Volatile state: granule versions, the stream issuer, granule locks (lock-based
concurrency control), per-store queues, the runtime's retirement block flag.
Ghost state (for invariants only): every stream name ever written durably, and
the value of the last committed transaction per granule.

Invariants:
  DURABLE   after recovery, each home holds its last committed value
            (an acknowledged commit survives, an uncommitted one is undone);
  NAMES     the issuer never hands out a stream name already written durably;
  SEAL      (Zero) reopen validation: a stream captured by the selected seal is
            either still present or was retired by control retirement.

Metrics: the most log blocks live at once (space), and whether retirement runs
on the commit path.

Seal-cut mode (`--seal-cut`, 2026-11-22): the leftover flags and the seal that
discharges them. Reopen sets two runtime flags as the runtime does: a live
image chunk anywhere in the log (`leftover_image_chunks`, the deferred guard)
and a possible uncommitted undo image (`image_log_retirement_blocked` with its
reopen origin, the block guard; a failed commit in the process sets the
failure origin, which nothing clears). Every scheme then runs control
captures (as offsets do under Undo and Redo): a quiescent capture records
every live stream; it is installed (durable, selected) in a separate step
that may fail instead, and no store begins in between (user admission is
closed). After the install, control retirement of that seal retires captured
blocks with their image chunks one at a time (a cursor may leave any of them,
as a source guard or a protected extent does), then reports done. Recovery
under the selected seal reads no entry of a captured stream (every captured
application stream is discharged: the cut), and the seal guard applies in
every scheme. `--clear` says when the reopen flags are cleared:
  never      the runtime before 2026-11-22;
  retire     when the control retirement of a seal installed in this process
             reports done (the code);
  install    when that seal is installed;
  capture    when it is captured, before it is durable (negative control);
  reopen     at reopen, i.e. never set (negative control);
  uncovered  at reopen when a seal is already selected: one the earlier
             process published, whose cut does not cover the leftovers
             (negative control).
`--clear-flags` limits the clear to one flag. Up to `--crashes` crashes; the
third process runs `--after-second-crash` transactions per store.
"""

from __future__ import annotations

import argparse
import itertools
import sys
from collections import deque
from dataclasses import dataclass, replace
from typing import NamedTuple

# ---------------------------------------------------------------- state ----


class Block(NamedTuple):
    stream: int
    granule: int
    version: int
    before: int
    after: int
    kind: str  # "U" undo image, "R" redo image
    committed: bool
    chunk_live: bool
    retired: str | None  # None, "commit", "gc", "control", "recovery"


class Store(NamedTuple):
    pc: str  # idle, image, home, lp, chunk, retire, unlock, (redo: lp/install)
    stream: int | None
    granule: int | None
    done: int  # transactions finished in the current process
    queue: tuple  # committed own streams awaiting retirement


class State(NamedTuple):
    log: tuple  # of Block
    homes: tuple
    versions: tuple
    next_stream: int
    locks: tuple  # owner store index or None, per granule
    stores: tuple  # of Store
    blocked: bool
    seal: tuple | None  # (frozenset captured streams, birth floor)
    used: frozenset  # ghost: stream names written durably
    last_committed: tuple  # ghost: last committed value per granule
    crashes: int
    epoch: int  # process incarnation (0 before the crash, 1 after)
    captures: int  # control captures taken (Zero)
    deferred: frozenset  # streams whose image-chunk retirement failed (volatile)
    stale_chunks: bool  # reopen found a committed image whose chunk is live
    # Seal-cut mode only (constant otherwise):
    reopen_blocked: bool = False  # block guard set by reopen (volatile)
    pending_seal: tuple | None = None  # captured, not yet installed (volatile)
    seal_epoch: int = -1  # process that installed the selected seal
    retire_done: bool = False  # this process's control retirement reported done


@dataclass(frozen=True)
class Policy:
    """Where and how committed image-only blocks are retired."""

    name: str
    at_commit: bool = False  # retire in the committing store
    at_gc: bool = False  # retire in a GC action
    keep_newest: bool = True  # keep the newest committed stream durable
    block_on_pending: bool = True  # stop once an uncommitted undo image may exist
    seal_guard: bool = True  # Zero: only streams born after the selected seal
    resolve_at_recovery: bool = False  # recovery retires resolved pending images
    deferred_guard: bool = True  # wait while any image-chunk retirement is outstanding


@dataclass(frozen=True)
class Config:
    scheme: str  # zero, undo, redo
    policy: Policy
    stores: int = 2
    granules: int = 1
    transactions: int = 2  # per store, before the crash
    after_crash: int = 1  # per store, after the crash
    crashes: int = 1
    aborts: bool = True  # a commit may fail after its image is durable
    captures: int = 1  # control captures allowed (Zero), anywhere in the run
    chunk_failures: bool = True  # image-chunk retirement may fail (then retried)
    seal_cut: bool = False  # the seal-cut mode (see the module docstring)
    clear: str = "never"  # when the reopen flags are cleared (seal-cut mode)
    clear_flags: str = "both"  # both, leftover, blocked
    after_second_crash: int = 0  # per store, in the third process
    depth_first: bool = False  # seal-cut mode: depth-first search (memory)


CLEARS = ("never", "retire", "install", "capture", "reopen", "uncovered")

FIRST_STREAM = 1

# ------------------------------------------------------------ helpers ------


def live(log):
    return [b for b in log if b.retired is None]


def issuer_floor_after_reopen(log, seal):
    floor = max([b.stream for b in live(log)] + [FIRST_STREAM - 1]) + 1
    if seal is not None:
        floor = max(floor, seal[1])
    return floor


def pending_undo_exists(log, seal=None):
    discharged = seal[2] if seal is not None else frozenset()
    return any(
        b.kind == "U" and not b.committed and b.stream not in discharged for b in live(log)
    )


def retirable(block):
    """Committed image-only block whose image chunk is retired."""
    return block.retired is None and block.committed and not block.chunk_live


def retirement_held(state, cfg):
    """Whether a guard holds retirement back right now."""
    p = cfg.policy
    if p.block_on_pending and (state.blocked or state.reopen_blocked):
        return True
    return p.deferred_guard and (bool(state.deferred) or state.stale_chunks)


def seal_applies(cfg):
    """The seal guard and the SEAL invariant: Zero, or every scheme in
    seal-cut mode (offsets capture under Undo and Redo too)."""
    return cfg.scheme == "zero" or cfg.seal_cut


def clear_reopen_flags(state, cfg):
    """Clear the flags reopen set (never the failure origin of the block)."""
    if cfg.clear_flags in ("both", "leftover"):
        state = state._replace(stale_chunks=False)
    if cfg.clear_flags in ("both", "blocked"):
        state = state._replace(reopen_blocked=False)
    return state


def budget_for(state, cfg):
    if state.epoch == 0:
        return cfg.transactions
    if state.epoch == 1:
        return cfg.after_crash
    return cfg.after_second_crash


def retire_blocks(state, cfg, candidates, by):
    """Retire candidate streams subject to the policy's guards."""
    p = cfg.policy
    if retirement_held(state, cfg):
        return state
    log = list(state.log)
    newest = max(
        [b.stream for b in log if b.retired is None and b.committed], default=None
    )
    for i, b in enumerate(log):
        if b.stream not in candidates or not retirable(b):
            continue
        if p.keep_newest and by == "gc" and b.stream == newest:
            continue
        if (
            seal_applies(cfg)
            and p.seal_guard
            and state.seal is not None
            and b.stream < state.seal[1]
        ):
            continue  # captured by the selected seal: control retirement's job
        log[i] = b._replace(retired=by)
    return state._replace(log=tuple(log))


def set_store(state, i, store):
    stores = list(state.stores)
    stores[i] = store
    return state._replace(stores=tuple(stores))


def set_tuple(t, i, v):
    t = list(t)
    t[i] = v
    return tuple(t)


def quiescent(state):
    return all(s.pc == "idle" for s in state.stores)


# ------------------------------------------------------------- steps -------


def store_steps(state, cfg, i):
    """Yield (label, next_state | Violation) for store i."""
    s = state.stores[i]
    budget = budget_for(state, cfg)
    redo = cfg.scheme == "redo"
    if s.pc == "idle":
        if s.done >= budget or state.pending_seal is not None:
            return  # (seal-cut: user admission is closed until the install)
        for g in range(cfg.granules):
            if state.locks[g] is not None:
                continue
            stream = state.next_stream
            if stream in state.used:
                yield ("begin", Violation("NAMES", f"stream {stream} issued again"))
                continue
            nxt = state._replace(
                next_stream=stream + 1, locks=set_tuple(state.locks, g, i)
            )
            yield ("begin", set_store(nxt, i, s._replace(pc="image", stream=stream, granule=g)))
        return
    g, stream = s.granule, s.stream
    value = stream  # every transaction writes its own stream id
    if s.pc == "image":
        version = state.versions[g] + 1
        block = Block(
            stream, g, version, state.homes[g], value, "R" if redo else "U",
            False, True, None,
        )
        nxt = state._replace(
            log=state.log + (block,),
            versions=set_tuple(state.versions, g, version),
            used=state.used | {stream},
        )
        yield ("image", set_store(nxt, i, s._replace(pc="lp" if redo else "home")))
        return
    index = next(k for k, b in enumerate(state.log) if b.stream == stream)
    if cfg.aborts and s.pc == ("lp" if redo else "home"):
        # The commit fails after its image is durable and ends without a
        # commit point (Undo: before its home write; Redo: before the LP).
        nxt = state._replace(
            locks=set_tuple(state.locks, g, None),
            blocked=state.blocked or cfg.policy.block_on_pending,
        )
        yield ("abort", set_store(nxt, i, s._replace(pc="idle", stream=None, granule=None, done=s.done + 1)))
    if s.pc == "home":  # Undo: in-place home write before the commit point
        nxt = state._replace(homes=set_tuple(state.homes, g, value))
        yield ("home", set_store(nxt, i, s._replace(pc="lp")))
    elif s.pc == "lp":  # the commit bit: the acknowledgement point
        log = set_tuple(state.log, index, state.log[index]._replace(committed=True))
        nxt = state._replace(
            log=log, last_committed=set_tuple(state.last_committed, g, value)
        )
        yield ("lp", set_store(nxt, i, s._replace(pc="install" if redo else "chunk")))
    elif s.pc == "install":  # Redo: install the home after the commit point
        nxt = state._replace(homes=set_tuple(state.homes, g, value))
        yield ("install", set_store(nxt, i, s._replace(pc="chunk")))
    elif s.pc == "chunk":  # retire the image chunk (best effort)
        log = set_tuple(state.log, index, state.log[index]._replace(chunk_live=False))
        yield ("chunk", set_store(state._replace(log=log), i, s._replace(pc="retire")))
        if cfg.chunk_failures:
            nxt = state._replace(deferred=state.deferred | {stream})
            yield ("chunk-fail", set_store(nxt, i, s._replace(pc="retire")))
    elif s.pc == "retire":  # post-commit cleanup: commit-time retirement
        nxt, store = state, s
        if cfg.policy.at_commit:
            queue = s.queue + (stream,)
            if cfg.policy.keep_newest:
                newest = max(queue)
                older = frozenset(q for q in queue if q < newest)
                keep = (newest,)
            else:
                older = frozenset(queue)
                keep = ()
            if retirement_held(state, cfg):
                keep = queue  # try again at the next commit
            else:
                nxt = retire_blocks(state, cfg, older, "commit")
            store = s._replace(queue=keep)
        yield ("retire", set_store(nxt, i, store._replace(pc="unlock")))
    elif s.pc == "unlock":
        nxt = state._replace(locks=set_tuple(state.locks, g, None))
        yield ("unlock", set_store(nxt, i, s._replace(pc="idle", stream=None, granule=None, done=s.done + 1)))


def gc_steps(state, cfg):
    p = cfg.policy
    for stream in sorted(state.deferred):
        # A failed image-chunk retirement is retried later.
        log = tuple(
            b._replace(chunk_live=False) if b.stream == stream else b for b in state.log
        )
        yield ("retry-chunk", state._replace(log=log, deferred=state.deferred - {stream}))
    if p.at_gc:
        candidates = frozenset(b.stream for b in state.log if retirable(b))
        nxt = retire_blocks(state, cfg, candidates, "gc")
        if nxt != state:
            yield ("gc-retire", nxt)
    if cfg.seal_cut:
        yield from seal_cut_steps(state, cfg)
        return
    if cfg.scheme == "zero" and quiescent(state) and state.captures < cfg.captures:
        # Control capture: needs quiescent user admission.
        captured = frozenset(b.stream for b in live(state.log))
        # Captured streams without a commit point are recorded as abandoned;
        # under this seal recovery discharges them instead of rolling back.
        discharged = frozenset(
            b.stream for b in live(state.log) if not b.committed
        )
        seal = (captured, state.next_stream, discharged)
        yield ("capture", state._replace(seal=seal, captures=state.captures + 1))
    if cfg.scheme == "zero" and state.seal is not None:
        # Control retirement of captured streams proven obsolete. It keeps the
        # seal's birth floor, so names stay safe without keep-newest.
        log = list(state.log)
        changed = False
        for k, b in enumerate(log):
            obsolete = retirable(b) or b.stream in state.seal[2]
            if b.retired is None and b.stream in state.seal[0] and obsolete:
                log[k] = b._replace(retired="control")
                changed = True
        if changed:
            yield ("control-retire", state._replace(log=tuple(log)))


def seal_cut_steps(state, cfg):
    """Seal-cut mode: capture, install (or a failed install), control
    retirement of the installed seal, and the flag clear at the configured
    point."""
    if state.pending_seal is not None:
        seal = state.pending_seal
        nxt = state._replace(
            seal=seal, pending_seal=None, seal_epoch=state.epoch, retire_done=False
        )
        if cfg.clear == "install":
            nxt = clear_reopen_flags(nxt, cfg)
        yield ("install", nxt)
        # The install fails before its commit point: the old seal stays
        # selected and the cycle ends, reopening user admission.
        yield ("install-fail", state._replace(pending_seal=None))
        return
    if quiescent(state) and state.captures < cfg.captures:
        captured = frozenset(b.stream for b in live(state.log))
        discharged = frozenset(b.stream for b in live(state.log) if not b.committed)
        nxt = state._replace(
            pending_seal=(captured, state.next_stream, discharged),
            captures=state.captures + 1,
        )
        if cfg.clear == "capture":
            nxt = clear_reopen_flags(nxt, cfg)
        yield ("capture", nxt)
    if state.seal is not None and state.seal_epoch == state.epoch and not state.retire_done:
        # This process's control retirement cursor: every captured stream is
        # discharged, so its log block and image chunk may go, one at a time.
        for k, b in enumerate(state.log):
            if b.retired is None and b.stream in state.seal[0]:
                log = set_tuple(
                    state.log, k, b._replace(retired="control", chunk_live=False)
                )
                yield ("control-retire", state._replace(log=log))
        nxt = state._replace(retire_done=True)
        if cfg.clear == "retire":
            nxt = clear_reopen_flags(nxt, cfg)
        yield ("retire-done", nxt)


class Violation(NamedTuple):
    invariant: str
    detail: str


def recover(state, cfg):
    """Crash, reopen and recover. Returns the new state or a Violation."""
    log = list(state.log)
    homes = list(state.homes)
    # Seal-cut mode: recovery under the selected seal reads no entry of a
    # stream it captured (all are discharged; the seal is the baseline).
    cut = state.seal[0] if cfg.seal_cut and state.seal is not None else frozenset()
    for g in range(cfg.granules):
        entries = [
            b for b in log if b.retired is None and b.granule == g and b.stream not in cut
        ]
        if cfg.scheme == "redo":
            # The newest committed image decides; it is replayed only if its
            # body is present (a retired body was installed). As in
            # `materialize_redo_backends`.
            committed = [b for b in entries if b.kind == "R" and b.committed]
            if committed:
                newest = max(committed, key=lambda b: b.version)
                if newest.chunk_live:
                    homes[g] = newest.after
        else:
            floor = max(
                [b.version for b in entries if b.kind == "U" and b.committed], default=0
            )
            discharged = state.seal[2] if state.seal is not None else frozenset()
            required = [
                b
                for b in entries
                if b.kind == "U"
                and not b.committed
                and b.version > floor
                and b.stream not in discharged
            ]
            if required:
                homes[g] = min(required, key=lambda b: b.version).before
    for g in range(cfg.granules):
        if homes[g] != state.last_committed[g]:
            return Violation(
                "DURABLE",
                f"granule {g} recovered {homes[g]}, last committed {state.last_committed[g]}",
            )
    if seal_applies(cfg) and state.seal is not None:
        for b in state.log:
            if b.stream in state.seal[0] and b.retired not in (None, "control"):
                return Violation(
                    "SEAL", f"captured stream {b.stream} retired by {b.retired}"
                )
    blocked = False
    if cfg.policy.resolve_at_recovery:
        # The rollbacks above are durable; the pending images are resolved.
        newest = max([b.stream for b in log if b.retired is None], default=None)
        for k, b in enumerate(log):
            if b.retired is None and not b.committed:
                if cfg.policy.keep_newest and b.stream == newest:
                    continue
                log[k] = b._replace(retired="recovery")
    elif cfg.policy.block_on_pending and pending_undo_exists(
        [b for b in log if b.stream not in cut], state.seal
    ):
        blocked = True
    # The in-memory retry list is gone; leftover live chunks of committed
    # images stay until something else retires them.
    stale = any(b.retired is None and b.committed and b.chunk_live for b in log)
    reopen_blocked = False
    if cfg.seal_cut:
        # As the runtime: any live image chunk is a leftover
        # (`has_live_image_chunks`), and the block found by reopen has its
        # own origin. The negative controls clear them here.
        stale = any(b.retired is None and b.chunk_live for b in log)
        reopen_blocked, blocked = blocked, False
        if cfg.clear == "reopen" or (cfg.clear == "uncovered" and state.seal is not None):
            cleared = clear_reopen_flags(
                state._replace(stale_chunks=stale, reopen_blocked=reopen_blocked), cfg
            )
            stale, reopen_blocked = cleared.stale_chunks, cleared.reopen_blocked
    versions = tuple(
        max([b.version for b in log if b.retired is None and b.granule == g], default=0)
        for g in range(cfg.granules)
    )
    stores = tuple(Store("idle", None, None, 0, ()) for _ in range(cfg.stores))
    next_stream = issuer_floor_after_reopen(log, state.seal)
    if cfg.seal_cut:
        # NAMES at reopen: the issuer counts up from its floor, so a name
        # already written at or above it would be issued again.
        again = sorted(n for n in state.used if n >= next_stream)
        if again:
            return Violation(
                "NAMES", f"stream {again[0]} at or above the reopen floor {next_stream}"
            )
    return state._replace(
        log=tuple(log),
        homes=tuple(homes),
        versions=versions,
        next_stream=next_stream,
        locks=tuple(None for _ in range(cfg.granules)),
        stores=stores,
        blocked=blocked,
        crashes=state.crashes + 1,
        epoch=state.epoch + 1,
        deferred=frozenset(),
        stale_chunks=stale,
        reopen_blocked=reopen_blocked,
        pending_seal=None,
        retire_done=False,
    )


def initial(cfg):
    return State(
        log=(),
        homes=tuple(0 for _ in range(cfg.granules)),
        versions=tuple(0 for _ in range(cfg.granules)),
        next_stream=FIRST_STREAM,
        locks=tuple(None for _ in range(cfg.granules)),
        stores=tuple(Store("idle", None, None, 0, ()) for _ in range(cfg.stores)),
        blocked=False,
        seal=None,
        used=frozenset(),
        last_committed=tuple(0 for _ in range(cfg.granules)),
        crashes=0,
        epoch=0,
        captures=0,
        deferred=frozenset(),
        stale_chunks=False,
    )


def successors(state, cfg):
    if cfg.seal_cut and state.crashes >= cfg.crashes:
        return  # every check (DURABLE, SEAL, NAMES) ran at the last reopen
    for i in range(cfg.stores):
        yield from store_steps(state, cfg, i)
    yield from gc_steps(state, cfg)
    if state.crashes < cfg.crashes:
        yield ("crash", recover(state, cfg))


def canonical(state, cfg):
    """Seal-cut mode: one representative per permutation of the (symmetric)
    stores. Lock owners name stores and are renamed with them."""
    if not cfg.seal_cut or cfg.stores < 2:
        return state
    best = None
    for perm in itertools.permutations(range(cfg.stores)):
        # perm[new] = old
        old_to_new = {old: new for new, old in enumerate(perm)}
        stores = tuple(state.stores[old] for old in perm)
        locks = tuple(None if o is None else old_to_new[o] for o in state.locks)
        key = (repr(stores), repr(locks))
        if best is None or key < best[0]:
            best = (key, stores, locks)
    _, stores, locks = best
    if stores == state.stores and locks == state.locks:
        return state
    return state._replace(stores=stores, locks=locks)


@dataclass
class Result:
    states: int
    violation: tuple | None  # (invariant, detail, trace)
    max_live_blocks: int
    max_live_quiescent: int


def check(cfg, limit=40_000_000):
    if cfg.seal_cut:
        return check_fingerprints(cfg)
    start = initial(cfg)
    parent = {start: None}
    queue = deque([start])
    max_live = max_live_q = 0
    while queue:
        state = queue.popleft()
        n = len(live(state.log))
        max_live = max(max_live, n)
        if quiescent(state):
            max_live_q = max(max_live_q, n)
        # A recovered state must pass reopen validation again at the end.
        for label, nxt in successors(state, cfg):
            if isinstance(nxt, Violation):
                trace = [label]
                cur = state
                while parent[cur] is not None:
                    prev, lab = parent[cur]
                    trace.append(lab)
                    cur = prev
                return Result(len(parent), (nxt.invariant, nxt.detail, trace[::-1]), max_live, max_live_q)
            if nxt not in parent:
                parent[nxt] = (state, label)
                if len(parent) > limit:
                    raise RuntimeError("state limit exceeded")
                queue.append(nxt)
    return Result(len(parent), None, max_live, max_live_q)


LABELS = {}


def check_fingerprints(cfg, limit=400_000_000, trace=False):
    """Seal-cut mode: the same breadth-first search over canonical states
    (store symmetry), keeping only a 64-bit fingerprint of each seen state
    (hash compaction, as TLC's fingerprints). A fingerprint collision can
    only hide states, never report a false violation; at 10^8 states its
    probability is below 10^-3. A violation is searched again with each
    fingerprint's parent kept, which gives the trace."""
    if cfg.depth_first and not trace:
        return check_depth_first(cfg, limit)
    start = canonical(initial(cfg), cfg)
    seen = {hash(start): None} if trace else {hash(start)}
    queue = deque([start])
    max_live = max_live_q = 0
    while queue:
        state = queue.popleft()
        here = hash(state)
        n = len(live(state.log))
        max_live = max(max_live, n)
        if quiescent(state):
            max_live_q = max(max_live_q, n)
        for label, nxt in successors(state, cfg):
            if isinstance(nxt, Violation):
                if not trace:
                    return check_fingerprints(cfg, limit, trace=True)
                names = {v: k for k, v in LABELS.items()}
                path = [label]
                cur = here
                while seen[cur] is not None:
                    prev, lab = divmod(seen[cur], 64)
                    path.append(names[lab])
                    cur = prev
                return Result(len(seen), (nxt.invariant, nxt.detail, path[::-1]), max_live, max_live_q)
            nxt = canonical(nxt, cfg)
            fp = hash(nxt)
            if fp not in seen:
                if trace:
                    seen[fp] = here * 64 + LABELS.setdefault(label, len(LABELS))
                else:
                    seen.add(fp)
                if len(seen) > limit:
                    raise RuntimeError("state limit exceeded")
                queue.append(nxt)
    return Result(len(seen), None, max_live, max_live_q)


def check_depth_first(cfg, limit):
    """`check_fingerprints` depth first: the same reachable states and
    checks, holding only the current path instead of a breadth-first
    frontier. A violation is searched again breadth first for the shortest
    trace."""
    start = canonical(initial(cfg), cfg)
    seen = {hash(start)}
    stack = [successors(start, cfg)]
    max_live = max_live_q = len(live(start.log))
    while stack:
        step = next(stack[-1], None)
        if step is None:
            stack.pop()
            continue
        _, nxt = step
        if isinstance(nxt, Violation):
            return check_fingerprints(cfg, limit, trace=True)
        nxt = canonical(nxt, cfg)
        fp = hash(nxt)
        if fp in seen:
            continue
        seen.add(fp)
        if len(seen) > limit:
            raise RuntimeError("state limit exceeded")
        n = len(live(nxt.log))
        max_live = max(max_live, n)
        if quiescent(nxt):
            max_live_q = max(max_live_q, n)
        stack.append(successors(nxt, cfg))
    return Result(len(seen), None, max_live, max_live_q)


POLICIES = {
    "none": Policy("none"),
    "commit": Policy("commit", at_commit=True),
    "commit-no-keep-newest": Policy("commit-no-keep-newest", at_commit=True, keep_newest=False),
    "commit-no-block": Policy("commit-no-block", at_commit=True, block_on_pending=False),
    "commit-no-seal-guard": Policy("commit-no-seal-guard", at_commit=True, seal_guard=False),
    "commit+resolve": Policy("commit+resolve", at_commit=True, resolve_at_recovery=True),
    "commit+resolve-no-keep-newest": Policy(
        "commit+resolve-no-keep-newest", at_commit=True, resolve_at_recovery=True, keep_newest=False
    ),
    "gc": Policy("gc", at_gc=True),
    "gc-no-keep-newest": Policy("gc-no-keep-newest", at_gc=True, keep_newest=False),
    "gc-no-block": Policy("gc-no-block", at_gc=True, block_on_pending=False),
    "gc+resolve": Policy("gc+resolve", at_gc=True, resolve_at_recovery=True),
    "commit-no-deferred-guard": Policy(
        "commit-no-deferred-guard", at_commit=True, deferred_guard=False
    ),
    "commit-no-block-no-deferred-guard": Policy(
        "commit-no-block-no-deferred-guard",
        at_commit=True,
        block_on_pending=False,
        deferred_guard=False,
    ),
    "gc-no-deferred-guard": Policy("gc-no-deferred-guard", at_gc=True, deferred_guard=False),
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--schemes", default="zero,undo,redo")
    ap.add_argument("--policies", default=",".join(POLICIES))
    ap.add_argument("--stores", type=int, default=2)
    ap.add_argument("--granules", type=int, default=1)
    ap.add_argument("--transactions", type=int, default=2)
    ap.add_argument("--after-crash", type=int, default=1)
    ap.add_argument("--no-chunk-failures", action="store_true")
    ap.add_argument("--seal-cut", action="store_true")
    ap.add_argument("--clear", default="never", help=f"seal-cut mode: one or more of {','.join(CLEARS)}")
    ap.add_argument("--clear-flags", default="both", choices=("both", "leftover", "blocked"))
    ap.add_argument("--crashes", type=int, default=1)
    ap.add_argument("--after-second-crash", type=int, default=0)
    ap.add_argument("--captures", type=int, default=1)
    ap.add_argument("--depth-first", action="store_true", help="seal-cut mode: depth-first search")
    args = ap.parse_args()
    crashes = "one crash" if args.crashes == 1 else f"up to {args.crashes} crashes"
    print(
        f"stores={args.stores} granules={args.granules} transactions/store={args.transactions} "
        f"after-crash/store={args.after_crash}, {crashes} at any state, "
        f"chunk retirement {'never fails' if args.no_chunk_failures else 'may fail'}"
    )
    if args.seal_cut:
        print(
            f"seal-cut mode: captures={args.captures} after-second-crash/store="
            f"{args.after_second_crash} clear-flags={args.clear_flags}"
        )
    clears = args.clear.split(",")
    for clear in clears:
        assert clear in CLEARS, clear
    label = "policy" if not args.seal_cut else "policy / clear"
    print(f"{'scheme':6} {label:30} {'states':>9} {'live max':>8} {'idle max':>8}  result")
    for scheme, pname, clear in itertools.product(
        args.schemes.split(","), args.policies.split(","), clears
    ):
        cfg = Config(
            scheme=scheme,
            policy=POLICIES[pname],
            stores=args.stores,
            granules=args.granules,
            transactions=args.transactions,
            after_crash=args.after_crash,
            crashes=args.crashes,
            captures=args.captures,
            chunk_failures=not args.no_chunk_failures,
            seal_cut=args.seal_cut,
            clear=clear,
            clear_flags=args.clear_flags,
            after_second_crash=args.after_second_crash,
            depth_first=args.depth_first,
        )
        r = check(cfg)
        if r.violation:
            inv, detail, trace = r.violation
            verdict = f"VIOLATES {inv}: {detail}; trace: {' '.join(trace)}"
        else:
            verdict = "ok"
        name = pname if not args.seal_cut else f"{pname} / {clear}"
        print(f"{scheme:6} {name:30} {r.states:>9} {r.max_live_blocks:>8} {r.max_live_quiescent:>8}  {verdict}")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
