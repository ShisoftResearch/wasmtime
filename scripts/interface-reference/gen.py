#!/usr/bin/env python3
# Part of scripts/interface-reference: see build.sh.
"""Generate the Component Interface Reference page.

usage: gen.py <repo-root> <commit> <src.json> <out.html>
src.json comes from extract.py over <repo-root>/crates/wasmtime/src/runtime.
"""
import json, os, re, sys

import gen_graphs
from common import CSS, GROUPS, e, graphs_of, inline, md

REPO, COMMIT, SRC, OUT = sys.argv[1:5]
D = json.load(open(SRC))
TR, IM = D["traits"], D["impls"]
MAN = os.path.join(REPO, "docs/shisoft/component-manuals")


def manual_sections(fname, keyword):
    """All '#..# <...Adding a variant...>' sections of a manual matching keyword."""
    p = os.path.join(MAN, fname)
    if not os.path.exists(p):
        return []
    s = open(p).read().split("\n")
    secs, cur, lvl = [], None, 0
    for l in s:
        m = re.match(r"(#{1,6})\s+(.*)", l)
        if m and cur is not None and len(m.group(1)) <= lvl:
            secs.append(cur)
            cur = None
        if m and "adding a variant" in m.group(2).lower():
            cur, lvl = [m.group(2), []], len(m.group(1))
            continue
        if cur is not None:
            cur[1].append(l)
    if cur is not None:
        secs.append(cur)
    if keyword:
        hit = [x for x in secs if keyword in x[0].lower()]
        if hit or len(secs) != 1:
            secs = hit
    return [(h, "\n".join(b).strip()) for h, b in secs]


# ---------- signatures ----------
def split_top(s, sep=","):
    parts, depth, cur = [], 0, ""
    for c in s:
        if c in "<([{":
            depth += 1
        elif c in ">)]}":
            depth -= 1
        if c == sep and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += c
    if cur.strip():
        parts.append(cur)
    return [p.strip() for p in parts if p.strip()]


def parse_fn(sig):
    m = re.match(r"(.*?\bfn\s+[A-Za-z_0-9]+)\s*(<.*?>)?\s*\(", sig)
    if not m:
        return None
    start = m.end() - 1
    depth = 0
    for j in range(start, len(sig)):
        if sig[j] == "(":
            depth += 1
        elif sig[j] == ")":
            depth -= 1
            if depth == 0:
                break
    params = split_top(sig[start + 1:j])
    rest = sig[j + 1:].strip()
    ret, where = "()", ""
    if rest.startswith("->"):
        rest = rest[2:].strip()
        w = re.search(r"\bwhere\b", rest)
        ret, where = (rest[:w.start()].strip(), rest[w.start():]) if w else (rest, "")
    elif rest.startswith("where"):
        where = rest
    ps = []
    for p in params:
        if ":" in p and not p.startswith("&") and not p.startswith("self") and not p.startswith("mut self"):
            n, t = p.split(":", 1)
            ps.append((n.strip(), t.strip()))
        else:
            ps.append((p, ""))
    return {"head": m.group(1), "gen": m.group(2) or "", "params": ps, "ret": ret, "where": where}


def fmt_sig(sig):
    f = parse_fn(sig)
    if not f:
        return e(sig)
    if not f["params"]:
        body = "()"
    elif len(sig) < 90:
        body = "(" + ", ".join((f"{n}: {t}" if t else n) for n, t in f["params"]) + ")"
    else:
        body = "(\n" + "".join(f"    {n}: {t},\n" if t else f"    {n},\n" for n, t in f["params"]) + ")"
    s = f["head"] + f["gen"] + body
    if f["ret"] != "()":
        s += " -> " + f["ret"]
    if f["where"]:
        s += "\n" + f["where"]
    return e(s)


def item_id(trait, name):
    return f"{trait}-{name}"


GRAPHS = {g[0]: graphs_of(g) for g in GROUPS}
GCTX = gen_graphs.Ctx(TR, IM, D.get("aliases", []), D.get("extra_traits", {}), GROUPS, GRAPHS, D.get("reexports", {}))
GSTATS = []


def graph_block(gid):
    out = []
    for gr in GRAPHS[gid]:
        h, st = gen_graphs.figure(GCTX, gr)
        GSTATS.append(st)
        out.append(h)
    return "".join(out)


# ---------- rendering ----------
def badges(it):
    b = []
    if it["kind"] == "fn":
        b.append('<span class="bd req">required</span>' if not it["has_default"] else '<span class="bd def">provided</span>')
    if it["test_only"]:
        b.append('<span class="bd test">test only</span>')
    for c in it["cfg"]:
        b.append(f'<span class="bd cfg">{e(c[2:-1])}</span>')
    return "".join(b)


