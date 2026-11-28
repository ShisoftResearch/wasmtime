#!/usr/bin/env python3
"""Explicit-state model checker for held image streams (2026-11-28).

Question: may a Store keep its stream lease across commits that log only
undo or redo images, appending every commit's images to the same log block
and image chunk, and retire the chunk and the block only when the stream
ends (G1 and G2 of `docs/shisoft/2026-11-27-logging-cost-model.md`)? Which
guards does block retirement then need?

`model.py` answers this for the old design, where every image-only commit
ends its stream: one log block and one image chunk per transaction. Here a
stream holds many transactions, and the model follows the runtime
(`TransactionState::finish_commit_lp_cleanup`, `retire_committed_image_logs`,
the region runtime's held image streams):

- A commit that logged images either keeps the lease (`continue`: its image
  chunk stays live, "held") or ends the stream (`end`). The runtime ends it
  once its log block is half full, after an abort with durable effects, and
  when a Redo install is deferred; the model lets every commit choose.
- The first commit that holds images registers the stream in the region
  with a birth stamp from a region clock, before it unlocks its granules. A
  transaction marks its held stream busy before its first image; the
  commit's hold marks it idle again.
- When the stream ends, its live chunks are retired (a retirement may fail:
  it is then deferred and retried, as before), the registration is removed,
  and its log block gets a close stamp and joins the store's queue.
- Another store may take an idle held stream: it retires the stream's live
  chunks and removes the registration. The owner keeps its lease; its next
  image opens a fresh chunk (the block layer revalidates the cached tail).
- Commit-time block retirement (every commit retries the queue): keep the
  store's newest stream (keep newest); nothing once an uncommitted undo image
  may exist (block, Undo); nothing while a chunk retirement or an install is
  deferred (deferred); and a block is retired only if every registered held
  stream was born after the block closed (birth). Idle held streams born
  before the close are taken first.
- An abort with durable effects ends the stream. Redo retires its chunks
  (the homes are untouched and every earlier held image is installed). Undo
  leaves them live (the uncommitted image may be required) and forgets the
  registration (Undo needs no birth guard).
- A Redo install either runs right after the commit point or later (`defer`:
  a GC pin or snapshot holds the home). A deferred install ends the stream;
  its chunks, which earlier held commits share, retire only after the
  install.
- Install groups (2026-11-28, `docs/shisoft/2026-11-28-redo-retirement.md`).
  A deferred Redo install is a group: the commit's images wait in the home
  version store, its chunks stay live, and only its owner retires them, at a
  later poll, once a drain has installed (or a newer installed image has
  superseded) every image. A drain may install an image only when no
  snapshot that predates the image's commit is still open (the pin rule).
  Each commit with an install group takes a birth stamp from the held-image
  clock before its commit point (`stamp`) and keeps it visible to every
  retirer until the group's chunks are retired; a deferred group inherits
  the birth of the held stream whose chunks it takes over. A block that
  closed at `c` is held back while any group (or pre-commit-point stamp)
  born before `c` is outstanding. The old design held every block while
  any group was outstanding (`region-groups`).
- MVCC mode (`--mvcc`): a transaction's snapshot opens at begin and closes
  after its commit sequence; the granule is released at the publication,
  right after the commit point (a later writer may then commit a newer
  image before this commit registers its group), and a commit's own
  snapshot keeps its images out of their homes, so every commit with images
  defers its install. Lock mode is the single-version Redo order: granules
  stay locked until the transaction ends, and a deferral (a GC pin) is a
  free choice.
- A crash loses every lease, registration and queue. Recovery is the
  runtime's (`recovery/undo_recovery.rs`): Undo rolls back the oldest
  required (uncommitted, above the committed floor) image of each granule and
  requires its body; Redo replays the newest committed image of each granule
  if its body is live. The crash is the last step (reopen holds retirement
  back while any chunk is live, so a later process adds nothing here).

Invariants:
  DURABLE   after recovery each home holds its last committed value;
  MISSING   (Undo) a required undo image's body is live at recovery;
  NAMES     reopen never issues a name already written durably.

Negative controls (each must violate the named invariant):
  no-birth        Redo: retire without the birth guard      -> DURABLE
  no-keep-newest  retire the store's newest stream too      -> NAMES
  no-block        Undo: retire after a failed commit        -> DURABLE
  retire-on-defer Redo: retire the chunks when the install
                  is deferred                               -> DURABLE
  take-busy       take a held stream while its owner is in
                  a transaction                             -> MISSING (Undo), DURABLE (Redo)
  groups-unstamped      Redo: install groups carry no birth, so
                        they hold no block back               -> DURABLE
  groups-ignore-drained Redo: a group stops holding once its
                        images are installed, before its owner
                        retired its chunks                    -> DURABLE
  groups-own-only       Redo: a retirer looks only at its own
                        Store's groups (another Store's older
                        group stays live)                     -> DURABLE
  stamp-after-lp        Redo: the group is stamped when the
                        install is deferred, after its images
                        are committed                         -> DURABLE (MVCC)
  no-inherit            Redo: a deferred group does not take
                        over the held stream's birth          -> DURABLE
Positive variants: per-commit (the old design), no-take (never take),
Undo without the birth guard, region-groups (the old install-group guard:
no block while any group is outstanding), stamp-at-begin (an earlier
stamp), and stamp-after-lp in lock mode (the granule is still locked).
"""

