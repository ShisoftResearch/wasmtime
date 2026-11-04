#!/usr/bin/env python3
"""Exhaustive five-object graph oracle; stdlib only, independent BFS reachability.

This checks the bounded logical protocol, not Rust. Application histories are
computed from their finite script, independently of the collector's marks.
"""

import argparse
from collections import deque
from dataclasses import dataclass, replace
import hashlib
import json
from pathlib import Path


A, B, X, V, D = range(1, 6)
OBJECTS = frozenset(range(1, 6))
ALLOCATED_E = frozenset((A, B, X, D))
BIRTH_CUT = 6
EMPTY = frozenset()


def reachable(graph, roots):
    """Worklist graph search, rather than the TLA five-fold expansion."""
    seen, todo = set(), list(roots)
    while todo:
        node = todo.pop()
        if node in seen:
            continue
        seen.add(node)
        target = graph[node - 1][0]
        if target:
            todo.append(target)
    return frozenset(seen)


def graph(kind, step):
    bodies = [(0, 1, 0) for _ in OBJECTS]  # next, version, payload
    bodies[V - 1] = (0, 0, 0)             # not persistent at E
    if kind != 'handoff':
        bodies[A - 1] = (X, 1, 0)
        if step >= 1:
            bodies[A - 1] = (0, 2, 1)
            bodies[B - 1] = (X, 2, 0)
    if kind == 'move' and step >= 2:
        bodies[A - 1] = (0, step + 1, step)
    if kind == 'handoff' and step == 3:
        bodies[A - 1] = (0, 2, 1)
    if kind == 'promotion' and step >= 2:
        bodies[V - 1] = (X, 1, 0)
    return tuple(bodies)


def root_classes(kind, step, abandoned=False):
    runtime, persistent, host, bridge = {A}, {B}, set(), set()
    if kind == 'handoff':
        if step < 2:
            host.add(X)
        if step >= 1:
            persistent.add(X)
    if kind == 'promotion':
        if step < 2:
            bridge.add(X)
        elif step == 2:
            host.add(V)
        else:
            persistent.add(V)
    if abandoned:
        runtime, host, bridge = set(), set(), set()
    return tuple(frozenset(r) for r in (runtime, persistent, host, bridge))


def roots(kind, step, abandoned=False):
    return frozenset().union(*root_classes(kind, step, abandoned))


def publications(kind, step):
    if kind == 'handoff':
        return frozenset((A,)) if step == 3 else EMPTY
    return (frozenset((A, B, V)) if kind == 'promotion' and step >= 2
            else frozenset((A, B)) if step else EMPTY)


def allocated(kind, step):
    return ALLOCATED_E | ({V} if kind == 'promotion' and step >= 2 else EMPTY)


@dataclass(frozen=True)
class State:
    kind: str
    step: int = 0
    mode: str = 'capture'
    marked: frozenset = EMPTY
    scanned: frozenset = EMPTY
    work_marked: frozenset = EMPTY
    work_scanned: frozenset = EMPTY
    journal_marked: frozenset = EMPTY
    journal_scanned: frozenset = EMPTY
    crashes: int = 0
    recovered: int = 0
    lost_reply: bool = False
    recovered_split: bool = False
    abandoned: bool = False
    lost_poste: bool = False
    read: bool = False
    finalized: bool = False
    keep: frozenset = EMPTY
    freed: frozenset = EMPTY
    winners: tuple = ()
    done: bool = False
    event: str = 'Init'


def protected_publications(s):
    return EMPTY if s.lost_poste else publications(s.kind, s.step)


