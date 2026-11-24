# Part of scripts/interface-reference: see build.sh.
"""The implementations of the reference's traits, for gen_impl.py (called by extract.py).

collect() returns src.json's "impl_types":
  "types": one entry per production type that implements a listed trait (test
    impls -- a test file, a cfg(test) module or attribute -- are left out): its
    definition (struct/enum/union/type alias; `!`, `()` and `bool` have none),
    file, line, head, cfg conditions (the `mod` chain, its cfg_select arm, its
    attributes), doc, fields (or enum variants) with their types and docs, and
    its impls. Each impl: trait, file, line, conditions, the impl block's doc,
    and its members (kind, name, signature, doc, the value it sets for an
    associated type or const, and the macro it comes from, if any). An impl on
    a `Selected*` alias is credited to the alias target whose cfg_select arm the
    impl is compiled under; a macro_rules impl to each type the macro is
    invoked with;
  "blanket": the blanket impls (`impl<T: ..> Trait for T`) with their docs;
  "aliases": every `Selected*` alias with its doc;
  "tests": the test-only implementations (type, trait, file, line).
Everything is read from the code and its `///` comments.
"""
import re


def last_seg(t):
    t = t.strip().lstrip("&").strip()
    t = re.sub(r"^(?:dyn|mut)\s+", "", t)
    depth, out = 0, ""
    for c in t:
        depth += c == "<"
        if depth == 0:
            out += c
        depth -= c == ">"
    return out.split("::")[-1].strip()


def norm_cond(c):
    return " ".join(c.replace("(", " ( ").replace(")", " ) ").replace(",", " , ").split())