from __future__ import annotations

import argparse
import itertools
import sys
from collections import deque
from dataclasses import dataclass
from typing import NamedTuple


class Entry(NamedTuple):
    stream: int
    chunk: int  # chunk number within the stream
    granule: int
    version: int
    before: int
    after: int
    committed: bool


class Store(NamedTuple):
    pc: str
    stream: int | None  # the held (or current) stream
    chunk: int | None  # the stream's cached image chunk
    granule: int | None
    done: int
    queue: tuple  # ((stream, close), ...): ended streams awaiting block retirement
    birth: int | None  # birth stamp of this store's registered held stream
    value: int  # the value the current transaction writes
    snap: int | None = None  # MVCC: commits visible to the open snapshot
    pbirth: int | None = None  # birth stamp of the commit's install group, before it is deferred
    k: int = 0  # commit order of the current transaction's commit point


class Group(NamedTuple):
    """A deferred Redo install (`DeferredRedoRetirement`)."""
    owner: int
    stream: int
    granule: int
    value: int
    version: int
    k: int  # commit order, for the pin rule
    birth: int | None
    done: bool  # every image installed or superseded; chunks still live


class State(NamedTuple):
    log: tuple  # of Entry, durable
    live_chunks: frozenset  # (stream, chunk) of live image chunks, durable
    block_retired: frozenset  # streams whose log block is retired, durable
    homes: tuple  # durable
    home_versions: tuple  # image version each home holds, durable
    versions: tuple
    next_stream: int
    locks: tuple
    stores: tuple
    clock: int
    blocked: bool  # an uncommitted undo image may exist (Undo)
    deferred: frozenset  # (stream, chunk) whose retirement failed (retried)
    groups: tuple  # of Group: deferred Redo installs
    commits: int  # commit points so far (snapshots and the pin rule)
    used: frozenset  # ghost: names written durably
    last_committed: tuple  # ghost
    values: int  # ghost: next value to write


@dataclass(frozen=True)
class Policy:
    name: str
    hold: bool = True
    birth_guard: bool = True
    keep_newest: bool = True
    block_guard: bool = True
    retire_on_defer: bool = False
    take: bool = True
    take_busy: bool = False
    # Install groups: "birth" (the design), "region" (the old guard: any
    # outstanding group holds every block), "none", "undrained", "own".
    group_guard: str = "birth"
    # When a group's birth is stamped: "pre-lp" (the design), "begin",
    # "defer" (after the commit point).
    stamp: str = "pre-lp"
    inherit: bool = True


