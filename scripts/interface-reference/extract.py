#!/usr/bin/env python3
# Part of scripts/interface-reference: see build.sh.
"""Extract component traits (doc, supertraits, items with full signatures and docs) and their impls.

usage: extract.py <runtime-src-dir> <traits,comma,separated> <out.json>

out.json: "traits" (file, line, head, doc, attrs, items) and "impls" (type, file,
line, cfg) feed the page; the graph facts below feed gen_graphs.py and are read
from code only: per impl "head", "test" (test-only: a test file, a cfg(test)
module or attribute), "conds" (cfg conditions of the impl, its cfg_select arm
and the `mod` declarations leading to its file), "bounds" (impl generic bounds),
"blanket", and "macro"/"expanded" for macro_rules impls; "aliases" (every
`type Selected* = ...` with its cfg_select arm); "extra_traits" (traits the
listed traits name that this reference does not list); "impl_types" (the
production implementing types with their docs, fields and impl members, and the
`Selected*` aliases' docs: see impl_types.py; it feeds gen_impl.py only).
"""
import json, os, re, sys

ROOT, NAMES, OUT = sys.argv[1], sys.argv[2].split(","), sys.argv[3]


def files():
    for root, _, fs in os.walk(ROOT):
        for f in fs:
            if f.endswith(".rs"):
                p = os.path.join(root, f)
                yield os.path.relpath(p, ROOT), open(p).read()


def skip_block(s, i):
    """s[i] == '{': return index after the matching '}' (ignores braces in strings/chars roughly)."""
    depth = 0
    n = len(s)
    while i < n:
        c = s[i]
        if c == '"':
            i += 1
            while i < n and s[i] != '"':
                i += 2 if s[i] == "\\" else 1
        elif c == "/" and s.startswith("//", i):
            j = s.find("\n", i)
            i = n if j < 0 else j
            continue
        elif c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return n


def bracket_depth(t):
    """'[' minus ']' outside string literals."""
    t = re.sub(r'"(?:\\.|[^"\\])*"', '""', t)
    return t.count("[") - t.count("]")


def leading_docs(lines):
    doc, attrs = [], []
    for l in lines:
        t = l.strip()
        if t.startswith("///"):
            doc.append(t[3:][1:] if t[3:].startswith(" ") else t[3:])
        elif t.startswith("#["):
            attrs.append(t)
    return "\n".join(doc).strip(), attrs


def parse_body(body):
    items = []
    i, n = 0, len(body)
    pending = []  # doc/attr lines before an item
    while i < n:
        # skip whitespace
        m = re.match(r"\s+", body[i:])
        if m:
            i += m.end()
            continue
        if body.startswith("///", i) or body.startswith("//", i):
            j = body.find("\n", i)
            j = n if j < 0 else j
            line = body[i:j]
            if line.startswith("///"):
                pending.append(line)
            i = j
            continue
        if body.startswith("#[", i):
            # attribute, possibly multi-line
            depth, j = 0, i + 1
            while j < n:
                if body[j] == "[":
                    depth += 1
                elif body[j] == "]":
                    depth -= 1
                    if depth == 0:
                        break
                j += 1
            pending.append(" ".join(body[i:j + 1].split()))
            i = j + 1
            continue
        # an item: read until ';' at depth 0 or a '{' body (for fn) at paren/angle depth 0
        j, par = i, 0
        while j < n:
            c = body[j]
            if c in "([":
                par += 1
            elif c in ")]":
                par -= 1
            elif c == ";" and par == 0:
                sig, has_default, end = body[i:j], False, j + 1
                break
            elif c == "{" and par == 0:
                sig, has_default = body[i:j], True
                end = skip_block(body, j)
                break
            j += 1
        else:
            break
        sig = " ".join(sig.split())
        doc, attrs = leading_docs(pending)
        pending = []
        i = end
        m = re.match(r"(?:(?:pub(?:\([^)]*\))?|unsafe|async|const(?= fn)|extern \"C\")\s+)*(const|type|fn)\s+([A-Za-z_][A-Za-z_0-9]*)", sig)
        if not m:
            continue
        kind, name = m.group(1), m.group(2)
        default = None
        if kind == "const" and "=" in sig:
            sig, default = [x.strip() for x in sig.split("=", 1)]
            has_default = True
        if kind == "type":
            # A default is the first ` = ` outside `<...>`: in
            # `type Commit: CommitStaging<Addressing = Self> + X` the ` = ` is
            # an associated-type binding of the bound, not a default.
            depth = 0
            for j, c in enumerate(sig):
                depth += (c == "<") - (c == ">")
                if depth == 0 and sig.startswith(" = ", j):
                    sig, default = sig[:j].strip(), sig[j + 3:].strip()
                    has_default = True
                    break
        items.append({
            "kind": kind, "name": name, "sig": sig, "doc": doc,
            "attrs": attrs, "has_default": has_default, "default": default,
            "test_only": any("cfg(test)" in a for a in attrs),
            "cfg": [a for a in attrs if a.startswith("#[cfg") and "cfg(test)" not in a],
        })
    return items


