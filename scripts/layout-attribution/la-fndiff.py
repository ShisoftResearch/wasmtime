#!/usr/bin/env python3
"""usage: la-fndiff.py DISCMP.json.gz REGEX [--diff] [--max N]

For each differing function (la-discmp.py output) whose normalized name matches REGEX: status, instruction counts,
direct calls, indirect calls (`call *`), stack-frame size (`sub $N,%rsp`), and the direct callees only one side
has (a callee that appears = lost inlining or a new out-of-line call; one that disappears = newly inlined).
--diff prints the unified diff of the strict normalized bodies (first instance of each side).
"""
import argparse, difflib, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from la_common import load_json


def metrics(body):
    calls = sum(1 for x in body if re.match(r'(notrack |bnd )?call[a-z]* <', x))
    ind = sum(1 for x in body if re.match(r'(notrack |bnd )?call[a-z]* \*', x))
    tail = sum(1 for x in body if re.match(r'jmp <(?!\.)', x))
    frame = [x for x in body if re.match(r'sub \$0x[0-9a-f]+,%rsp', x)]
    return {'insn': len(body), 'calls': calls, 'indirect': ind, 'tailjmp': tail, 'frame': frame[0].split()[1][:-5] if frame else '-'}


def summary(d):
    out = []
    for side in ('base', 'tip'):
        s = d.get(side)
        if s and s.get('bodies'):
            out.append((side, [metrics(b) for b in s['bodies']], set(s['callees'])))
    return out


if __name__ == '__main__':
    ap = argparse.ArgumentParser(); ap.add_argument('dis'); ap.add_argument('regex'); ap.add_argument('--diff', action='store_true')
    ap.add_argument('--max', type=int, default=40); a = ap.parse_args()
    D = load_json(a.dis)['diff']; rx = re.compile(a.regex); n = 0
    for name, d in sorted(D.items()):
        if not rx.search(name) or d['status'] == 'renamed':
            continue
        n += 1
        if n > a.max:
            print('...'); break
        print(f"== {d['status']}{' (imm-only)' if d.get('imm_only') else ''} {name[:300]}")
        s = summary(d)
        for side, ms, _ in s:
            print(f'   {side}: ' + '; '.join(f"insn {m['insn']} calls {m['calls']} indirect {m['indirect']} tailjmp {m['tailjmp']} frame {m['frame']}" for m in ms))
        if len(s) == 2:
            gone = sorted(s[0][2] - s[1][2]); new = sorted(s[1][2] - s[0][2])
            for c in new: print(f'   + callee {c[:200]}')
            for c in gone: print(f'   - callee {c[:200]}')
            if a.diff:
                for line in difflib.unified_diff(d['base']['bodies'][0], d['tip']['bodies'][0], 'base', 'tip', lineterm='', n=2):
                    print('   ' + line)