@dataclass(frozen=True)
class Config:
    scheme: str
    policy: Policy
    stores: int = 2
    granules: int = 2
    transactions: int = 2
    aborts: bool = True
    chunk_failures: bool = True
    defers: bool = True
    mvcc: bool = False


class Violation(NamedTuple):
    invariant: str
    detail: str


def set_tuple(t, i, v):
    t = list(t)
    t[i] = v
    return tuple(t)


def set_store(state, i, store):
    return state._replace(stores=set_tuple(state.stores, i, store))


def stream_chunks(state, stream):
    return {(s, c) for s, c in state.live_chunks if s == stream}


def retire_chunks(state, chunks, failures):
    """Yield (label, state): `chunks` retired, or (with failures) the batch
    deferred instead."""
    yield "chunk", state._replace(live_chunks=state.live_chunks - chunks)
    if failures and chunks:
        yield "chunk-fail", state._replace(deferred=state.deferred | chunks)


def births(state):
    return [(s.birth, i) for i, s in enumerate(state.stores) if s.birth is not None]


def retirement_held(state, cfg):
    if cfg.policy.block_guard and cfg.scheme == "undo" and state.blocked:
        return True
    if cfg.policy.group_guard == "region" and state.groups:
        return True
    return bool(state.deferred)


def group_births(state, cfg, i):
    """The install-group births a retirer (store i) compares a block's close
    stamp with: every outstanding group and every pre-commit-point stamp
    (the runtime's per-Store birth slots), filtered by the policy."""
    guard = cfg.policy.group_guard
    if guard in ("none", "region"):
        return []
    births = [s.pbirth for j, s in enumerate(state.stores)
              if s.pbirth is not None and (guard != "own" or j == i)]
    for g in state.groups:
        if (guard == "undrained" and g.done) or (guard == "own" and g.owner != i):
            continue
        if g.birth is not None:
            births.append(g.birth)
    return births


def try_retire_queue(state, cfg, i):
    """Commit-time retirement of store i's queued blocks (best effort),
    taking idle held streams born before a candidate block closed first."""
    s = state.stores[i]
    p = cfg.policy
    if not s.queue or retirement_held(state, cfg):
        return state
    newest = max([q for q, _ in s.queue] + ([s.stream] if s.stream is not None else []))
    candidates = [(q, c) for q, c in s.queue if not (p.keep_newest and q == newest)]
    if not candidates:
        return state
    if p.birth_guard and p.take:
        latest_close = max(c for _, c in candidates)
        for b, j in births(state):
            other = state.stores[j]
            if j != i and b < latest_close and (other.pc == "idle" or p.take_busy):
                state = state._replace(live_chunks=state.live_chunks - stream_chunks(state, other.stream))
                state = set_store(state, j, other._replace(birth=None))
    oldest_birth = min([b for b, _ in births(state)], default=None)
    oldest_group = min(group_births(state, cfg, i), default=None)
    keep, retired = [], set(state.block_retired)
    for stream, close in s.queue:
        held_back = p.birth_guard and oldest_birth is not None and oldest_birth < close
        held_back = held_back or (oldest_group is not None and oldest_group < close)
        if (stream, close) not in candidates or held_back:
            keep.append((stream, close))
            continue
        entries = [e for e in state.log if e.stream == stream]
        # The block layer retires only a block of committed images whose
        # chunks are all retired; anything else stays (and leaves the queue).
        if all(e.committed and (e.stream, e.chunk) not in state.live_chunks for e in entries):
            retired.add(stream)
    state = state._replace(block_retired=frozenset(retired))
    return set_store(state, i, state.stores[i]._replace(queue=tuple(keep)))