out = {"traits": {}, "impls": {}}
srcs = list(files())


# ---------- code facts for the interface graphs (gen_graphs.py) ----------
# Read from the code only, never from doc comments: the graphs stay the same
# when only docs change. None of this touches out["traits"], so the member
# counts the page reports are unaffected.
def split_top_level(s, sep=","):
    parts, depth, cur = [], 0, ""
    for c in s:
        if c in "<([{":
            depth += 1
        elif c in ">)]}":
            depth -= 1
        if c == sep and depth == 0:
            parts.append(cur.strip())
            cur = ""
        else:
            cur += c
    if cur.strip():
        parts.append(cur.strip())
    return parts


def bound_names(b):
    """Trait names (last path segment, generics stripped) of a `A + path::B<X = Y> + 'a` bound list."""
    out = []
    for t in split_top_level(b, "+"):
        t = re.sub(r"<.*>", "", t.strip().lstrip("?")).strip()
        if t and not t.startswith("'"):
            out.append(t.split("::")[-1])
    return out


def is_test_cond(c):
    """A cfg condition that holds only in test builds: `test`, an `all(..)` with
    such a part, or an `any(..)` of only such parts (`not(..)` never is)."""
    c = c.strip()
    m = re.match(r"(all|any|not)\s*\((.*)\)$", c, re.S)
    if not m:
        return c == "test"
    parts = split_top_level(m.group(2))
    if m.group(1) == "all":
        return any(is_test_cond(p) for p in parts)
    if m.group(1) == "any":
        return bool(parts) and all(is_test_cond(p) for p in parts)
    return False


def cfg_conds_before(s, pos):
    """The `cfg(...)` conditions of the attributes directly above s[pos] (doc and line comments skipped)."""
    conds, t = [], s[:pos]
    while True:
        t = t.rstrip()
        if t.endswith("]"):
            depth, j = 0, len(t) - 1
            while j >= 0:
                if t[j] == "]":
                    depth += 1
                elif t[j] == "[":
                    depth -= 1
                    if depth == 0:
                        break
                j -= 1
            if j <= 0 or t[j - 1] != "#":
                break
            a = " ".join(t[j - 1:].split())
            m = re.match(r"#\[cfg\((.*)\)\]$", a)
            if m:
                conds.append(m.group(1))
            t = t[:j - 1]
            continue
        last = t.rsplit("\n", 1)[-1].strip()
        if last.startswith("//"):
            t = t[:len(t) - len(t.rsplit("\n", 1)[-1])]
            continue
        break
    return list(reversed(conds))


