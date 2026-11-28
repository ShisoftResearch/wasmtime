#!/usr/bin/env python3
"""rr-disfns.py BASE WORK OUTDIR REGEX...: normalized disassembly (addresses and immediates erased, call/jump
targets kept as hash-stripped symbol names) of every function whose demangled, hash-stripped name matches one of
the REGEXes (search), in both binaries; writes OUTDIR/<i>.{base,work} and prints, per function, whether the
normalized body differs, the instruction counts, and the calls added or removed."""
import collections, os, re, subprocess, sys
def bodies(path, rxs):
    p = subprocess.Popen(['objdump', '-d', '--no-show-raw-insn', '-C', path], stdout=subprocess.PIPE, text=True)
    head = re.compile(r'^[0-9a-f]+ <(.*)>:$'); out = collections.defaultdict(list); cur = None
    for line in p.stdout:
        m = head.match(line)
        if m:
            name = re.sub(r'\.llvm\.\d+', '', re.sub(r'::h[0-9a-f]{16}', '', m.group(1)))
            cur = name if any(r.search(name) for r in rxs) else None
            if cur is not None: out[cur].append([])
            continue
        if cur is None or not line.startswith(' '): continue
        ins = line.split(':', 1)[-1].strip()
        sym = re.search(r'<(.*)>$', ins)
        s = re.sub(r'::h[0-9a-f]{16}', '', sym.group(1)) if sym else ''
        s = re.sub(r'\+0x[0-9a-f]+$', '+N', s)
        # Anonymous constants and LLVM's per-module suffixes are renumbered by any change to the crate.
        s = re.sub(r'anon\.[0-9a-f]+\.\d+', 'anon', s); s = re.sub(r'\.llvm\.\d+', '', s)
        ins = re.sub(r'<.*>$', f'<{s}>', ins); ins = re.sub(r'-?0x[0-9a-f]+\(%rip\)', 'N(%rip)', ins)
        ins = re.sub(r'\b[0-9a-f]{5,}\b(?= <)', 'A', ins); ins = re.sub(r'0x[0-9a-f]+', 'N', ins)
        if ins in ('int3', 'nop') or ins.startswith('nop'): continue
        out[cur][-1].append(ins)
    return out
base, work, outdir = sys.argv[1], sys.argv[2], sys.argv[3]
rxs = [re.compile(r) for r in sys.argv[4:]]
os.makedirs(outdir, exist_ok=True)
b, w = bodies(base, rxs), bodies(work, rxs)
for i, n in enumerate(sorted(set(b) | set(w))):
    bb, ww = b.get(n, []), w.get(n, [])
    same = sorted(map(tuple, bb)) == sorted(map(tuple, ww))
    calls = lambda bs: collections.Counter(x.split('<', 1)[1] for body in bs for x in body if x.startswith(('call', 'jmp')) and '<' in x and '+N' not in x)
    cb, cw = calls(bb), calls(ww)
    add = cw - cb; rem = cb - cw
    print(f"[{i}] {'same' if same else 'DIFF'} copies {len(bb)}/{len(ww)} insns {sum(map(len,bb))}/{sum(map(len,ww))} :: {n[:200]}")
    for c, k in add.items(): print(f"      + call/jmp {c[:160]} x{k}")
    for c, k in rem.items(): print(f"      - call/jmp {c[:160]} x{k}")
    with open(f'{outdir}/{i}.base', 'w') as f: f.write('\n\n'.join('\n'.join(x) for x in bb))
    with open(f'{outdir}/{i}.work', 'w') as f: f.write('\n\n'.join('\n'.join(x) for x in ww))