def end_stream(state, cfg, i, retire=True):
    """Yield the states after store i ends its stream: its live chunks
    retired (or the retirement deferred), unregistered, block closed and
    queued."""
    s = state.stores[i]
    chunks = stream_chunks(state, s.stream)
    outcomes = list(retire_chunks(state, chunks, cfg.chunk_failures)) if retire else [("", state)]
    for label, nxt in outcomes:
        store = nxt.stores[i]._replace(
            stream=None, chunk=None, birth=None,
            queue=nxt.stores[i].queue + ((s.stream, nxt.clock),))
        yield label, set_store(nxt._replace(clock=nxt.clock + 1), i, store)


def pins_allow(state, k):
    """The pin rule: an image committed at `k` may be installed over its
    home only when every open snapshot already sees it."""
    return all(s.snap is None or s.snap >= k for s in state.stores)


def store_steps(state, cfg, i):
    s = state.stores[i]
    redo = cfg.scheme == "redo"
    p = cfg.policy
    if s.pc == "idle":
        # Owner poll: retire the chunks of one completed group (retire
        # attempt with the group still counted, as `poll_redo_retirements`
        # runs `retire_redo_chunks` before it releases the group), then
        # release it.
        for at, grp in enumerate(state.groups):
            if grp.owner != i or not grp.done:
                continue
            for label, nxt in retire_chunks(state, stream_chunks(state, grp.stream), cfg.chunk_failures):
                nxt = try_retire_queue(nxt, cfg, i)
                rest = nxt.groups[:at] + nxt.groups[at + 1:]
                yield ("poll " + label, nxt._replace(groups=rest))
        if s.done >= cfg.transactions:
            return
        for g in range(cfg.granules):
            if state.locks[g] is not None:
                continue
            nxt = state._replace(locks=set_tuple(state.locks, g, i), values=state.values + 1)
            store = s._replace(pc="image", granule=g, value=state.values,
                               snap=state.commits if cfg.mvcc else None)
            if redo and p.stamp == "begin":
                store = store._replace(pbirth=nxt.clock)
                nxt = nxt._replace(clock=nxt.clock + 1)
            if s.stream is None:
                stream = nxt.next_stream
                nxt = nxt._replace(next_stream=stream + 1)
                store = store._replace(stream=stream, chunk=None)
            yield ("begin", set_store(nxt, i, store))
        return
    g, stream = s.granule, s.stream
    if s.pc == "image":
        chunk = s.chunk
        if chunk is None or (stream, chunk) not in state.live_chunks:
            # No cached tail, or it was retired: a fresh chunk.
            chunk = 1 + max([e.chunk for e in state.log if e.stream == stream], default=0)
        version = state.versions[g] + 1
        entry = Entry(stream, chunk, g, version, state.homes[g], s.value, False)
        nxt = state._replace(
            log=state.log + (entry,),
            live_chunks=state.live_chunks | {(stream, chunk)},
            versions=set_tuple(state.versions, g, version),
            used=state.used | {stream},
        )
        after = ("stamp" if p.stamp == "pre-lp" else "lp") if redo else "home"
        yield ("image", set_store(nxt, i, s._replace(pc=after, chunk=chunk)))
        return
    if s.pc == "stamp":
        # The install group's birth, visible region-wide, before the commit
        # point (the per-Store birth slot).
        nxt = state._replace(clock=state.clock + 1)
        yield ("stamp", set_store(nxt, i, s._replace(pc="lp", pbirth=state.clock)))
        return
    if cfg.aborts and s.pc == ("lp" if redo else "home"):
        # The commit fails after its image is durable: no commit point; the
        # stream ends.
        nxt = state._replace(locks=set_tuple(state.locks, g, None))
        if redo:
            for label, after in end_stream(nxt, cfg, i):
                st = after.stores[i]
                yield ("abort " + label, set_store(after, i, st._replace(
                    pc="idle", granule=None, done=st.done + 1, snap=None, pbirth=None)))
        else:
            nxt = nxt._replace(blocked=True)
            yield ("abort", set_store(nxt, i, s._replace(
                pc="idle", stream=None, chunk=None, granule=None, done=s.done + 1, birth=None)))
    version = max([e.version for e in state.log if e.stream == stream and e.granule == g], default=0)
    if s.pc == "home":
        nxt = state._replace(homes=set_tuple(state.homes, g, s.value),
                             home_versions=set_tuple(state.home_versions, g, version))
        yield ("home", set_store(nxt, i, s._replace(pc="lp")))
    elif s.pc == "lp":
        index = max(k for k, e in enumerate(state.log) if e.stream == stream and e.granule == g)
        log = set_tuple(state.log, index, state.log[index]._replace(committed=True))
        nxt = state._replace(log=log, last_committed=set_tuple(state.last_committed, g, s.value),
                             commits=state.commits + 1)
        after = ("publish" if cfg.mvcc else "install") if redo else "hold"
        yield ("lp", set_store(nxt, i, s._replace(pc=after, k=state.commits + 1)))
    elif s.pc == "publish":
        # MVCC: the commit is published; a later writer of the granule may
        # now certify and commit.
        nxt = state._replace(locks=set_tuple(state.locks, g, None))
        yield ("publish", set_store(nxt, i, s._replace(pc="install")))
    elif s.pc == "install":
        if pins_allow(state, s.k):
            nxt = state._replace(homes=set_tuple(state.homes, g, s.value),
                                 home_versions=set_tuple(state.home_versions, g, version))
            yield ("install", set_store(nxt, i, s._replace(pc="hold")))
        if cfg.defers or cfg.mvcc:
            nxt = state
            if p.stamp == "defer":
                birth = nxt.clock
                nxt = nxt._replace(clock=nxt.clock + 1)
            else:
                birth = s.pbirth
            if p.inherit and s.birth is not None:
                # The group takes over the held stream's chunks, and with
                # them the held stream's birth.
                birth = s.birth if birth is None else min(birth, s.birth)
            grp = Group(i, stream, g, s.value, version, s.k, birth, False)
            nxt = nxt._replace(groups=tuple(sorted(nxt.groups + (grp,))))
            nxt = set_store(nxt, i, nxt.stores[i]._replace(pbirth=None))
            for label, after in end_stream(nxt, cfg, i, retire=p.retire_on_defer):
                yield ("defer" + (" " + label if label else ""),
                       set_store(after, i, after.stores[i]._replace(
                           pc="finish" if cfg.mvcc else "retire")))
    elif s.pc == "hold":
        # Register the held stream (once) before the granule unlocks.
        st = s if s.birth is not None else s._replace(birth=state.clock)
        nxt = set_store(state if s.birth is not None else state._replace(clock=state.clock + 1), i, st)
        # The chunks are held or retired now: the commit's group stamp goes.
        if p.hold:
            yield ("continue", set_store(nxt, i, st._replace(pc="retire", pbirth=None)))
        for label, after in end_stream(nxt, cfg, i):
            yield ("end " + label, set_store(after, i, after.stores[i]._replace(pc="retire", pbirth=None)))
    elif s.pc == "finish":
        # MVCC: the snapshot closes after the commit sequence.
        yield ("finish", set_store(state, i, s._replace(pc="retire", snap=None)))
    elif s.pc == "retire":
        nxt = try_retire_queue(state, cfg, i)
        if cfg.mvcc:
            st = nxt.stores[i]
            yield ("retire", set_store(nxt, i, st._replace(pc="idle", granule=None, done=st.done + 1)))
        else:
            yield ("retire", set_store(nxt, i, nxt.stores[i]._replace(pc="unlock")))
    elif s.pc == "unlock":
        nxt = state._replace(locks=set_tuple(state.locks, g, None))
        st = nxt.stores[i]
        yield ("unlock", set_store(nxt, i, st._replace(pc="idle", granule=None, done=st.done + 1)))


