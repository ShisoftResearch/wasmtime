#!/usr/bin/env python3
# Part of scripts/interface-reference: see build.sh.
"""Extract component traits (doc, supertraits, items with full signatures and docs) and their impls.

usage: extract.py <runtime-src-dir> <traits,comma,separated> <out.json>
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
        if kind == "type" and re.search(r"=\s*[^>]", sig.split(":", 1)[-1]) and " = " in sig:
            sig, default = [x.strip() for x in sig.split(" = ", 1)]
            has_default = True
        items.append({
            "kind": kind, "name": name, "sig": sig, "doc": doc,
            "attrs": attrs, "has_default": has_default, "default": default,
            "test_only": any("cfg(test)" in a for a in attrs),
            "cfg": [a for a in attrs if a.startswith("#[cfg") and "cfg(test)" not in a],
        })
    return items


out = {"traits": {}, "impls": {}}
srcs = list(files())
for name in NAMES:
    pat = re.compile(r"^([ \t]*)((?:pub(?:\([^)]*\))? )?(?:unsafe )?trait " + name + r"\b)([^{;]*)\{", re.M)
    for path, s in srcs:
        for m in pat.finditer(s):
            # preceding doc block
            before = s[:m.start()].split("\n")
            pre = []
            for l in reversed(before[:-1] if before and before[-1].strip() == "" else before):
                t = l.strip()
                if t.startswith("///") or t.startswith("#["):
                    pre.append(l)
                elif t == "":
                    if pre:
                        break
                else:
                    break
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
            found.append({"type": mm.group(1).strip(), "file": path, "line": s[:m.start()].count("\n") + 1, "cfg": cfg})
    out["impls"][name] = found

json.dump(out, open(OUT, "w"), indent=1)
miss = [n for n in NAMES if n not in out["traits"]]
tot = sum(len(t["items"]) for t in out["traits"].values())
undoc = sum(1 for t in out["traits"].values() for i in t["items"] if not i["doc"])
print(f"traits={len(out['traits'])} missing={miss} items={tot} undocumented={undoc}")
for n, t in out["traits"].items():
    u = [i["name"] for i in t["items"] if not i["doc"]]
    print(f"  {n}: {len(t['items'])} items, {len(u)} undocumented, trait doc {'yes' if t['doc'] else 'NO'}, impls {len(out['impls'][n])}")
