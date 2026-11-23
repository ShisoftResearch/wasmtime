#!/usr/bin/env python3
# Part of scripts/interface-reference: see build.sh.
"""Fact coverage of the component interface graphs.

usage: coverage.py <src.json> <page.html> [facts.json]

Lists every relationship the code states between the reference's traits, from
src.json (supertraits, associated-type bounds, method-signature bounds,
production impls, impl generic bounds, `Selected*` aliases, `use X as Name`
re-exports, and each impl's build conditions), then finds each one on the
generated page:
  graph   an edge between a box that names one end and a box that names the other
          (with a label of the right kind), or both ends named in one box: a
          group box's member list, a chained group's consecutive members, a
          union's "requires all of" list, a member's note, a blanket-impl line;
  table   the trait's section: its head, a member signature, an impl row;
  conds   the figure's "Build conditions" list.
Exits 1 if any fact is on none of them. Writes every fact with where it was
found to facts.json when given.
"""
import html
import json
import re
import sys
import xml.etree.ElementTree as ET

import gen_graphs as G

SRC, PAGE = sys.argv[1], sys.argv[2]
D = json.load(open(SRC))
TR, IM = D["traits"], D["impls"]
page = open(PAGE).read()
NS = "{http://www.w3.org/2000/svg}"


def has(text, name):
    if name in ("!", "()"):
        return name + " (" in text
    return re.search(r"(?<![\w])" + re.escape(name) + r"(?![\w])", text) is not None


# ---------- the page ----------
figs = []
for m in re.finditer(r'<figure class="ifg" id="g-([^"]+)">(.*?)</figure>', page, re.S):
    gid, body = m.group(1), m.group(2)
    svg = re.search(r'<svg class="ifg-svg".*?</svg>', body, re.S).group(0)
    root = ET.fromstring(svg)
    nodes, edges, labels = {}, {}, {}
    for g in root.iter(NS + "g"):
        c = g.get("class", "")
        if c.startswith("nd "):
            nodes[g.get("data-k")] = {"text": " ".join(" ".join(t.itertext()) for t in g.iter(NS + "text")),
                                      "kind": c.split()[1], "members": [
                                          " ".join(t.itertext()) for t in g.iter(NS + "text") if t.get("class") == "ln"]}
        elif c == "lb":
            labels[g.get("data-e")] = " ".join(g.find(NS + "text").itertext())
    for p in root.iter(NS + "path"):
        if "eg" in p.get("class", "").split():
            edges[p.get("data-e")] = (p.get("data-f"), p.get("data-t"))
    E = [(f, t, labels.get(e, "")) for e, (f, t) in edges.items()]
    conds = re.search(r'<details class="ifg-conds">(.*?)</details>', body, re.S)
    ctext = html.unescape(re.sub(r"<[^>]+>", "", conds.group(1))) if conds else ""
    lines = [" ".join(html.unescape(re.sub(r"<[^>]+>", "", li)).split()) for li in re.findall(r"<li>(.*?)</li>", conds.group(1), re.S)] if conds else []
    figs.append({"id": gid, "nodes": nodes, "edges": E, "conds": " ".join(ctext.split()), "condlines": lines})

sections = {}
for m in re.finditer(r'<section class="trait" id="t-(\w+)">(.*?)</section>', page, re.S):
    body = m.group(2)
    head = html.unescape(re.sub(r"<[^>]+>", "", re.search(r'<pre class="sig head"><code>(.*?)</code>', body, re.S).group(1)))
    sigs = [html.unescape(re.sub(r"<[^>]+>", "", s)) for s in re.findall(r'<pre class="sig"><code>(.*?)</code></pre>', body, re.S)]
    rows = []
    for r in re.findall(r"<tr><td><code>(.*?)</code></td><td class=\"path\">(.*?)</td><td>(.*?)</td></tr>", body, re.S):
        rows.append((html.unescape(r[0]), html.unescape(r[1]), " ".join(html.unescape(re.sub(r"<[^>]+>", " ", r[2])).split())))
    sections[m.group(1)] = {"head": " ".join(head.split()), "sigs": [" ".join(s.split()) for s in sigs], "rows": rows}


def in_graph_edge(a, b, label_ok, either=True):
    """An edge between a box naming a and a box naming b (either direction when allowed), label accepted by label_ok."""
    for fg in figs:
        N = fg["nodes"]
        for f, t, lab in fg["edges"]:
            if not label_ok(lab):
                continue
            for x, y in ((f, t), (t, f)) if either else ((f, t),):
                if has(N[x]["text"], a) and has(N[y]["text"], b):
                    return fg["id"]
    return None