def gc_steps(state, cfg):
    for chunk in sorted(state.deferred):
        yield ("retry-chunk", state._replace(
            live_chunks=state.live_chunks - {chunk}, deferred=state.deferred - {chunk}))
    for at, grp in enumerate(state.groups):
        # A drain (any Store's) installs the home unless a newer installed
        # version superseded it, once the pins allow. The group is then
        # complete; its chunks wait for the owner's poll.
        if grp.done or not pins_allow(state, grp.k):
            continue
        nxt = state._replace(groups=set_tuple(state.groups, at, grp._replace(done=True)))
        if grp.version > state.home_versions[grp.granule]:
            nxt = nxt._replace(homes=set_tuple(state.homes, grp.granule, grp.value),
                               home_versions=set_tuple(state.home_versions, grp.granule, grp.version))
        yield ("drain", nxt)


def recover(state, cfg):
    homes = list(state.homes)
    live = [e for e in state.log if e.stream not in state.block_retired]
    for g in range(cfg.granules):
        entries = [e for e in live if e.granule == g]
        if cfg.scheme == "redo":
            committed = [e for e in entries if e.committed]
            if committed:
                newest = max(committed, key=lambda e: e.version)
                if (newest.stream, newest.chunk) in state.live_chunks:
                    homes[g] = newest.after
        else:
            floor = max([e.version for e in entries if e.committed], default=0)
            required = [e for e in entries if not e.committed and e.version > floor]
            if required:
                oldest = min(required, key=lambda e: e.version)
                if (oldest.stream, oldest.chunk) not in state.live_chunks:
                    return Violation("MISSING", f"granule {g}: required undo image of stream {oldest.stream} has no body")
                homes[g] = oldest.before
    for g in range(cfg.granules):
        if homes[g] != state.last_committed[g]:
            return Violation("DURABLE", f"granule {g} recovered {homes[g]}, last committed {state.last_committed[g]}")
    # Reopen restarts the issuer above every live stream.
    next_stream = max([e.stream for e in live] + [0]) + 1
    again = sorted(n for n in state.used if n >= next_stream)
    if again:
        return Violation("NAMES", f"stream {again[0]} issued again after reopen")
    return None


