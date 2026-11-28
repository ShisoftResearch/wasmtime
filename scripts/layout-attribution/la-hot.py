#!/usr/bin/env python3
"""usage: la-hot.py SMALL.profdata BIG.profdata OUT.json [--renames FILE]

Step 2 (executed code). Reads both coverage profiles with `llvm-profdata show --all-functions --counts`
(the per-function counters that `llvm-cov export` reports as function counts, without its multi-GB JSON; see
the doc for the cross-check against llvm-cov export) and classifies every instrumented function:
  hot      its counter sum grows from the SMALL to the BIG run (it runs inside the measured transactions)
  process  nonzero in BIG but not growing (setup, compile, warmup, validation)
  cold     instrumented, never executed
Names: mangled (the profile name, `file;` prefix of internal symbols dropped; rustc forces v0 mangling with
-C instrument-coverage; rustc 1.100 release builds use v0 as well, so normalized names usually match exactly), demangled+renamed, and the mangling-independent
`key` of la_common.coarse(); `fine` maps each normalized name, `names` each coarse key, to its highest class
(hot > process > cold). The profile must
be merged without -sparse, so that instrumented functions that never ran are present as cold.
Coverage counters are inserted before inlining, so an executed function counts even where it is inlined; a
release symbol that la-discmp.py reports changed is on the path iff its normalized name is hot here (the
release body executes only when the function executes), with the uninstrumented closure in la-verdict.py.
"""
import sys, os, re, subprocess, argparse
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from la_common import demangle_all, norm_name, load_renames, save_json, coarse
TB = os.path.expanduser('~/.rustup/toolchains/1.100-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin')


def sums(path):
    p = subprocess.Popen([f'{TB}/llvm-profdata', 'show', '--all-functions', '--counts', path], stdout=subprocess.PIPE,
                         text=True, bufsize=1 << 20)
    out = {}; cur = None
    for line in p.stdout:
        if line.startswith('  ') and not line.startswith('   ') and line.rstrip().endswith(':'):
            cur = line.strip()[:-1].split(';')[-1]; out.setdefault(cur, 0); continue
        s = line.strip()
        if cur is None: continue
        if s.startswith('Block counts:'):
            out[cur] += sum(int(x) for x in re.findall(r'\d+', s.split(':', 1)[1]))
        elif s.startswith('Function count:'):
            out[cur] += int(s.split(':')[1])
    p.wait()
    return out


ap = argparse.ArgumentParser(); ap.add_argument('small'); ap.add_argument('big'); ap.add_argument('out')
ap.add_argument('--renames'); a = ap.parse_args()
s, b = sums(a.small), sums(a.big)
dm = demangle_all(sorted(set(s) | set(b))); ren = load_renames(a.renames)
fn = {}
for m in set(s) | set(b):
    x, y = s.get(m, 0), b.get(m, 0)
    cls = 'hot' if y > x else 'process' if y > 0 else 'cold'
    nm = norm_name(dm.get(m, m), ren)
    fn[m] = {'name': nm, 'key': coarse(nm), 'small': x, 'big': y, 'class': cls}
names = {}
rank = {'cold': 0, 'process': 1, 'hot': 2}
for m, e in fn.items():
    if rank[e['class']] >= rank.get(names.get(e['key'], 'cold'), 0):
        names[e['key']] = e['class']
fine = {}
for m, e in fn.items():
    if rank[e['class']] >= rank.get(fine.get(e['name'], 'cold'), 0):
        fine[e['name']] = e['class']
save_json(a.out, {'small': a.small, 'big': a.big, 'functions': fn, 'names': names, 'fine': fine})
c = {k: sum(1 for v in names.values() if v == k) for k in rank}
print(f'{len(fn)} instrumented symbols, {len(names)} names: {c}')