def in_one_box(a, b, pred=lambda nd, a, b: True):
    for fg in figs:
        for k, nd in fg["nodes"].items():
            if has(nd["text"], a) and has(nd["text"], b) and pred(nd, a, b):
                return fg["id"]
    return None


def chained(nd, a, b):
    """a is the member after b in a chained group box (each extends the one before)."""
    if "chained" not in nd["text"]:
        return False
    names = [re.sub(r"^\s*\d+\s+", "", m).split("  ·")[0].strip() for m in nd["members"]]
    return a in names and b in names and names.index(a) == names.index(b) + 1


def member_note(nd, a, b):
    """A group member's line naming another trait in its note, or a union box's requires list."""
    return any(has(m, a) and has(m.split("·", 1)[1] if "·" in m else "", b) for m in nd["members"]) \
        or ("requires all of" in nd["text"] and has(nd["text"].split("requires all of", 1)[1], b))


def norm(c):
    return " ".join(c.replace("( ", "(").replace(" )", ")").split())


# ---------- the facts ----------
facts = []


def fact(kind, key, where, detail=""):
    facts.append({"kind": kind, "key": key, "where": where, "detail": detail})


def known(n):
    return n not in G.STD and n in TR


for x, t in TR.items():
    sec = sections.get(x, {"head": "", "sigs": [], "rows": []})
    for y in G.supertraits(t["head"]):
        if not known(y):
            continue
        w = []
        if in_graph_edge(x, y, lambda l: l.startswith(("extend", "is part", "are part")) or "are part of" in l):
            w.append("graph")
        elif in_one_box(x, y, chained) or in_one_box(x, y, member_note) or in_one_box(y, x, member_note):
            w.append("graph")
        if has(sec["head"], y):
            w.append("table")
        fact("supertrait", f"{x}: {y}", w)
    fns = {}
    for it in t["items"]:
        if it["kind"] == "type":
            a, gens, bounds = G.assoc_type(it["sig"])
            in_tab = any(s.startswith("type " + a) or f"type {a}" in s for s in sec["sigs"])
            for y in bounds:
                if known(y):
                    w = ["graph"] if in_graph_edge(x, y, lambda l, a=a: f"as {a}" in l) else []
                    fact("assoc", f"{x}::{a}: {y}", w + (["table"] if in_tab and any(has(s, y) for s in sec["sigs"]) else []))
            for p, bs in gens:
                for y in bs:
                    if known(y):
                        w = ["graph"] if in_graph_edge(x, y, lambda l, a=a: f"for {a}<" in l) else []
                        fact("assoc-bound", f"{x}::{a}<{p}: {y}>", w + (["table"] if in_tab else []))
        elif it["kind"] == "fn":
            for k, y in G.fn_refs(it["sig"]):
                if known(y) and y != x:
                    fns.setdefault(y, []).append(it["name"])
    for y, names in sorted(fns.items()):
        w = []
        if in_graph_edge(x, y, lambda l: "method" in l) or in_one_box(x, y, member_note):
            w.append("graph")
        if all(any(has(s, y) and re.search(r"\bfn " + re.escape(n) + r"\b", s) for s in sec["sigs"]) for n in set(names)):
            w.append("table")
        fact("method", f"{x} -> {y} in {', '.join(sorted(set(names)))}", w)

aliases = {a["name"] for a in D["aliases"]}
for x, L in IM.items():
    sec = sections.get(x, {"rows": []})
    for i in L:
        rows = [r for r in sec["rows"] if r[1] == f'{i["file"]}:{i["line"]}']
        tys = [G.last_seg(e) for e in i.get("expanded", [])] if i.get("macro") else [G.last_seg(i["type"])]
        for ty in tys:
            if i.get("test"):
                fact("test impl", f"impl {x} for {ty}", ["table"] if rows else [])
                continue
            w = []
            if i.get("blanket"):
                if in_one_box(x, "blanket impl"):
                    w.append("graph")
            elif in_graph_edge(ty, x, lambda l: l == "implements" or l.startswith("only "), either=False):
                w.append("graph")
            if rows:
                w.append("table")
            fact("impl", f"impl {x} for {ty}", w)
            # its build conditions: in the table's "Compiled when" column or the figure's list
            for c in G.exact_conds(i["conds"]):
                cw = []
                if rows and any(norm(c) in norm(r[2]) for r in rows):
                    cw.append("table")
                if any(re.search(r"impl [\w, ]*\b" + x + r"\b[\w, ]* for [^:]*" + re.escape(ty) + r"[^:]*: [^\n]*" + re.escape(norm(c)), line)
                       or (i.get("blanket") and f"blanket impl {x}" in line and norm(c) in line)
                       for fg in figs for line in fg["condlines"]):
                    cw.append("conds")
                fact("impl condition", f"impl {x} for {ty}: {c}", cw)
            if not i.get("blanket"):
                for p, bs in sorted(i.get("bounds", {}).items()):
                    for y in bs:
                        if known(y):
                            w = []
                            if any(has(nd["text"], ty) and re.search(r"\b" + re.escape(p) + r": [\w +]*\b" + y + r"\b", nd["text"])
                                   for fg in figs for nd in fg["nodes"].values()):
                                w.append("graph")
                            elif in_graph_edge(y, ty, lambda l, p=p: l == f"used as {p} by", either=False):
                                w.append("graph")
                            fact("impl bound", f"impl {x} for {ty}, {p}: {y}", w)