def initial(cfg):
    return State(
        log=(), live_chunks=frozenset(), block_retired=frozenset(),
        homes=tuple(0 for _ in range(cfg.granules)),
        home_versions=tuple(0 for _ in range(cfg.granules)),
        versions=tuple(0 for _ in range(cfg.granules)),
        next_stream=1,
        locks=tuple(None for _ in range(cfg.granules)),
        stores=tuple(Store("idle", None, None, None, 0, (), None, 0) for _ in range(cfg.stores)),
        clock=0, blocked=False, deferred=frozenset(), groups=(), commits=0,
        used=frozenset(), last_committed=tuple(0 for _ in range(cfg.granules)), values=1,
    )


def successors(state, cfg):
    for i in range(cfg.stores):
        yield from store_steps(state, cfg, i)
    yield from gc_steps(state, cfg)
    found = recover(state, cfg)
    if found is not None:
        yield ("crash", found)


def canonical(state, cfg):
    """Stamps matter only by order: renumber them densely. Then one
    representative per permutation of the symmetric stores."""
    stamps = sorted({c for s in state.stores for _, c in s.queue}
                    | {s.birth for s in state.stores if s.birth is not None}
                    | {s.pbirth for s in state.stores if s.pbirth is not None}
                    | {g.birth for g in state.groups if g.birth is not None})
    remap = {old: new for new, old in enumerate(stamps)}
    stores = tuple(
        s._replace(queue=tuple((q, remap[c]) for q, c in s.queue),
                   birth=None if s.birth is None else remap[s.birth],
                   pbirth=None if s.pbirth is None else remap[s.pbirth])
        for s in state.stores)
    groups = tuple(g._replace(birth=None if g.birth is None else remap[g.birth]) for g in state.groups)
    state = state._replace(stores=stores, groups=groups, clock=len(stamps))
    best = None
    for perm in itertools.permutations(range(cfg.stores)):
        old_to_new = {old: new for new, old in enumerate(perm)}
        stores = tuple(state.stores[old] for old in perm)
        locks = tuple(None if o is None else old_to_new[o] for o in state.locks)
        groups = tuple(sorted(g._replace(owner=old_to_new[g.owner]) for g in state.groups))
        key = (repr(stores), repr(locks), repr(groups))
        if best is None or key < best[0]:
            best = (key, stores, locks, groups)
    return state._replace(stores=best[1], locks=best[2], groups=best[3])


