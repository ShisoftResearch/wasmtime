"""la_common.py: shared helpers of the layout-attribution tools (docs/shisoft/2026-11-28-layout-attribution.md).

Disassembly parsing and normalization. Successor of rh-discmp.py/rh-norm.py and n1f-discmp.py:
- those erased every immediate and every call target (`<sym>` -> `<S>`), so a call to a *different*
  function, or a constant that changed (a field offset, a size, a folded flag), compared equal;
- here a body is normalized at two levels:
  * strict: run addresses, rip-relative displacements, objdump's `# addr <sym>` comments and trailing or
    interior nop/int3 padding are erased; direct call/jump targets keep their callee name (hash-stripped,
    renamed); jumps inside the function keep their offset (identical code has identical offsets);
    every other immediate and displacement is kept;
  * loose: strict + every hex literal erased (the rh-discmp level).
  A function that differs strictly but not loosely differs only in constants ("imm-only").
- names are demangled (c++filt; rustc 1.100 emits v0 mangling), `::h<16 hex>` hashes and v0 crate
  disambiguators `[hex]` stripped, then an optional
  rename table (regex, replacement) is applied, so moved/renamed functions can be matched.
Each name maps to a sorted multiset of body hashes (generic instances share a demangled name).
"""
import collections, gzip, hashlib, json, re, subprocess

HASH = re.compile(r'::h[0-9a-f]{16}')
HEAD = re.compile(r'^([0-9a-f]+) <(.*)>:$')
PAD = re.compile(r'^(int3|(data16 |cs |ds )*nop[lwq]?\b.*|xchg +%ax,%ax)$')
TARGET = re.compile(r'^(?P<op>(?:notrack |bnd )?(?:call|jmp|j[a-z]+|loop[a-z]*|xbegin)[a-z]*)\s+(?P<addr>[0-9a-f]+) <(?P<sym>[^>]*)>$')
RIPC = re.compile(r'\s*#\s*(0x)?[0-9a-f]+( <[^>]*>)?$')


def load_renames(path):
    """Rename table: one `regex<TAB>replacement` per line, # comments. Applied in order to hash-stripped names."""
    out = []
    if not path:
        return out
    for line in open(path):
        line = line.rstrip('\n')
        if not line or line.startswith('#'):
            continue
        a, b = line.split('\t', 1)
        out.append((re.compile(a), b))
    return out


# a v0 crate disambiguator is up to 16 hex digits; requiring a letter or >= 8 digits keeps `wasm[0]::function[5]`
CRATE_DIS = re.compile(r'\[(?:[0-9a-f]*[a-f][0-9a-f]*|[0-9]{8,16})\]')
LLVM_SUFFIX = re.compile(r'( \()?\.llvm\.\d+\)?$')  # local symbols promoted by LLVM carry a per-build hash


def norm_name(n, renames=()):
    """Demangled name -> comparable name: legacy `::h<hash>` and v0 crate disambiguators `crate[hex]` (they
    depend on the build path and flags, so they differ between two trees of the same code) dropped, renames applied."""
    n = LLVM_SUFFIX.sub('', CRATE_DIS.sub('', HASH.sub('', n)))
    for rx, rep in renames:
        n = rx.sub(rep, n)
    return n


def demangle_all(names):
    """Demangle a list of symbols with one c++filt process (binutils demangles legacy and v0 Rust)."""
    names = list(names)
    if not names:
        return {}
    p = subprocess.run(['c++filt'], input='\n'.join(names) + '\n', capture_output=True, text=True, check=True)
    out = p.stdout.split('\n')
    return dict(zip(names, out[:len(names)]))


def norm_ins(ins, self_name, renames, loose, dm=None):
    """One objdump instruction (no address/raw bytes) -> normalized text, and the direct callee (or None).
    dm maps mangled symbol names to demangled ones (objdump prints call targets mangled)."""
    ins = re.sub(r'\s+', ' ', ins.strip())
    callee = None
    m = TARGET.match(ins)
    if m:
        sym = m.group('sym'); op = m.group('op')
        base, _, off = sym.partition('+')
        b = norm_name(dm.get(base, base) if dm else base, renames)
        if base == self_name or b == self_norm(self_name, renames, dm):
            ins = f'{op} <.+{off or "0x0"}>'
        else:
            ins = f'{op} <{b}{"+?" if off else ""}>'
            if not off:
                callee = b
    else:
        ins = RIPC.sub('', ins)
        ins = re.sub(r'-?0x[0-9a-f]+\(%rip\)', 'N(%rip)', ins)
    if loose:
        ins = re.sub(r'<\.\+0x[0-9a-f]+>', '<.+N>', ins)
        ins = re.sub(r'(?<![<\w])-?0x[0-9a-f]+|\$-?[0-9]+\b', 'N', ins)
    return ins, callee