for a in D["aliases"]:
    tgt = a["target"]
    pm = re.match(r"<\s*(\w+)\s+as\s+(\w+)\s*>::(\w+)$", tgt)
    if pm:
        it = next((i for i in TR.get(pm.group(2), {"items": []})["items"] if i["kind"] == "type" and i["name"] == pm.group(3)), None)
        bt = [b for b in (G.assoc_type(it["sig"])[2] if it else []) if known(b)]
        if not bt:
            fact("alias (not a component choice)", f"{a['name']} = {tgt}", ["n/a"])
            continue
        w = ["graph"] if (in_graph_edge(a["name"], bt[0], lambda l: l.startswith("picks"), either=False)
                          or any(has(fg["nodes"][f]["text"], a["name"]) and has(fg["nodes"][f]["text"], f"{pm.group(1)}::{pm.group(3)}")
                                 and fg["nodes"][t]["kind"] == "n-frame" and l.startswith("picks")
                                 for fg in figs for f, t, l in fg["edges"])) else []
        fact("alias", f"{a['name']} = {tgt}", w)
        continue
    ty = "!" if tgt == "!" else G.base(tgt)
    implements = [x for x, L in IM.items() for i in L if not i.get("test") and
                  ty in ([G.base(e) for e in i.get("expanded", [])] if i.get("macro") else [G.base(i["type"])])]
    if not implements:
        fact("alias (not a component choice)", f"{a['name']} = {tgt}", ["n/a"])
        continue
    w = ["graph"] if in_graph_edge(a["name"], ty, lambda l: l.startswith("picks"), either=False) else []
    if a["arm"] is not None:
        arm = "no earlier arm holds" if a["arm"] == "_" else norm(a["arm"])
        if any(f"{a['name']} = {G.last_seg(tgt)} when {arm}" in fg["conds"] for fg in figs):
            w.append("conds")
    fact("alias", f"{a['name']} = {tgt}" + (f" when {a['arm']}" if a["arm"] else ""), w)

for name, L in D.get("reexports", {}).items():
    for d in L:
        w = ["graph"] if in_graph_edge(name, d["target"], lambda l: l.startswith("is"), either=False) else []
        if d["arm"] and any(f"{name} is {d['target']} when {norm(d['arm'])}" in fg["conds"] for fg in figs):
            w.append("conds")
        fact("re-export", f"{name} = {d['target']} when {d['arm']}", w)

for t, (who, how) in G.RUN_TIME_CHOICE.items():
    tys = [G.last_seg(i["type"]) for x, L in IM.items() for i in L if not i.get("test") and not i.get("blanket")
           and (x == t or x in G.supertraits(TR[t]["head"]))]
    w = ["graph"] if tys and all(in_graph_edge(who, ty, lambda l: l.startswith("picks"), either=False) for ty in set(tys)) else []
    fact("run-time choice", f"{who} picks the {t} implementation", w)

# ---------- report ----------
kinds = sorted({f["kind"] for f in facts})
missing = [f for f in facts if not f["where"]]
print(f"facts={len(facts)} on_graph={sum('graph' in f['where'] for f in facts)} "
      f"table_or_conds_only={sum(bool(f['where']) and 'graph' not in f['where'] and f['where'] != ['n/a'] for f in facts)} "
      f"not_component={sum(f['where'] == ['n/a'] for f in facts)} missing={len(missing)}")
for k in kinds:
    fs = [f for f in facts if f["kind"] == k]
    print(f"  {k}: {len(fs)} (graph {sum('graph' in f['where'] for f in fs)}, table {sum('table' in f['where'] for f in fs)}, "
          f"conds {sum('conds' in f['where'] for f in fs)}, missing {sum(not f['where'] for f in fs)})")
for f in missing:
    print("  MISSING", f["kind"], f["key"])
if len(sys.argv) > 3:
    json.dump(facts, open(sys.argv[3], "w"), indent=1)
sys.exit(1 if missing else 0)