def successors(s, fault, max_crashes, crash_scope):
    def emit(event, **updates):
        return replace(s, event=event, **updates)

    if s.mode == 'capture':
        r = roots(s.kind, 0)
        yield emit('Capture', mode='ready', marked=r, work_marked=r, journal_marked=r)
        return

    if s.mode not in ('capture', 'recovery') and not s.finalized and not s.abandoned:
        if s.step < 3:
            event = {'move': ('MoveCommit', 'PayloadCommit', 'PayloadCommit'),
                     'handoff': ('AdmitHostRoot', 'ReleaseHost', 'PayloadCommit'),
                     'promotion': ('MoveCommit', 'Promote', 'AdmitPromotedRoot')}[s.kind][s.step]
            yield emit(event, step=s.step + 1)
        if not s.read and X in reachable(graph(s.kind, s.step), roots(s.kind, s.step)):
            after = emit('Read', read=True)
            # Typed reads change no publication, root inventory or GC marks.
            assert after.marked == s.marked and after.work_marked == s.work_marked
            assert publications(after.kind, after.step) == publications(s.kind, s.step)
            yield after

    if s.mode == 'ready' and not s.finalized:
        for node in sorted(s.work_marked - s.work_scanned):
            view = graph(s.kind, s.step if fault == 'latest' else 0)
            target = view[node - 1][0]
            yield emit({A: 'ScanA', B: 'ScanB', X: 'ScanX'}.get(node, 'ScanOther'),
                       mode='prepared', work_marked=s.work_marked | ({target} if target else EMPTY),
                       work_scanned=s.work_scanned | {node})
        if (s.step == 3 or s.abandoned) and s.marked == s.scanned:
            post = protected_publications(s)
            if fault == 'birth-only':
                post = frozenset(o for o in post if o in ALLOCATED_E or o >= BIRTH_CUT)
            keep = s.marked | post
            current, old = graph(s.kind, s.step), graph(s.kind, 0)
            winners = tuple(old[o-1] if o in keep and o in ALLOCATED_E and
                            (fault == 'stale-copy' or current[o-1][1] == old[o-1][1])
                            else current[o-1] for o in sorted(OBJECTS))
            yield emit('Finalize', finalized=True, keep=keep, winners=winners)
    if s.mode == 'prepared':
        yield emit('CommitBatch', mode='committed',
                   marked=s.marked if fault == 'split-checkpoint' else s.work_marked,
                   scanned=s.work_scanned,
                   journal_marked=s.work_marked, journal_scanned=s.work_scanned)
    if s.mode == 'committed':
        yield emit('Ack', mode='ready', work_marked=s.marked, work_scanned=s.scanned)
    if s.mode in ('prepared', 'committed') and s.crashes < max_crashes:
        yield emit('ProcessCrash' if crash_scope == 'process' else 'Crash',
                   mode='recovery', work_marked=EMPTY, work_scanned=EMPTY,
                   crashes=s.crashes + 1, lost_reply=s.lost_reply or s.mode == 'committed',
                   abandoned=s.abandoned or crash_scope == 'process',
                   lost_poste=s.lost_poste or fault == 'lost-poste')
    if s.mode == 'recovery':
        yield emit('Recover', mode='ready', work_marked=s.marked, work_scanned=s.scanned,
                   recovered=s.recovered + 1, recovered_split=s.recovered_split or
                   (s.marked, s.scanned) != (s.journal_marked, s.journal_scanned))
    if s.mode == 'ready' and s.finalized:
        candidates = allocated(s.kind, s.step) - s.keep - s.freed
        for node in sorted(candidates):
            yield emit({X: 'SweepX', V: 'SweepV', D: 'SweepD'}.get(node, 'SweepOther'),
                       freed=s.freed | {node})
        if not candidates and not s.done:
            yield emit('Finish', done=True)


def observations(s):
    current_graph = graph(s.kind, s.step)
    current = reachable(current_graph, roots(s.kind, s.step, s.abandoned))
    base = reachable(graph(s.kind, 0), roots(s.kind, 0))
    post = protected_publications(s)
    closed = s.mode == 'capture' or current <= base | post
    closure = s.scanned <= s.marked and all(
        not graph(s.kind, 0)[o-1][0] or graph(s.kind, 0)[o-1][0] in s.marked
        for o in s.scanned)
    checkpoint = (s.marked, s.scanned) == (s.journal_marked, s.journal_scanned)
    checkpoint &= s.mode != 'ready' or (s.marked, s.scanned) == (s.work_marked, s.work_scanned)
    live = not current & s.freed
    newest = not s.finalized or all(s.winners[o-1] == current_graph[o-1]
                                   for o in allocated(s.kind, s.step) - s.freed)
    promotion = (s.kind == 'promotion' and s.done and s.read and s.crashes == 2
                 and s.recovered == 2 and s.lost_reply and V in s.keep and X in s.marked
                 and V in post and V < BIRTH_CUT and D in s.freed)
    host = (s.kind == 'handoff' and s.done and s.read and s.recovered == 1
            and s.lost_reply and X in s.keep and X not in post and D in s.freed)
    runtime, persistent, host_roots, bridge = root_classes(s.kind, s.step, s.abandoned)
    process_roots = not s.abandoned or not (runtime | host_roots | bridge)
    process_durable = not s.abandoned or post == publications(s.kind, s.step)
    return {'ClosedReferenceContainment': closed, 'CheckpointClosure': closure,
            'CommittedRecovery': checkpoint, 'TraceComplete': not s.finalized or base <= s.marked,
            'LiveSafety': live, 'RecoveredLiveSafety': not s.recovered_split or live,
            'NoStaleOverwrite': newest, 'NoPromotionWitness': not promotion,
            'NoHostWitness': not host, 'ProcessRootsCleared': process_roots,
            'ProcessDurableState': process_durable}


def trace_to(s, parents):
    path = []
    while s is not None:
        path.append(s)
        s = parents[s]
    return list(reversed(path))


def is_subsequence(expected, events):
    remaining = iter(events)
    return all(any(event == want for event in remaining) for want in expected)