@dataclass
class Result:
    states: int
    violation: tuple | None
    max_live_blocks: int
    max_live_chunks: int


def check(cfg, limit=200_000_000, trace=False):
    """Breadth-first search over canonical states, keeping 64-bit
    fingerprints (hash compaction, as TLC's; a collision can only hide
    states). A violation is searched again keeping parents, for its trace."""
    start = canonical(initial(cfg), cfg)
    seen = {hash(start): None} if trace else {hash(start)}
    labels = {}
    queue = deque([start])
    max_blocks = max_chunks = 0
    while queue:
        state = queue.popleft()
        here = hash(state)
        streams = {e.stream for e in state.log} - state.block_retired
        max_blocks = max(max_blocks, len(streams))
        max_chunks = max(max_chunks, len(state.live_chunks))
        for label, nxt in successors(state, cfg):
            if isinstance(nxt, Violation):
                if not trace:
                    return check(cfg, limit, trace=True)
                names = {v: k for k, v in labels.items()}
                path = [label]
                cur = here
                while seen[cur] is not None:
                    prev, lab = divmod(seen[cur], 1024)
                    path.append(names[lab])
                    cur = prev
                return Result(len(seen), (nxt.invariant, nxt.detail, path[::-1]), max_blocks, max_chunks)
            nxt = canonical(nxt, cfg)
            fp = hash(nxt)
            if fp not in seen:
                if trace:
                    seen[fp] = here * 1024 + labels.setdefault(label, len(labels))
                else:
                    seen.add(fp)
                if len(seen) > limit:
                    raise RuntimeError("state limit exceeded")
                queue.append(nxt)
    return Result(len(seen), None, max_blocks, max_chunks)