def doc_html(d):
    return md(d) if d else '<p class="missing">Not documented yet.</p>'


def member(trait, it):
    iid = item_id(trait, it["name"])
    search = e(f"{trait} {it['name']} {it['doc'][:300]}".lower())
    if it["kind"] == "fn":
        f = parse_fn(it["sig"])
        ptab = ""
        ps = [(n, t) for n, t in (f["params"] if f else []) if not (not t and n.endswith("self"))]
        if ps:
            rows = "".join(
                f"<tr><td><code>{e(n)}</code></td><td><code>{e(t) if t else '–'}</code></td></tr>" for n, t in ps)
            ptab = f'<div class="tbl params"><table><thead><tr><th>Parameter</th><th>Type</th></tr></thead><tbody>{rows}</tbody></table></div>'
        ret = f'<p class="ret"><span class="k">Returns</span> <code>{e(f["ret"])}</code></p>' if f and f["ret"] != "()" else ""
        return f'''<div class="mem" id="{e(iid)}" data-s="{search}">
<div class="mh"><a class="mn" href="#{e(iid)}"><code>{e(it["name"])}</code></a>{badges(it)}</div>
<pre class="sig"><code>{fmt_sig(it["sig"])}</code></pre>
<div class="md">{doc_html(it["doc"])}</div>
{ptab}{ret}
</div>'''
    sig = it["sig"]
    dflt = f'<p class="ret"><span class="k">Default</span> <code>{e(it["default"])}</code></p>' if it.get("default") else ""
    return f'''<div class="mem small" id="{e(iid)}" data-s="{search}">
<div class="mh"><a class="mn" href="#{e(iid)}"><code>{e(it["name"])}</code></a>{badges(it)}</div>
<pre class="sig"><code>{e(sig)}</code></pre>
<div class="md">{doc_html(it["doc"])}</div>{dflt}
</div>'''


def trait_block(name):
    t = TR[name]
    impls = IM.get(name, [])
    irows = "".join(
        f'<tr><td><code>{e(i["type"])}</code></td><td class="path">{e(i["file"])}:{i["line"]}</td><td>{"".join(f"<code>{e(c[2:-1])}</code> " for c in i["cfg"]) or "–"}</td></tr>'
        for i in impls)
    itab = f'<div class="tbl"><table><thead><tr><th>Implementation</th><th>Where</th><th>Compiled when</th></tr></thead><tbody>{irows}</tbody></table></div>' if impls else ""
    consts = [i for i in t["items"] if i["kind"] == "const"]
    types = [i for i in t["items"] if i["kind"] == "type"]
    fns = [i for i in t["items"] if i["kind"] == "fn"]
    req = sum(1 for i in fns if not i["has_default"])
    secs = []
    for label, group in (("Associated types", types), ("Facts (associated constants)", consts), ("Methods", fns)):
        if group:
            secs.append(f'<h4 class="sh">{label} <span class="n">{len(group)}</span></h4>' + "".join(member(name, i) for i in group))
    undoc = sum(1 for i in t["items"] if not i["doc"])
    stats = f'{len(fns)} methods ({req} required), {len(consts)} facts, {len(types)} types'
    if undoc:
        stats += f', <span class="warn">{undoc} not documented yet</span>'
    return f'''<section class="trait" id="t-{e(name)}">
<header class="th">
<h3><code>{e(name)}</code></h3>
<pre class="sig head"><code>{e(t["head"])}</code></pre>
<p class="meta"><span class="path">{e(t["file"])}:{t["line"]}</span> · {stats}</p>
</header>
<div class="md lead">{doc_html(t["doc"])}</div>
{itab}
{"".join(secs)}
</section>'''


def group_block(g):
    gid, title, role, chosen, mfile, kw, traits = g
    adding = ""
    if mfile:
        secs = manual_sections(mfile, kw)
        if secs:
            adding = "".join(
                f'<details class="adding" open><summary>{inline(h)} <span class="src">from {e(mfile)}</span></summary><div class="md">{md(b, 5)}</div></details>'
                for h, b in secs)
        else:
            adding = f'<p class="pending">The "Adding a variant" checklist for this component is being written into <code>docs/shisoft/component-manuals/{e(mfile)}</code>; it appears here once merged.</p>'
    tlist = " ".join(f'<a href="#t-{e(t)}"><code>{e(t)}</code></a>' for t in traits)
    return f'''<section class="group" id="{gid}">
<div class="gh">
<h2>{title}</h2>
<p class="role">{role}</p>
<dl class="kv"><div><dt>Chosen by</dt><dd>{chosen}</dd></div><div><dt>Traits</dt><dd class="tl">{tlist}</dd></div></dl>
</div>
{graph_block(gid)}
{adding}
{"".join(trait_block(t) for t in traits)}
</section>'''