def explore(case):
    kinds = ('move', 'handoff', 'promotion') if case['scenario'] == 'all' else (case['scenario'],)
    initial = [State(k) for k in kinds]
    queue, parents, adjacency = deque(initial), dict.fromkeys(initial), {}
    witness, failed, edges = None, {}, 0
    safety = ('ClosedReferenceContainment', 'CheckpointClosure', 'CommittedRecovery',
              'TraceComplete', 'LiveSafety', 'NoStaleOverwrite',
              'ProcessRootsCleared', 'ProcessDurableState')
    process_witnesses = {}
    while queue:
        s = queue.popleft()
        values = observations(s)
        checks = safety if case['expect'] == 'pass' or case['name'].startswith('Witness') else (case['invariant'],)
        for name in checks:
            if not values[name]:
                failed.setdefault(name, s)
        if case['invariant'] and not values[case['invariant']] and witness is None:
            witness = s
        if s.done and s.abandoned and s.recovered:
            label = ('abandoned-host-script' if s.kind == 'handoff' and s.step == 0 else
                     'abandoned-bridge-script' if s.kind == 'promotion' and s.step == 0 else
                     'durable-promoted-root' if s.kind == 'promotion' and s.step == 3
                     and V in s.keep else None)
            if label:
                process_witnesses.setdefault(label, s)
        after = list(successors(s, case['fault'], case['max_crashes'], case['crash_scope']))
        adjacency[s] = after
        edges += len(after)
        for node in after:
            if s.abandoned:
                # The deterministic script position projects the TLA atCrash
                # history: no further application body/root publication step.
                assert node.step == s.step
                assert graph(node.kind, node.step) == graph(s.kind, s.step)
                assert root_classes(node.kind, node.step, True)[1] == root_classes(s.kind, s.step, True)[1]
                assert protected_publications(node) == protected_publications(s)
            if node not in parents:
                parents[node] = s
                queue.append(node)

    # With stuttering omitted, the bounded safe graph must be a DAG whose sinks
    # are completed cycles. Finite writers/crashes and weak fairness of GC and
    # Application then rule out an infinite nonterminal stuttering suffix.
    indegree = dict.fromkeys(parents, 0)
    for after in adjacency.values():
        for node in after:
            indegree[node] += 1
    ready = deque(s for s, count in indegree.items() if count == 0)
    removed = 0
    while ready:
        s = ready.popleft()
        removed += 1
        for node in adjacency[s]:
            indegree[node] -= 1
            if indegree[node] == 0:
                ready.append(node)
    sinks = [s for s, after in adjacency.items() if not after]
    progress = (removed == len(parents) and bool(sinks)
                and all(s.done and D in s.freed for s in sinks))
    path = trace_to(witness, parents) if witness else []
    events = [s.event for s in path]
    matched = (not failed and progress) if case['expect'] == 'pass' else (
        witness is not None and is_subsequence(case['trace_subsequence'], events)
        and (not failed if case['name'].startswith('Witness') else set(failed) == {case['invariant']}))
    if case['name'] == 'WholeProcessSafe':
        matched &= set(process_witnesses) == {
            'abandoned-host-script', 'abandoned-bridge-script', 'durable-promoted-root'}
    # Faults and witnesses must really be reachable through ordinary actions.
    return {'name': case['name'], 'matched': matched, 'states': len(parents), 'edges': edges,
            'terminal_states': len(sinks), 'finite_progress': progress,
            'failed_invariants': sorted(failed), 'expected_invariant': case['invariant'],
            'witness_events': events, 'witness': [summarize(s) for s in path],
            'process_witnesses': {name: [summarize(n) for n in trace_to(node, parents)]
                                  for name, node in sorted(process_witnesses.items())}}


def summarize(s):
    return {'event': s.event, 'kind': s.kind, 'step': s.step, 'mode': s.mode,
            'app': graph(s.kind, s.step),
            'root_classes': [sorted(r) for r in root_classes(s.kind, s.step, s.abandoned)],
            'published': sorted(protected_publications(s)),
            'publication_history': sorted(publications(s.kind, s.step)), 'marked': sorted(s.marked),
            'next_id_cut': BIRTH_CUT,
            'scanned': sorted(s.scanned), 'keep': sorted(s.keep), 'freed': sorted(s.freed),
            'crashes': s.crashes, 'recovered': s.recovered, 'abandoned': s.abandoned}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--manifest', type=Path, default=Path(__file__).with_name('checks.json'))
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--check', action='append')
    args = parser.parse_args()
    cases = json.loads(args.manifest.read_bytes())
    if args.check and set(args.check) - {c['name'] for c in cases}:
        parser.error('unknown check name')
    results = [explore(c) for c in cases if not args.check or c['name'] in args.check]
    report = {'matched': bool(results) and all(c['matched'] for c in results),
              'oracle_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              'manifest_sha256': hashlib.sha256(args.manifest.read_bytes()).hexdigest(),
              'checks': results}
    args.output.write_text(json.dumps(report, indent=2) + '\n')
    for result in results:
        print(f"{'PASS' if result['matched'] else 'FAIL'} oracle {result['name']}: {result['states']} states")
    return int(not report['matched'])


if __name__ == '__main__':
    raise SystemExit(main())