POLICIES = {
    "held": Policy("held"),
    "per-commit": Policy("per-commit", hold=False),
    "no-take": Policy("no-take", take=False),
    "no-birth": Policy("no-birth", birth_guard=False),
    "no-keep-newest": Policy("no-keep-newest", keep_newest=False),
    "no-block": Policy("no-block", block_guard=False),
    "retire-on-defer": Policy("retire-on-defer", retire_on_defer=True),
    "take-busy": Policy("take-busy", take_busy=True),
    "region-groups": Policy("region-groups", group_guard="region", stamp="defer"),
    "stamp-at-begin": Policy("stamp-at-begin", stamp="begin"),
    "groups-unstamped": Policy("groups-unstamped", group_guard="none"),
    "groups-ignore-drained": Policy("groups-ignore-drained", group_guard="undrained"),
    "groups-own-only": Policy("groups-own-only", group_guard="own"),
    "stamp-after-lp": Policy("stamp-after-lp", stamp="defer"),
    "no-inherit": Policy("no-inherit", inherit=False),
}
# (mode, scheme, policy) -> the invariant it must violate, or None.
EXPECTED = {
    ("lock", "undo", "held"): None, ("lock", "redo", "held"): None,
    ("lock", "undo", "per-commit"): None, ("lock", "redo", "per-commit"): None,
    ("lock", "undo", "no-take"): None, ("lock", "redo", "no-take"): None,
    ("lock", "undo", "no-birth"): None,  # Undo needs no birth guard
    ("lock", "redo", "no-birth"): "DURABLE",
    ("lock", "undo", "no-keep-newest"): "NAMES", ("lock", "redo", "no-keep-newest"): "NAMES",
    ("lock", "undo", "no-block"): "DURABLE",
    ("lock", "redo", "retire-on-defer"): "DURABLE",
    ("lock", "undo", "take-busy"): "MISSING", ("lock", "redo", "take-busy"): "DURABLE",
    ("lock", "redo", "region-groups"): None,
    ("lock", "redo", "stamp-at-begin"): None,
    ("lock", "redo", "groups-unstamped"): "DURABLE",
    ("lock", "redo", "groups-ignore-drained"): "DURABLE",
    ("lock", "redo", "groups-own-only"): "DURABLE",
    ("lock", "redo", "stamp-after-lp"): None,  # the granule is still locked
    ("lock", "redo", "no-inherit"): "DURABLE",
    ("mvcc", "redo", "held"): None,
    ("mvcc", "redo", "region-groups"): None,
    ("mvcc", "redo", "stamp-at-begin"): None,
    # No-keep-newest is a lock-mode control: under MVCC a stream's block is
    # still held by its own group at the owner's last retirement attempt, so
    # within the bound the newest block is never retired.
    ("mvcc", "redo", "retire-on-defer"): "DURABLE",
    ("mvcc", "redo", "groups-unstamped"): "DURABLE",
    ("mvcc", "redo", "groups-ignore-drained"): "DURABLE",
    ("mvcc", "redo", "groups-own-only"): "DURABLE",
    ("mvcc", "redo", "stamp-after-lp"): "DURABLE",
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--schemes", default="undo,redo")
    ap.add_argument("--policies", default=",".join(POLICIES))
    ap.add_argument("--stores", type=int, default=2)
    ap.add_argument("--granules", type=int, default=2)
    ap.add_argument("--transactions", type=int, default=2)
    ap.add_argument("--no-chunk-failures", action="store_true")
    ap.add_argument("--no-defers", action="store_true")
    ap.add_argument("--no-aborts", action="store_true")
    ap.add_argument("--mvcc", action="store_true",
                    help="MVCC Redo order: publish releases the granule, own snapshot pins installs")
    args = ap.parse_args()
    mode = "mvcc" if args.mvcc else "lock"
    print(f"held streams ({mode} mode): stores={args.stores} granules={args.granules} "
          f"transactions/store={args.transactions}, one crash at any state, "
          f"aborts {'off' if args.no_aborts else 'on'}, "
          f"chunk retirement {'never fails' if args.no_chunk_failures else 'may fail'}, "
          f"redo installs {'immediate' if args.no_defers else 'may be deferred'}")
    print(f"{'scheme':6} {'policy':16} {'states':>10} {'blocks':>6} {'chunks':>6}  result  (expected)")
    failures = 0
    for scheme, pname in itertools.product(args.schemes.split(","), args.policies.split(",")):
        if (mode, scheme, pname) not in EXPECTED:
            continue
        cfg = Config(scheme=scheme, policy=POLICIES[pname], stores=args.stores,
                     granules=args.granules, transactions=args.transactions,
                     aborts=not args.no_aborts, chunk_failures=not args.no_chunk_failures,
                     defers=not args.no_defers and scheme == "redo", mvcc=args.mvcc)
        r = check(cfg)
        got = r.violation[0] if r.violation else None
        want = EXPECTED[(mode, scheme, pname)]
        verdict = "ok" if got is None else f"VIOLATES {got}: {r.violation[1]}; trace: {' '.join(r.violation[2])}"
        mark = "as expected" if got == want else f"UNEXPECTED (want {want or 'ok'})"
        failures += got != want
        print(f"{scheme:6} {pname:16} {r.states:>10} {r.max_live_blocks:>6} {r.max_live_chunks:>6}  {verdict}  ({mark})")
        sys.stdout.flush()
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