def cfg_select_arms(s):
    """(body start, body end, condition, resolved) of every arm of every `cfg_select! { cond => { ... } }`;
    `_` is the fallback arm, resolved to the negation of the arms before it."""
    arms = []
    for m in re.finditer(r"\bcfg_select!\s*\{", s):
        b = m.end() - 1
        end = skip_block(s, b)
        i = b + 1
        block = []
        while i < end - 1:
            j = s.find("=>", i, end)
            k = s.find("{", j) if j >= 0 else -1
            if j < 0 or k < 0 or k >= end:
                break
            cond = " ".join(" ".join(l.split("//")[0] for l in s[i:j].split("\n")).split()).lstrip(",").strip()
            ke = skip_block(s, k)
            block.append((k, ke, cond))
            i = ke
        # The fallback arm `_` holds when no earlier arm does.
        prev = [c for _, _, c in block if c != "_"]
        for k, ke, cond in block:
            res = cond if cond != "_" else (f"not({prev[0]})" if len(prev) == 1 else f"not(any({', '.join(prev)}))")
            arms.append((k, ke, cond, res))
    return arms


def path_is_test(path):
    """The manual's test-file policy (M00 0.2): tests.rs, *_tests.rs, *_tests/, tests/, test_support.rs."""
    parts = path.split(os.sep)
    b = parts[-1]
    return (b in ("tests.rs", "test_support.rs") or b.endswith("_tests.rs")
            or any(d == "tests" or d.endswith("_tests") for d in parts[:-1]))


ARMS = {p: cfg_select_arms(s) for p, s in srcs}


def module_conds():
    """file -> the cfg conditions (attribute or cfg_select arm) on the `mod x;` declarations leading to it, outermost first."""
    paths = {p for p, _ in srcs}
    decl = {}
    for path, s in srcs:
        base = os.path.dirname(path) if os.path.basename(path) in ("mod.rs", "lib.rs") else os.path.splitext(path)[0]
        for m in re.finditer(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_0-9]+)\s*;", s, re.M):
            conds = cfg_conds_before(s, m.start()) + [r for a, b, c, r in ARMS[path] if a < m.start() < b]
            for cand in (os.path.join(base, m.group(1) + ".rs"), os.path.join(base, m.group(1), "mod.rs")):
                cand = os.path.normpath(cand)
                if cand in paths:
                    decl[cand] = (path, conds)

    def chain(p, seen):
        if p not in decl or p in seen:
            return []
        parent, conds = decl[p]
        return chain(parent, seen | {p}) + conds
    return {p: chain(p, frozenset()) for p in paths}


MODC = module_conds()