ntr = sum(len(g[6]) for g in GROUPS)
items = [i for g in GROUPS for t in g[6] for i in TR[t]["items"]]
nfn = sum(1 for i in items if i["kind"] == "fn")
nundoc = sum(1 for i in items if not i["doc"])
ndoc_pct = round(100 * (len(items) - nundoc) / len(items))

nav = "".join(
    f'<div class="ng"><a class="g" href="#{g[0]}">{g[1]}</a>' + "".join(f'<a class="t" href="#t-{t}">{t}</a>' for t in g[6]) + "</div>"
    for g in GROUPS)
body = "\n".join(group_block(g) for g in GROUPS)


JS = r'''
(function(){
  var q = document.getElementById('q'), info = document.getElementById('qinfo');
  if (!q) return;
  var mems = Array.prototype.slice.call(document.querySelectorAll('.mem'));
  var traits = Array.prototype.slice.call(document.querySelectorAll('section.trait'));
  q.addEventListener('input', function(){
    var v = q.value.trim().toLowerCase(), shown = 0;
    mems.forEach(function(m){ var ok = !v || m.getAttribute('data-s').indexOf(v) >= 0; m.classList.toggle('hide', !ok); if (ok) shown++; });
    traits.forEach(function(t){ var any = !v || t.querySelector('.mem:not(.hide)') || t.id.toLowerCase().indexOf(v) >= 0; t.classList.toggle('hide', !any); });
    info.textContent = v ? (shown + ' matching members') : '';
  });
})();
'''

page = f'''<title>Component Interface Reference</title>
<meta name="claude:viewport-fit-sides" content="cover">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=JetBrains+Mono:wght@400;600&family=Source+Sans+3:wght@400;600&family=Source+Serif+4:opsz,wght@8..60,600&display=swap">
<style>{CSS}{gen_graphs.CSS}</style>
<div class="wrap">
<aside>
<div><label for="q">Filter members</label><input id="q" type="search" placeholder="name or word, e.g. commit" autocomplete="off"><div id="qinfo" class="nores"></div></div>
<nav aria-label="Components">{nav}</nav>
</aside>
<main>
<section class="intro">
<span class="meta">main line at {e(COMMIT)} · generated from the trait definitions and the component manuals</span>
<h1>Component Interface Reference</h1>
<p>The transactional runtime is built from components. Each component is a trait, or a small trait with sub-traits, and each variant of a component is one type that implements it. This reference lists every member of every component trait with its exact signature, its parameters and its documented contract, for anyone adding a variant.</p>
<div class="stats"><div><b>{ntr}</b><span>traits</span></div><div><b>{nfn}</b><span>methods</span></div><div><b>{len(items)}</b><span>members</span></div><div><b>{ndoc_pct}%</b><span>documented</span></div></div>
<div class="howto"><b>Adding a variant to a component</b><ol>
<li>Read the component's role and its <i>Adding a variant</i> checklist below: every file where a variant is named or registered.</li>
<li>Implement each trait listed for the component. Members marked <span class="bd req">required</span> have no default; <span class="bd def">provided</span> members have a default you may keep. Members marked <span class="bd test">test only</span> exist only under <code>cfg(test)</code>.</li>
<li>Set every fact (associated constant) truthfully: shared code branches on them instead of on cargo features, and const asserts tie them to the build.</li>
<li>Run the compatibility matrix and the component's test modules for the new build.</li>
</ol></div>
</section>
{gen_graphs.legend_html()}
{body}
</main>
</div>
<script>{JS}</script>
'''
open(OUT, "w").write(page)
print(f"ok traits={ntr} methods={nfn} members={len(items)} documented={ndoc_pct}%")
nbad = sum(len(st["bad"]) for st in GSTATS)
print(f"graphs={len(GSTATS)} boxes={sum(st['nodes'] for st in GSTATS)} chips={sum(st['chips'] for st in GSTATS)} edges={sum(st['edges'] for st in GSTATS)} label_collisions={nbad}")
for st in GSTATS:
    print(f"  {st['id']}: {st['nodes']} boxes ({st['chips']} chips), {st['edges']} edges, {st['W']}x{st['H']}px" + (f", {len(st['bad'])} label collisions" if st["bad"] else ""))
