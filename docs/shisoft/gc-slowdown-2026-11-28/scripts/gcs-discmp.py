#!/usr/bin/env python3
"""usage: rh-discmp.py BASE WORK REGEX [RAWOUT] (pf-discmp.py + the rehome renames of rh-norm.py) : functions (demangled, hash-stripped) matching REGEX whose
normalized machine code differs (addresses, immediates, the sign of rip-relative displacements, trailing int3/nop padding and symbol hashes erased)."""
import hashlib, re, subprocess, sys, collections
import os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__))); from importlib import import_module; norm = import_module("rh-norm").norm; strip_pad = import_module("rh-norm").strip_pad
def funcs(path):
    p = subprocess.Popen(['objdump', '-d', '--no-show-raw-insn', '-C', path], stdout=subprocess.PIPE, text=True)
    cur = None; body = []; out = collections.defaultdict(list); raw = set()
    head = re.compile(r'^[0-9a-f]+ <(.*)>:$')
    for line in p.stdout:
        m = head.match(line)
        if m:
            if cur is not None: out[cur].append(hashlib.sha1('\n'.join(strip_pad(body)).encode()).hexdigest())
            r0 = re.sub(r'::h[0-9a-f]{16}', '', m.group(1)); raw.add(r0); cur = norm(r0); body = []
            continue
        if cur is None or not line.startswith(' '): continue
        ins = line.split(':', 1)[-1].strip()
        ins = re.sub(r'<.*>$', '<S>', ins); ins = re.sub(r'-?0x[0-9a-f]+\(%rip\)', 'N(%rip)', ins); ins = re.sub(r'0x[0-9a-f]+|\b[0-9a-f]{5,}\b', 'N', ins)
        body.append(ins)
    if cur is not None: out[cur].append(hashlib.sha1('\n'.join(strip_pad(body)).encode()).hexdigest())
    return {k: sorted(v) for k, v in out.items()}, raw
rx = re.compile(sys.argv[3])
(b, rb) = funcs(sys.argv[1]); (w, rw) = funcs(sys.argv[2])
names = sorted(n for n in set(b) | set(w) if rx.search(n))
diff = [n for n in names if b.get(n) != w.get(n)]
print(f'{len(names)} matching functions, {len(diff)} differ')
for n in diff:
    tag = 'only-base' if n not in w else 'only-work' if n not in b else 'changed'
    print(f'{tag:9} {n[:220]}')
if len(sys.argv) > 4:
    with open(sys.argv[4], 'w') as f:
        ob = sorted(n for n in rb - rw if rx.search(n)); ow = sorted(n for n in rw - rb if rx.search(n))
        f.write(f'raw names (hash-stripped, before rh-norm): {len(ob)} only in base, {len(ow)} only in work\n')
        for n in ob: f.write(f'raw-only-base {n[:400]}\n')
        for n in ow: f.write(f'raw-only-work {n[:400]}\n')