def test_spans(s):
    """Spans of inline `mod x { ... }` blocks compiled only in tests."""
    spans = []
    for m in re.finditer(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+[A-Za-z_0-9]+\s*\{", s, re.M):
        if any(is_test_cond(c) for c in cfg_conds_before(s, m.start())):
            b = m.end() - 1
            spans.append((b, skip_block(s, b)))
    return spans


TSPANS = {p: test_spans(s) for p, s in srcs}


def impl_facts(path, s, pos, head, ty, cfg):
    """Facts gen_graphs.py draws: test-only, the cfg conditions it is compiled under, impl generic bounds, blanket and macro impls."""
    conds = MODC.get(path, []) + [r for a, b, c, r in ARMS[path] if a < pos < b] + cfg_conds_before(s, pos)
    test = (path_is_test(path) or any(is_test_cond(c) for c in conds)
            or any(a < pos < b for a, b in TSPANS[path]))
    gens, params = {}, []
    h = re.sub(r"^(?:unsafe\s+)?impl\s*", "", head)
    if h.startswith("<"):
        depth = 0
        for j, c in enumerate(h):
            depth += c == "<"
            depth -= c == ">"
            if depth == 0:
                break
        for p in split_top_level(h[1:j]):
            n, _, b = p.partition(":")
            n = n.strip()
            if n.startswith("'") or n.startswith("const "):
                continue
            params.append(n)
            gens.setdefault(n, []).extend(bound_names(b) if b else [])
    w = re.search(r"\bwhere\b(.*)$", head)
    if w:
        for p in split_top_level(w.group(1)):
            n, _, b = p.partition(":")
            gens.setdefault(n.strip(), []).extend(bound_names(b))
    f = {"head": head, "test": test, "conds": conds,
         "bounds": {k: v for k, v in sorted(gens.items()) if v},
         "blanket": ty.lstrip("&").strip() in params}
    if ty.startswith("$"):
        enc = [m for m in re.finditer(r"macro_rules!\s*([A-Za-z_0-9]+)\s*\{", s)
               if m.start() < pos < skip_block(s, m.end() - 1)]
        if enc:
            name = enc[-1].group(1)
            f["macro"] = name
            # The implementing type of each invocation: its first argument (`name!(Type, ...);`).
            # A macro's internal rules (`name!(@rule ...)`) are not invocations.
            f["expanded"] = [" ".join(split_top_level(a)[0].split()) for a in
                             re.findall(r"\b" + name + r"!\s*\(\s*([^()]*?)\s*\)\s*;", s)
                             if not a.lstrip().startswith("@")]
    return f


def selected_aliases():
    """Every `type Selected<Name> = <target>;` with the cfg conditions (attribute or cfg_select arm) it is defined under."""
    al = []
    for path, s in srcs:
        for m in re.finditer(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?type\s+(Selected[A-Z][A-Za-z0-9_]*)\s*=\s*([^;]+);", s, re.M):
            if any(a < m.start() < b for a, b in TSPANS[path]) or path_is_test(path):
                continue
            arms = [c for a, b, c, _ in ARMS[path] if a < m.start() < b]
            al.append({"name": m.group(1), "target": " ".join(m.group(2).split()), "file": path,
                       "line": s[:m.start()].count("\n") + 1,
                       "conds": cfg_conds_before(s, m.start()), "arm": arms[-1] if arms else None})
    return sorted(al, key=lambda a: (a["name"], a["file"], a["line"]))


def reexports(traits):
    """`use path::X as Name;` for a listed trait Name (a name that is another trait in some builds), with its cfg_select arm."""
    ex = {}
    for path, s in srcs:
        if path_is_test(path):
            continue
        for m in re.finditer(r"\buse\s+[A-Za-z_0-9:]*?([A-Za-z_0-9]+)\s+as\s+([A-Za-z_0-9]+)\s*;", s):
            if m.group(2) in traits:
                arms = [c for a, b, c, _ in ARMS[path] if a < m.start() < b]
                ex.setdefault(m.group(2), []).append({"target": m.group(1), "file": path,
                                                      "line": s[:m.start()].count("\n") + 1, "arm": arms[-1] if arms else None})
    return {k: sorted(v, key=lambda d: (d["file"], d["line"])) for k, v in sorted(ex.items())}


def extra_traits(traits):
    """Project traits that the listed traits name but this reference does not list: their definitions and `use X as Name` re-exports."""
    words = set()
    for t in traits.values():
        words.update(re.findall(r"[A-Za-z_][A-Za-z_0-9]*", t["head"]))
        for i in t["items"]:
            words.update(re.findall(r"[A-Za-z_][A-Za-z_0-9]*", i["sig"]))
    words -= set(traits)
    ex = {}
    for path, s in srcs:
        for m in re.finditer(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+([A-Za-z_0-9]+)\b", s, re.M):
            if m.group(1) in words and not path_is_test(path):
                arms = [c for a, b, c, _ in ARMS[path] if a < m.start() < b]
                ex.setdefault(m.group(1), []).append({"def": "trait", "file": path, "line": s[:m.start()].count("\n") + 1,
                                                      "arm": arms[-1] if arms else None})
        for m in re.finditer(r"\buse\s+[A-Za-z_0-9:]*?([A-Za-z_0-9]+)\s+as\s+([A-Za-z_0-9]+)\s*;", s):
            if m.group(2) in words and not path_is_test(path):
                arms = [c for a, b, c, _ in ARMS[path] if a < m.start() < b]
                ex.setdefault(m.group(2), []).append({"def": "use", "target": m.group(1), "file": path,
                                                      "line": s[:m.start()].count("\n") + 1, "arm": arms[-1] if arms else None})
    # Keep a name only if it is defined as a trait, or re-exports a listed trait.
    keep = {k: v for k, v in ex.items()
            if any(d["def"] == "trait" or d.get("target") in traits for d in v)}
    return {k: sorted(v, key=lambda d: (d["file"], d["line"])) for k, v in sorted(keep.items())}

IMPL_POS = {}  # (trait, file, line) -> (impl start, body brace): for impl_types.py
for name in NAMES:
    pat = re.compile(r"^([ \t]*)((?:pub(?:\([^)]*\))? )?(?:unsafe )?trait " + name + r"\b)([^{;]*)\{", re.M)
    for path, s in srcs:
        for m in pat.finditer(s):
            # preceding doc block
            before = s[:m.start()].split("\n")
            lines_ = before[:-1] if before and before[-1].strip() == "" else before
            pre = []
            i = len(lines_) - 1
            while i >= 0:
                t = lines_[i].strip()
                if t.startswith("///") or (t.startswith("#[") and bracket_depth(t) == 0):
                    pre.append(lines_[i])
                elif t == "":
                    if pre:
                        break
                elif t.endswith("]"):
                    # The last line of a multi-line attribute: take the whole attribute.
                    j = i
                    while j >= 0 and not (lines_[j].strip().startswith("#[")
                                          and bracket_depth(" ".join(lines_[j:i + 1])) == 0):
                        j -= 1
                    if j < 0:
                        break
                    pre.append(" ".join(" ".join(lines_[j:i + 1]).split()))
                    i = j
                else:
                    break
                i -= 1
            doc, attrs = leading_docs(list(reversed(pre)))
            start = s.index("{", m.end() - 1)
            end = skip_block(s, start)
            head = " ".join((m.group(2) + m.group(3)).split())
            line = s[:m.start()].count("\n") + 1
            out["traits"][name] = {
                "file": path, "line": line, "head": head, "doc": doc, "attrs": attrs,
                "items": parse_body(s[start + 1:end - 1]),
            }
            break
        if name in out["traits"]:
            break
    # impls: every `impl ... {` header, joined across lines, that implements `name` for some type
    found = []
    tpat = re.compile(r"(?:^|[\s:<,&(])" + name + r"(?:<.*>)?\s+for\s+(.+?)(?:\s+where\b.*)?$")
    for path, s in srcs:
        for m in re.finditer(r"^[ \t]*(?:unsafe )?impl\b", s, re.M):
            brace = s.find("{", m.start())
            if brace < 0:
                continue
            head = " ".join(s[m.start():brace].split())
            mm = tpat.search(head)
            if not mm:
                continue
            pre = s[max(0, m.start() - 400):m.start()].rstrip().split("\n")[-3:]
            cfg = [l.strip() for l in pre if l.strip().startswith("#[cfg")]
            entry = {"type": mm.group(1).strip(), "file": path, "line": s[:m.start()].count("\n") + 1, "cfg": cfg}
            entry.update(impl_facts(path, s, m.start(), head, entry["type"], cfg))
            found.append(entry)
            IMPL_POS[(name, path, entry["line"])] = (m.start(), brace)
    out["impls"][name] = found

out["aliases"] = selected_aliases()
out["extra_traits"] = extra_traits(out["traits"])
out["reexports"] = reexports(out["traits"])
# The implementations (types, fields, impl members) for gen_impl.py; see impl_types.py.
import impl_types
out["impl_types"] = impl_types.collect(out, dict(srcs), IMPL_POS, ARMS, TSPANS, MODC, path_is_test,
                                       cfg_conds_before, parse_body, skip_block, leading_docs, bracket_depth)
json.dump(out, open(OUT, "w"), indent=1)
miss = [n for n in NAMES if n not in out["traits"]]
tot = sum(len(t["items"]) for t in out["traits"].values())
undoc = sum(1 for t in out["traits"].values() for i in t["items"] if not i["doc"])
print(f"traits={len(out['traits'])} missing={miss} items={tot} undocumented={undoc}")
for n, t in out["traits"].items():
    u = [i["name"] for i in t["items"] if not i["doc"]]
    print(f"  {n}: {len(t['items'])} items, {len(u)} undocumented, trait doc {'yes' if t['doc'] else 'NO'}, impls {len(out['impls'][n])}")
