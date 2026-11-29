#!/usr/bin/env python3
"""usage: la-jitcmp.py BASE.cwasm TIP.cwasm WAT OUT.json

Step 3 (generated guest code). Both files are `Module::serialize()` of the harness's own module (la-build.sh,
la-cov.sh), ELF objects whose text holds every Cranelift-compiled function with a symbol per function
(`wasm[0]::function[N]`, trampolines). Bodies are normalized as in la_common.py (strict). The WAT (the harness
fixture) maps each case export to its defined-function index (definition order; the fixture has no imports).
A case's guest code differs if its function, or any function that is not some other case's export
(trampolines, builtins, shared helpers), differs; OUT lists per case the differing symbols, and all differences.
"""
import json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from la_common import disassemble

b, _ = disassemble(sys.argv[1]); t, _ = disassemble(sys.argv[2])
exports = re.findall(r'^\s*\((?:t?func)\s+(?:\$\S+\s+)?\(export "([^"]+)"\)', open(sys.argv[3]).read(), re.M)
index = {name: i for i, name in enumerate(exports)}
diff = sorted(n for n in set(b) | set(t) if b.get(n, {}).get('strict') != t.get(n, {}).get('strict'))


def fn_index(sym):
    m = re.search(r'function\[(\d+)\]', sym)
    return int(m.group(1)) if m else None


cases = {}
for name, i in index.items():
    own = [s for s in diff if fn_index(s) == i]
    other_case = lambda s: fn_index(s) is not None and fn_index(s) != i and fn_index(s) in index.values()
    shared = [s for s in diff if fn_index(s) is None or (fn_index(s) != i and not other_case(s))]
    # trampolines of this function carry its index too and are counted as its own
    cases[name] = {'index': i, 'changed': own + shared}
json.dump({'base': sys.argv[1], 'tip': sys.argv[2], 'nsym': [len(b), len(t)], 'symbols_base': sorted(b), 'diff': diff,
           'cases': cases}, open(sys.argv[4], 'w'), indent=1)
print(f'{len(b)}/{len(t)} guest symbols, {len(diff)} differ: {diff[:12]}')
