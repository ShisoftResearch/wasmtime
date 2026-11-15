#!/usr/bin/env python3
"""Bounded gate for the implemented segment retention, root reuse (04a7acaabd)
and the cross-segment frame memo.

Safe cases must exhaust with zero queued states. Negative controls and
reachability witnesses must exit 12 with exactly the named invariant violated.
Every invocation writes a fresh evidence/run-NNN with inputs, hashes and logs.
No Cargo, benchmark or production change is performed. No liveness claim.
"""
import hashlib
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
JAVA = os.environ.get('JAVA', 'java')
JAR = Path(os.environ['TLA_JAR'])
SAFETY = ['TypeOK', 'SegmentExcludesGC', 'NoFactsWithoutSegment', 'ReadMemorySafe',
          'ReadIdentityCorrect', 'RootMatchesSlowPath', 'AccessOnlyWhileAdmitted',
          'PollKeepsOnlyAdmitted', 'MemoCurrentIsValid']
CASES = {}


def case(name, fault='None', retain=True, expected=None):
    kind = 'safe' if expected is None else 'witness' if expected.startswith('No') and \
        expected not in ('NoFactsWithoutSegment',) else 'negative'
    invariants = SAFETY + [expected] if kind == 'witness' else [expected] if expected else SAFETY
    CASES[name] = dict(constants=dict(Fault=fault, Retain=retain, Target='none'),
                       kind=kind, expected=expected, invariants=invariants)


case('safe_retain')
case('safe_handoff_baseline', retain=False)
# Defence in depth: within one live segment a slot cannot change owner, so the
# root identity comparison is redundant under this model. Kept in the runtime.
case('safe_root_identity_redundant', fault='SkipRootIdentity')
case('bad_release_before_clear', fault='ReleaseBeforeClear', expected='ReadMemorySafe')
case('bad_gc_ignores_permit', fault='GcIgnoresPermit', expected='ReadMemorySafe')
case('bad_root_match_object_only', fault='MatchObjectOnly', expected='RootMatchesSlowPath')
case('bad_retain_unchecked', fault='RetainUnchecked', expected='PollKeepsOnlyAdmitted')
case('bad_no_read_check', fault='NoReadCheck', expected='AccessOnlyWhileAdmitted')
case('witness_retained_warm_read', expected='NoRetainedWarmRead')
case('witness_read_after_reuse', expected='NoReadAfterReuse')
case('witness_root_hit_after_publish', expected='NoMovedRootHit')
case('witness_closed_poll_fallback_then_reuse', expected='NoClosedPollFallback')
case('witness_root_fallback', expected='NoRootFallback')
# Cross-segment frame memo keyed by the collective generation.
case('safe_memo_bump_gc_only', fault='MemoBumpGcOnly')
case('bad_memo_no_bump', fault='MemoNoBump', expected='ReadMemorySafe')
case('bad_memo_ignores_generation', fault='MemoIgnoresGen', expected='ReadMemorySafe')
case('bad_memo_no_bump_invariant', fault='MemoNoBump', expected='MemoCurrentIsValid')
case('witness_carried_memo_hit', expected='NoCarriedMemoHit')
case('witness_carried_hit_after_reuse', expected='NoCarriedHitAfterReuse')


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def cfg(spec):
    consts = '\n'.join(f' {k} = ' + (('TRUE' if v else 'FALSE') if isinstance(v, bool) else f'"{v}"')
                       for k, v in spec['constants'].items())
    invs = '\n'.join(' ' + i for i in spec['invariants'])
    return f'SPECIFICATION Spec\nCONSTANTS\n{consts}\nCHECK_DEADLOCK FALSE\nINVARIANTS\n{invs}\n'


def run(name, spec, out):
    work = out / 'work' / name
    work.mkdir(parents=True)
    shutil.copy(HERE / 'SegmentRetention.tla', work)
    (work / f'{name}.cfg').write_text(cfg(spec))
    cmd = [JAVA, '-Xmx1024m', '-XX:+UseParallelGC', '-cp', str(JAR), 'tlc2.TLC',
           '-workers', '1', '-deadlock', '-config', f'{name}.cfg', '-metadir', 'states',
           'SegmentRetention.tla']
    t = time.monotonic()
    try:
        p = subprocess.run(cmd, cwd=work, capture_output=True, text=True, timeout=600)
        code, log = p.returncode, p.stdout + p.stderr
    except subprocess.TimeoutExpired as e:
        code, log = 'timeout', (e.stdout or '') + (e.stderr or '')
    elapsed = time.monotonic() - t
    (out / 'logs' / f'{name}.log').write_text(log)
    errors = [l for l in log.splitlines() if l.startswith('Error:')]
    counts = re.findall(r'(\d+) states generated, (\d+) distinct states found, (\d+) states left on queue', log)
    generated, distinct, queued = map(int, counts[-1]) if counts else (None, None, None)
    if spec['kind'] == 'safe':
        ok = code == 0 and not errors and queued == 0 and 'Model checking completed. No error has been found.' in log
    else:
        want = [f'Error: Invariant {spec["expected"]} is violated.', 'Error: The behavior up to this point is:']
        ok = code == 12 and errors == want and 'State 1: <Initial predicate>' in log
    return dict(name=name, kind=spec['kind'], expected=spec['expected'], exit=code, ok=ok,
                errors=errors, generated=generated, distinct=distinct, queued=queued,
                seconds=round(elapsed, 2), log_sha256=sha(out / 'logs' / f'{name}.log'),
                command=cmd)


def main():
    selected = sys.argv[1:] or list(CASES)
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    n = 1 + max([int(p.name.split('-')[1]) for p in evidence.glob('run-*')] or [0])
    out = evidence / f'run-{n:03d}'
    (out / 'logs').mkdir(parents=True)
    (out / 'inputs').mkdir()
    inputs = {}
    for f in ['SegmentRetention.tla', 'check.py', 'README.md']:
        if (HERE / f).exists():
            shutil.copy(HERE / f, out / 'inputs' / f)
            inputs[f] = sha(HERE / f)
    for name in selected:
        (out / 'inputs' / f'{name}.cfg').write_text(cfg(CASES[name]))
    java = subprocess.run([JAVA, '-version'], capture_output=True, text=True).stderr.splitlines()[0]
    with ThreadPoolExecutor(max_workers=int(os.environ.get('PARALLEL', '4'))) as pool:
        results = list(pool.map(lambda c: run(c, CASES[c], out), selected))
    shutil.rmtree(out / 'work')
    for f, h in inputs.items():
        assert sha(HERE / f) == h, f'input changed during run: {f}'
    summary = dict(full_run=selected == list(CASES), java=java, jar_sha256=sha(JAR),
                   inputs=inputs, passed=sum(r['ok'] for r in results), total=len(results),
                   kinds={k: sum(r['kind'] == k for r in results) for k in ('safe', 'negative', 'witness')},
                   safe_distinct_states=sum(r['distinct'] or 0 for r in results if r['kind'] == 'safe'),
                   results=results)
    (out / 'checks.json').write_text(json.dumps(summary, indent=2) + '\n')
    for r in results:
        print(f"{'PASS' if r['ok'] else 'FAIL'} {r['name']:44s} exit={r['exit']} "
              f"distinct={r['distinct']} queued={r['queued']} {r['errors'][:1]}")
    print(f"{out.name}: {summary['passed']}/{summary['total']} expected outcomes; "
          f"safe distinct states {summary['safe_distinct_states']}")
    sys.exit(0 if summary['passed'] == summary['total'] else 1)


if __name__ == '__main__':
    main()