def disassemble(path, renames=(), keep_bodies=None):
    """Parse `objdump -d` of PATH. Returns dict norm_name -> {'strict': [sha1...], 'loose': [...], 'callees': set,
    'mangled': [...], 'ninsn': [...]} and, if keep_bodies is a callable(name)->bool, the strict bodies of those."""
    p = subprocess.Popen(['objdump', '-d', '--no-show-raw-insn', '-w', path], stdout=subprocess.PIPE, text=True, bufsize=1 << 20)
    raw = []  # (mangled, [instr lines])
    cur = None; body = []
    for line in p.stdout:
        if line and line[0] != ' ' and line[0] != '\t':
            m = HEAD.match(line.rstrip('\n'))
            if m:
                if cur is not None:
                    raw.append((cur, body))
                cur = m.group(2); body = []
            continue
        if cur is None:
            continue
        parts = line.rstrip('\n').split('\t')
        if len(parts) < 2:
            continue
        ins = parts[-1].strip()
        if ins and not ins.startswith('(bad)'):
            body.append(ins)
    if cur is not None:
        raw.append((cur, body))
    p.wait()
    syms = {m for m, _ in raw}
    for _, lines in raw:
        for ins in lines:
            t = TARGET.match(re.sub(r'\s+', ' ', ins.strip()))
            if t:
                syms.add(t.group('sym').partition('+')[0])
    dm = demangle_all(sorted(syms))
    out = {}
    bodies = {}
    for mangled, lines in raw:
        demangled = dm.get(mangled, mangled)
        name = norm_name(demangled, renames)
        sb = []; lb = []; callees = set()
        for ins in lines:
            s, c = norm_ins(ins, mangled, renames, False, dm)
            l, _ = norm_ins(ins, mangled, renames, True, dm)
            if c:
                callees.add(c)
            sb.append(s); lb.append(l)
        # trailing padding goes, interior nop runs collapse to one token
        while sb and PAD.match(sb[-1]):
            sb.pop(); lb.pop()
        sb = collapse_nops(sb); lb = collapse_nops(lb)
        e = out.setdefault(name, {'strict': [], 'loose': [], 'callees': set(), 'mangled': [], 'ninsn': []})
        e['strict'].append(hashlib.sha1('\n'.join(sb).encode()).hexdigest())
        e['loose'].append(hashlib.sha1('\n'.join(lb).encode()).hexdigest())
        e['callees'] |= callees
        e['mangled'].append(mangled)
        e['ninsn'].append(len(sb))
        if keep_bodies and keep_bodies(name):
            bodies.setdefault(name, []).append(sb)
    for e in out.values():
        order = sorted(range(len(e['strict'])), key=lambda i: (e['strict'][i], e['loose'][i]))
        for k in ('strict', 'loose', 'mangled', 'ninsn'):
            e[k] = [e[k][i] for i in order]
    return out, bodies


_SELF = {}


def self_norm(n, renames, dm):
    if n not in _SELF:
        _SELF[n] = norm_name(dm.get(n, n) if dm else n, renames)
    return _SELF[n]


def collapse_nops(b):
    o = []
    for x in b:
        if PAD.match(x):
            if o and o[-1] == 'NOP':
                continue
            o.append('NOP')
        else:
            o.append(x)
    return o


def save_json(path, obj):
    op = gzip.open if path.endswith('.gz') else open
    with op(path, 'wt') as f:
        json.dump(obj, f, default=lambda x: sorted(x) if isinstance(x, set) else str(x))


def load_json(path):
    op = gzip.open if path.endswith('.gz') else open
    with op(path, 'rt') as f:
        return json.load(f)


def strip_generics(n):
    """Drop generic argument lists (`Foo<..>`, turbofish `::<..>`), keep qualified paths `<A as B>`."""
    out = []; i = 0; L = len(n)
    while i < L:
        ch = n[i]
        if ch == '<' and out and (out[-1][-1:].isalnum() or out[-1][-1:] in '_:'):
            depth = 0
            while i < L:
                if n[i] == '<': depth += 1
                elif n[i] == '>' and not (i > 0 and n[i - 1] == '-'):
                    depth -= 1
                    if depth == 0: break
                i += 1
            i += 1
            if len(out) >= 2 and out[-1] == ':' and out[-2] == ':':
                del out[-2:]
            continue
        out.append(ch); i += 1
    return ''.join(out)


def coarse(n):
    """Mangling-independent key of a demangled Rust name, to map coverage functions (rustc forces v0 mangling with
    -C instrument-coverage) to release symbols (legacy mangling): crate disambiguators `[hex]` and `::h<hash>`
    dropped, closures/constants/shims unified, generic arguments dropped, `<Type>::item` -> `Type::item`.
    Coarse by design: every instance of a generic function shares a key (a hot instance makes the key hot)."""
    n = CRATE_DIS.sub('', HASH.sub('', n))
    n = re.sub(r'\{\{closure\}\}|\{closure#\d+\}', '{closure}', n)
    n = re.sub(r'\{\{constant\}\}|\{constant#\d+\}', '{constant}', n)
    n = re.sub(r'\{shim:[^}]*\}', '{shim}', n)
    n = re.sub(r'\{K#\d+\}', '{K}', n)
    n = strip_generics(n)
    prev = None
    while prev != n:
        prev = n
        n = re.sub(r'<([^<>]*?)>::', lambda m: (m.group(1) + '::') if ' as ' not in m.group(1) else m.group(0), n)
    n = re.sub(r'\s+', ' ', n).strip()
    return n