def collect(out, srcs, impl_pos, arms, tspans, modc, path_is_test, cfg_conds_before, parse_body,
            skip_block, leading_docs, bracket_depth):
    def line_of(s, pos):
        return s[:pos].count("\n") + 1

    def in_test(path, pos):
        return path_is_test(path) or any(a < pos < b for a, b in tspans[path])

    def leading_block(s, pos):
        """The `///` doc and attributes directly above s[pos] (the same rules as the trait docs in extract.py)."""
        before = s[:pos].split("\n")
        lines_ = before[:-1] if before and before[-1].strip() == "" else before
        pre, i = [], len(lines_) - 1
        while i >= 0:
            t = lines_[i].strip()
            if t.startswith("///") or (t.startswith("#[") and bracket_depth(t) == 0):
                pre.append(lines_[i])
            elif t == "":
                if pre:
                    break
            elif t.startswith("//"):
                pass  # a line comment between the doc and the item
            elif t.endswith("]"):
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
        return leading_docs(list(reversed(pre)))

    def conds_at(path, s, pos):
        return modc.get(path, []) + [r for a, b, c, r in arms[path] if a < pos < b] + cfg_conds_before(s, pos)

    def split_members(body, base, s):
        """Top-level comma-separated members of a struct/tuple/enum body: (text, doc, attrs, line)."""
        res, i, n = [], 0, len(body)
        pending, start, depth = [], None, 0
        while i < n:
            c = body[i]
            if start is None:
                if c.isspace() or c == ",":
                    i += 1
                    continue
                if body.startswith("//", i):
                    j = body.find("\n", i)
                    j = n if j < 0 else j
                    if body.startswith("///", i) and not body.startswith("////", i):
                        pending.append(body[i:j])
                    i = j
                    continue
                if body.startswith("#[", i):
                    d, j = 0, i + 1
                    while j < n:
                        d += body[j] == "["
                        d -= body[j] == "]"
                        if d == 0:
                            break
                        j += 1
                    pending.append(" ".join(body[i:j + 1].split()))
                    i = j + 1
                    continue
                start, depth = i, 0
            if body.startswith("//", i):
                j = body.find("\n", i)
                i = n if j < 0 else j
                continue
            if c == '"':
                i += 1
                while i < n and body[i] != '"':
                    i += 2 if body[i] == "\\" else 1
            elif c in "<([{":
                depth += 1
            elif c in ")]}" or (c == ">" and body[i - 1] != "-"):
                depth -= 1
            elif c == "," and depth == 0:
                doc, attrs = leading_docs(pending)
                res.append((" ".join(body[start:i].split()), doc, attrs, line_of(s, base + start)))
                pending, start = [], None
            i += 1
        if start is not None and body[start:].strip():
            doc, attrs = leading_docs(pending)
            res.append((" ".join(body[start:].split()), doc, attrs, line_of(s, base + start)))
        return res

    def fields_of(kind, s, m_end):
        """Fields (struct, tuple struct) or variants (enum) after a type head ending at m_end."""
        j, depth = m_end, 0
        while j < len(s):
            c = s[j]
            if c == "<":
                depth += 1
            elif c == ">" and s[j - 1] != "-":
                depth -= 1
            elif depth == 0 and c in "{(;":
                break
            j += 1
        if s[j] == ";":
            return "unit", [], s[m_end:j]
        if s[j] == "(":
            d, k = 0, j
            while k < len(s):
                d += s[k] == "("
                d -= s[k] == ")"
                if d == 0:
                    break
                k += 1
            mem = split_members(s[j + 1:k], j + 1, s)
            fs = []
            for n, (t, doc, attrs, ln) in enumerate(mem):
                t = re.sub(r"^pub(?:\([^)]*\))?\s+", "", t)
                fs.append({"name": str(n), "type": t, "doc": doc, "attrs": attrs, "line": ln})
            return "tuple", fs, s[m_end:j]
        end = skip_block(s, j)
        mem = split_members(s[j + 1:end - 1], j + 1, s)
        fs = []
        for t, doc, attrs, ln in mem:
            if kind == "enum":
                mm = re.match(r"([A-Za-z_][A-Za-z_0-9]*)\s*(.*)$", t, re.S)
                fs.append({"name": mm.group(1), "type": mm.group(2).strip(), "doc": doc, "attrs": attrs, "line": ln})
            else:
                t = re.sub(r"^pub(?:\([^)]*\))?\s+", "", t)
                name, _, ty = t.partition(":")
                fs.append({"name": name.strip(), "type": ty.strip(), "doc": doc, "attrs": attrs, "line": ln})
        return "named" if kind != "enum" else "variants", fs, s[m_end:j]

    blocks = {}  # file -> spans of impl and trait bodies (their associated `type X = ..` are not definitions)
    for path, s in srcs.items():
        sp = []
        for m in re.finditer(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:impl\b|trait\s)", s, re.M):
            b = s.find("{", m.start())
            if b >= 0:
                sp.append((b, skip_block(s, b)))
        blocks[path] = sp

    def find_def(name, impl_files):
        pat = re.compile(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(struct|enum|union|type)\s+" + re.escape(name) + r"\b", re.M)
        cands = []
        for path, s in srcs.items():
            for m in pat.finditer(s):
                if in_test(path, m.start()) or any(a < m.start() < b for a, b in blocks[path]):
                    continue
                cands.append((m.group(1) == "type", path not in impl_files, path, m.start(), m.group(1)))
        if not cands:
            return None
        cands.sort()
        _, _, path, pos, kind = cands[0]
        s = srcs[path]
        doc, attrs = leading_block(s, pos)
        mstart = s.index(kind, pos)
        head_end = mstart + len(kind)
        d = {"kind": kind, "file": path, "line": line_of(s, pos), "doc": doc,
             "attrs": [a for a in attrs if not a.startswith("#[doc")],
             "conds": conds_at(path, s, pos), "defs": len(cands)}
        if kind == "type":
            e = s.index(";", pos)
            d["head"] = " ".join(s[mstart:e].split())
            d["shape"], d["fields"] = "alias", []
            # The struct the alias names (`type X = XG<Selected..>`): its fields are the type's fields.
            t = last_seg(d["head"].split("=", 1)[1])
            if t != name:
                tgt = find_def(t, impl_files)
                if tgt and tgt["kind"] != "type":
                    d["target"] = tgt
            return d
        shape, fs, gen = fields_of(kind, s, head_end + len(name) + (s[head_end:].index(name)))
        d["head"] = " ".join((kind + " " + name + gen).split())
        d["shape"], d["fields"] = shape, fs
        return d

    macros = {}
    for path, s in srcs.items():
        for m in re.finditer(r"macro_rules!\s*([A-Za-z_0-9]+)\s*\{", s):
            b = m.end() - 1
            e = skip_block(s, b)
            k = s.find("=>", b, e)
            k2 = s.find("{", k)
            if k < 0 or k2 < 0:
                continue
            macros.setdefault((path, m.group(1)), (k2, skip_block(s, k2)))

    def impl_members(path, s, brace):
        end = skip_block(s, brace)
        body = s[brace + 1:end - 1]
        items = parse_body(body)
        for it in items:
            it["via"] = None
        # Members a `name!();` invocation in the impl body brings in (a macro_rules of the same file).
        for mm in re.finditer(r"(?m)^\s*([a-z_][a-z_0-9]*)!\s*\(\s*\)\s*;", body):
            key = (path, mm.group(1))
            if key in macros:
                a, b = macros[key]
                for it in parse_body(s[a + 1:b - 1]):
                    it["via"] = mm.group(1)
                    items.append(it)
        return [{"kind": it["kind"], "name": it["name"], "sig": it["sig"], "doc": it["doc"],
                 "value": it["default"], "test_only": it["test_only"], "cfg": it["cfg"], "via": it["via"]}
                for it in items]

    aliases = []
    for a in out["aliases"]:
        s = srcs[a["file"]]
        pos = [m.start() for m in re.finditer(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?type\s+" + a["name"] + r"\b", s)
               if line_of(s, m.start()) == a["line"]][0]
        doc, _ = leading_block(s, pos)
        aliases.append(dict(a, doc=doc, target_name=last_seg(a["target"])))

    def alias_targets(name, conds):
        """The `Selected*` alias arms an impl on that alias is compiled under."""
        cs = {norm_cond(c) for c in conds}
        arms_ = [a for a in aliases if a["name"] == name]
        hit = []
        for a in arms_:
            if a["arm"] is None:
                hit.append(a)
            elif a["arm"] == "_":
                others = [norm_cond(b["arm"]) for b in arms_ if b["arm"] not in (None, "_")]
                neg = ("not ( " + others[0] + " )") if len(others) == 1 else ("not ( any ( " + " , ".join(others) + " ) )")
                if neg in cs:
                    hit.append(a)
            elif norm_cond(a["arm"]) in cs:
                hit.append(a)
        return hit

    types, blanket, tests = {}, [], []
    for trait, ims in out["impls"].items():
        for i in ims:
            if i["test"]:
                tests.append({"type": i["type"], "trait": trait, "file": i["file"], "line": i["line"]})
                continue
            s = srcs[i["file"]]
            start, brace = impl_pos[(trait, i["file"], i["line"])]
            doc, _ = leading_block(s, start)
            rec = {"trait": trait, "file": i["file"], "line": i["line"], "conds": i["conds"], "head": i["head"],
                   "doc": doc, "items": impl_members(i["file"], s, brace), "via_alias": None}
            if i.get("blanket"):
                blanket.append(dict(rec, bounds=i.get("bounds", {})))
                continue
            if i.get("macro"):
                names = [last_seg(x) for x in i.get("expanded", [])]
                rec["macro"] = i["macro"]
            else:
                names = [last_seg(i["type"])]
            for n in names:
                if n.startswith("Selected") and any(a["name"] == n for a in aliases):
                    for a in alias_targets(n, i["conds"]):
                        types.setdefault(a["target_name"], []).append(dict(rec, via_alias=n))
                else:
                    types.setdefault(n, []).append(rec)

    res = []
    for n in sorted(types):
        ims = sorted(types[n], key=lambda r: (r["file"], r["line"], r["trait"]))
        d = None if n in ("!", "()", "bool") else find_def(n, {r["file"] for r in ims})
        res.append({"name": n, "def": d, "impls": ims})
    tests.sort(key=lambda t: (t["file"], t["line"], t["trait"]))
    blanket.sort(key=lambda r: (r["file"], r["line"], r["trait"]))
    return {"types": res, "blanket": blanket, "aliases": aliases, "tests": tests}
