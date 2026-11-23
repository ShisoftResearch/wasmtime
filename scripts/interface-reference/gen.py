#!/usr/bin/env python3
# Part of scripts/interface-reference: see build.sh.
"""Generate the Component Interface Reference page.

usage: gen.py <repo-root> <commit> <src.json> <out.html>
src.json comes from extract.py over <repo-root>/crates/wasmtime/src/runtime.
"""
import html, json, os, re, sys

import gen_graphs

REPO, COMMIT, SRC, OUT = sys.argv[1:5]
D = json.load(open(SRC))
TR, IM = D["traits"], D["impls"]
MAN = os.path.join(REPO, "docs/shisoft/component-manuals")


def e(s):
    return html.escape(s, quote=True)


# ---------- tiny markdown ----------
def inline(s):
    s = e(s)
    s = re.sub(r"\[`([^`]+)`\]\([^)]*\)", r"<code>\1</code>", s)
    s = re.sub(r"\[`([^`]+)`\]", r"<code>\1</code>", s)
    s = re.sub(r"`([^`]+)`", r"<code>\1</code>", s)
    s = re.sub(r"\*\*([^*]+)\*\*", r"<b>\1</b>", s)
    s = re.sub(r"(?<![\w*])\*([^*\s][^*]*)\*(?!\w)", r"<i>\1</i>", s)
    s = re.sub(r"\[([^\]]+)\]\((https?://[^)]+)\)", r'<a href="\2">\1</a>', s)
    return s


def md(text, hbase=5):
    lines = text.split("\n")
    out, i = [], 0
    para = []

    def flush():
        if para:
            out.append("<p>" + inline(" ".join(para)) + "</p>")
            para.clear()

    while i < len(lines):
        l = lines[i]
        t = l.strip()
        if t.startswith("```"):
            flush()
            j = i + 1
            buf = []
            while j < len(lines) and not lines[j].strip().startswith("```"):
                buf.append(lines[j])
                j += 1
            out.append("<pre><code>" + e("\n".join(buf)) + "</code></pre>")
            i = j + 1
            continue
        if not t:
            flush()
            i += 1
            continue
        m = re.match(r"(#{1,6})\s+(.*)", t)
        if m:
            flush()
            lvl = min(6, hbase + len(m.group(1)) - 1)
            out.append(f"<h{lvl}>{inline(m.group(2))}</h{lvl}>")
            i += 1
            continue
        if t.startswith("|") and i + 1 < len(lines) and re.match(r"\s*\|?\s*:?-{3,}", lines[i + 1]):
            flush()
            rows = []
            while i < len(lines) and lines[i].strip().startswith("|"):
                rows.append([c.strip() for c in lines[i].strip().strip("|").split("|")])
                i += 1
            head, body = rows[0], rows[2:]
            h = "".join(f"<th>{inline(c)}</th>" for c in head)
            b = "".join("<tr>" + "".join(f"<td>{inline(c)}</td>" for c in r) + "</tr>" for r in body)
            out.append(f'<div class="tbl"><table><thead><tr>{h}</tr></thead><tbody>{b}</tbody></table></div>')
            continue
        lm = re.match(r"(\s*)([-*]|\d+[.)])\s+(.*)", l)
        if lm:
            flush()
            ordered = lm.group(2)[0].isdigit()
            base = len(lm.group(1))
            items = []
            while i < len(lines):
                l2 = lines[i]
                m2 = re.match(r"(\s*)([-*]|\d+[.)])\s+(.*)", l2)
                if m2 and len(m2.group(1)) <= base + 1:
                    items.append([m2.group(3)])
                    i += 1
                elif l2.strip() and items and (len(l2) - len(l2.lstrip())) > base:
                    sub = re.match(r"\s*([-*]|\d+[.)])\s+(.*)", l2)
                    items[-1].append(("SUB:" + sub.group(2)) if sub else l2.strip())
                    i += 1
                else:
                    break
            tag = "ol" if ordered else "ul"
            lis = []
            for it in items:
                main = [x for x in it if not x.startswith("SUB:")]
                subs = [x[4:] for x in it if x.startswith("SUB:")]
                s = inline(" ".join(main))
                if subs:
                    s += "<ul>" + "".join(f"<li>{inline(x)}</li>" for x in subs) + "</ul>"
                lis.append(f"<li>{s}</li>")
            out.append(f"<{tag}>{''.join(lis)}</{tag}>")
            continue
        para.append(t)
        i += 1
    flush()
    return "\n".join(out)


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


# ---------- component metadata ----------
GROUPS = [
    ("bundle", "Component bundle",
     "Names one implementation of each per-Store component. The transaction state is generic over it, so a component reaches another through an associated type, never a value.",
     "the build's <code>Selected*</code> aliases", None, None,
     ["TransactionComponents"]),
    ("cc", "Concurrency control",
     "Grants granule reads and writes, detects conflicts, and validates and certifies commits. One policy per build.",
     "exactly one <code>transaction-cc-*</code> feature (checked in <code>crates/wasmtime/build.rs</code>)",
     "01-concurrency-control-and-visibility.md", "concurrency",
     ["ConcurrencyControl"]),
    ("vis", "Visibility",
     "Decides what a read sees (the single current version, or an MVCC snapshot) and owns the state only that visibility keeps.",
     "<code>transaction-mvcc</code>", "01-concurrency-control-and-visibility.md", "visibility",
     ["Visibility", "VisibilityState", "ReadBackoff", "CommitDriver"]),
    ("log", "Logging scheme",
     "How a commit becomes durable: out-of-place images (Zero) or in-place object homes protected by undo or redo records.",
     "<code>transaction-logging-undo</code> or <code>-redo</code>; neither selects Zero", "02-logging-and-publication.md", "logging",
     ["LoggingScheme", "MvccLoggingScheme", "CommitSequence", "MvccCommitSequence"]),
    ("vs", "Version store",
     "Keeps the versions that in-place homes overwrite, so snapshots and the collector still see them. Chosen by the logging scheme.",
     "<code>LoggingScheme::VersionStore</code>", "06-version-store.md", "",
     ["VersionStore", "HomeKey", "HomeIo"]),
    ("addr", "Addressing",
     "What a persistent reference word names (an object-table id or a durable offset), the per-Store mutator, and the mode's reference, extern-bridge and home hooks. <code>CompleteAddressing</code> is the checklist a new mode must satisfy. Commit and recovery staging are provided types (<code>Addressing::Commit</code>, <code>Addressing::Recovery</code>) with a shared <code>NoCommitStaging</code> / <code>NoRecoveryStaging</code> for a mode that stages nothing, and <code>Addressing::Gc</code> names its durable GC record format.",
     "<code>transaction-address-offset</code>", "04-storage-and-addressing.md", "addressing",
     ["Addressing", "RefWord", "CompleteAddressing", "ReferenceAddressing", "ExternAddressing", "MutatorAddressing", "ObjectAccessAddressing", "HomeAddressing", "MvccExternAddressing", "VisibilityAddressing", "CommitStaging", "MvccCommitStaging", "VisibilityCommitStaging", "RecoveryStaging", "GcRecordFormat"]),
    ("move", "Moving epoch",
     "The offset collector's moving epoch: the control records it writes and the moves a control capture carries. Reached through <code>Addressing::MovingEpoch</code>, so a new epoch comes with an addressing mode: see the <a href=\"#addr\">addressing</a> checklist.",
     "<code>transaction-gc-offset-moving</code> (offset builds)", None, None,
     ["GcMovingEpoch", "MovingControlRecords", "CaptureMoves"]),
    ("gc", "Persistent collector",
     "Reclaims persistent objects without read or write barriers. The build compiles a set of collectors; each store's configuration picks one at run time.",
     "<code>transaction-gc-*</code> features, then the store's configuration", "03-persistent-gc.md", "collector",
     ["PersistentCollector", "CollectorTrace", "TransactionPersistentGc", "TransactionMvccGcView", "MarkMeter"]),
    ("store", "Storage backend",
     "Where log records and images live: volatile memory, a file, DAX PMEM, Optane or CXL. Chosen when a Store's runtime is opened, so the log calls its backend through a trait object (<code>Box&lt;dyn TxDurableLogBackend&gt;</code>; manual M00 0.1.2). The log backend and the per-region log storage are each the union of capability groups (supertraits), listed after each; paired groups share a suffix (manual M04 4.1).",
     "<code>TransactionStorageConfig</code> at run time; <code>transaction-storage-optane</code> / <code>-cxl</code> compile the native media",
     "04-storage-and-addressing.md", "storage",
     ["TxDurableLogBackend", "TxDurableLogFlushOrdering", "TxDurableLogObjectHomes", "TxDurableLogDirectRecords", "TxDurableLogControl", "TxDurableLogPublication", "TxDurableLogAppend", "TxDurableLogTypeLayouts", "TxDurableLogRecovery", "TxDurableLogGcStream", "TxDurableLogGcPages", "TxDurableLogGcCopy", "TxDurableLogGcRetirement", "TxDurableLogTestHooks", "DurableRegionStorage", "DurableRegionAppend", "DurableRegionTypeLayouts", "DurableRegionObjectHomes", "DurableRegionDirectRecords", "DurableRegionControl", "DurableRegionPublication", "DurableRegionArenas", "DurableRegionImage", "DurableRegionGcStream", "DurableRegionGcCopy", "DurableRegionGcRetirement", "DurableRegionRecovery", "DurableRegionTestHooks", "DurableSink", "DurableMappedBytes", "BlockRegionBackend", "PersistentGcRegion", "MappedRegionSource", "PinSource", "SnapshotPinSource", "PmemPolicy"]),
]

# ---------- interface graphs (gen_graphs.py) ----------
# One graph per component, drawn at the top of its section. Two components are
# drawn as several graphs, so that each stays at about a dozen boxes:
# - addressing (15 traits): the modes and their hook sub-traits; the commit and
#   recovery staging types (`Addressing::{Commit, Recovery}`); and the reference
#   word and GC record format (`Addressing::{Ref, Gc}`). Each graph's last band
#   shows its edges to other components;
# - storage (36 traits): the log backend's capability groups, the per-region log
#   storage's groups, the byte and mapping seams, the block-region seams, and the
#   pin sources with the PMEM media policy.
# Each entry: (graph id, title, traits, main trait or None, options). Option
# "impl_users" also draws the implementations in the component's other graphs
# whose generic bounds name this graph's traits; option "local" leaves out the
# edges to the component's other graphs (they draw them: the addressing modes'
# provided types are the next two graphs).
ADDR_MODES = ["Addressing", "CompleteAddressing", "ReferenceAddressing", "ExternAddressing", "MutatorAddressing",
              "ObjectAccessAddressing", "HomeAddressing", "MvccExternAddressing", "VisibilityAddressing"]
ADDR_STAGING = ["CommitStaging", "MvccCommitStaging", "VisibilityCommitStaging", "RecoveryStaging"]
STORE_BYTES = ["DurableSink", "DurableMappedBytes", "MappedRegionSource"]
STORE_BLOCKS = ["BlockRegionBackend", "PersistentGcRegion"]


def graphs_of(g):
    gid, title, traits = g[0], g[1], g[6]
    if gid == "addr":
        rest = [t for t in traits if t not in ADDR_MODES and t not in ADDR_STAGING]
        return [("addr-modes", "Addressing: modes and hook sub-traits", ADDR_MODES, "Addressing", {"local": True}),
                ("addr-staging", "Addressing: commit and recovery staging", ADDR_STAGING, None, {}),
                ("addr-ref-gc", "Addressing: reference word and GC format", rest, None, {})]
    if gid != "store":
        return [(gid, title, traits, traits[0], {})]
    log = [t for t in traits if t.startswith("TxDurableLog")]
    region = [t for t in traits if t.startswith("DurableRegion")]
    rest = [t for t in traits if t not in log and t not in region and t not in STORE_BYTES and t not in STORE_BLOCKS]
    return [("store-log", "Storage: log backend", log, "TxDurableLogBackend", {}),
            ("store-region", "Storage: per-region log storage", region, "DurableRegionStorage", {"impl_users": True}),
            ("store-bytes", "Storage: byte and mapping seams", STORE_BYTES, None, {}),
            ("store-blocks", "Storage: block-region seams", STORE_BLOCKS, None, {}),
            ("store-pins", "Storage: pins and PMEM media", rest, None, {})]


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

CSS = r'''
/* Layout: a technical reference. Sticky index and filter on the left at desktop width; one column on phones. Each component opens with its role and "Adding a variant" checklist, then one section per trait with its implementations and members. */
:root {
  --bg: #f7f7f4; --panel: #ffffff; --fg: #1d2129; --muted: #5d6573; --line: #dcdfe4; --code-bg: #f1f2ee;
  --accent: #2b5f9e; --accent-soft: #e6eef8; --req: #2d6a4f; --req-soft: #e3f2ea; --test: #9a5418; --test-soft: #fbeee2; --warn: #a33b2b;
  --sans: "Source Sans 3", system-ui, -apple-system, "Segoe UI", sans-serif;
  --head: "Source Serif 4", Georgia, serif;
  --mono: "JetBrains Mono", ui-monospace, "SFMono-Regular", Menlo, monospace;
}
@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) {
  --bg: #14161a; --panel: #1b1e24; --fg: #e4e6ea; --muted: #9aa1ad; --line: #2e333c; --code-bg: #22262d;
  --accent: #79a9e6; --accent-soft: #1d2b3d; --req: #7fcfa4; --req-soft: #183327; --test: #e8a46c; --test-soft: #3a2717; --warn: #f08b7a; color-scheme: dark; } }
:root[data-theme="dark"] {
  --bg: #14161a; --panel: #1b1e24; --fg: #e4e6ea; --muted: #9aa1ad; --line: #2e333c; --code-bg: #22262d;
  --accent: #79a9e6; --accent-soft: #1d2b3d; --req: #7fcfa4; --req-soft: #183327; --test: #e8a46c; --test-soft: #3a2717; --warn: #f08b7a; color-scheme: dark; }
* { box-sizing: border-box; }
body { background: var(--bg); color: var(--fg); font-family: var(--sans); font-size: 16px; line-height: 1.55; }
.wrap { max-width: 1280px; margin: 0 auto; padding-left: max(16px, env(safe-area-inset-left, 0px)); padding-right: max(16px, env(safe-area-inset-right, 0px)); padding-block: 28px 80px; display: grid; grid-template-columns: 250px minmax(0, 1fr); gap: 40px; }
@media (max-width: 900px) { .wrap { grid-template-columns: minmax(0, 1fr); gap: 20px; } aside { position: static !important; max-height: none !important; } aside .ng .t { display: none; } }
aside { position: sticky; top: calc(env(safe-area-inset-top, 0px) + 16px); align-self: start; max-height: calc(100vh - 32px); overflow-y: auto; display: flex; flex-direction: column; gap: 12px; font-size: 14px; }
aside label { font-size: 12px; text-transform: uppercase; letter-spacing: .08em; color: var(--muted); }
aside input { width: 100%; padding: 7px 10px; border: 1px solid var(--line); border-radius: 6px; background: var(--panel); color: var(--fg); font: inherit; }
aside input:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
.ng { display: flex; flex-direction: column; }
.ng a { text-decoration: none; color: var(--fg); padding: 2px 8px; border-radius: 4px; }
.ng a.g { font-weight: 600; }
.ng a.t { font-family: var(--mono); font-size: 12.5px; color: var(--muted); padding-left: 18px; }
.ng a:hover, .ng a:focus-visible { background: var(--accent-soft); color: var(--accent); outline: none; }
main { min-width: 0; display: flex; flex-direction: column; gap: 56px; }
h1, h2, h3 { font-family: var(--head); font-weight: 600; text-wrap: balance; margin: 0; }
h1 { font-size: 36px; line-height: 1.15; }
h2 { font-size: 28px; }
h3 { font-size: 21px; }
h3 code { font-size: 20px; }
h4, h5, h6 { margin: 14px 0 6px; font-size: 15px; }
p { margin: 0 0 8px; max-width: 76ch; }
code { font-family: var(--mono); font-size: .86em; }
a { color: var(--accent); }
.intro { display: flex; flex-direction: column; gap: 12px; }
.intro .meta { font-family: var(--mono); font-size: 12.5px; color: var(--muted); }
.stats { display: flex; flex-wrap: wrap; gap: 8px 28px; }
.stats div { display: flex; flex-direction: column; }
.stats b { font-family: var(--head); font-size: 26px; font-variant-numeric: tabular-nums; }
.stats span { font-size: 13px; color: var(--muted); }
.howto { background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 14px 18px; font-size: 15px; }
.howto ol { margin: 6px 0 0; padding-left: 20px; display: flex; flex-direction: column; gap: 4px; }
.group { display: flex; flex-direction: column; gap: 22px; scroll-margin-top: 12px; }
.gh { display: flex; flex-direction: column; gap: 8px; border-bottom: 2px solid var(--fg); padding-bottom: 12px; }
.role { color: var(--muted); font-size: 16.5px; }
.kv { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr); gap: 6px 24px; margin: 0; }
@media (max-width: 700px) { .kv { grid-template-columns: minmax(0, 1fr); } }
.kv dt { font-size: 11.5px; text-transform: uppercase; letter-spacing: .08em; color: var(--muted); }
.kv dd { margin: 0; font-size: 14.5px; }
.kv .tl { display: flex; flex-wrap: wrap; gap: 4px 10px; }
.adding { background: var(--panel); border: 1px solid var(--line); border-left: 3px solid var(--req); border-radius: 6px; padding: 10px 16px; }
.adding summary { cursor: pointer; font-weight: 600; }
.adding summary .src { font-weight: 400; font-size: 12.5px; color: var(--muted); margin-left: 6px; font-family: var(--mono); }
.adding .md { margin-top: 8px; font-size: 15px; }
.pending { font-size: 14px; color: var(--muted); border: 1px dashed var(--line); border-radius: 6px; padding: 10px 14px; }
.trait { display: flex; flex-direction: column; gap: 10px; scroll-margin-top: 12px; }
.th { display: flex; flex-direction: column; gap: 6px; }
.th h3 code { color: var(--accent); }
.meta { font-size: 13.5px; color: var(--muted); }
.path { font-family: var(--mono); font-size: 12.5px; color: var(--muted); overflow-wrap: anywhere; }
.warn { color: var(--warn); }
pre.sig { margin: 0; background: var(--code-bg); border-radius: 6px; padding: 9px 12px; overflow-x: auto; font-size: 13px; line-height: 1.5; }
pre.sig code { font-size: 13px; white-space: pre; }
pre.head { border-left: 3px solid var(--accent); }
.md { font-size: 15px; }
/* Long paths and names wrap rather than widen the page on phones. */
.md code, .ret code, .mn, .mn code { overflow-wrap: anywhere; min-width: 0; }
.md ul, .md ol { margin: 4px 0 8px; padding-left: 22px; }
.md li { margin: 2px 0; }
.md pre { background: var(--code-bg); border-radius: 6px; padding: 9px 12px; overflow-x: auto; font-size: 13px; }
.lead { font-size: 16px; }
.missing { color: var(--warn); font-style: italic; font-size: 14px; }
.sh { font-family: var(--head); font-size: 17px; margin: 14px 0 0; border-bottom: 1px solid var(--line); padding-bottom: 4px; }
.sh .n { font-family: var(--mono); font-size: 13px; color: var(--muted); font-weight: 400; }
.mem { background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 12px 16px; display: flex; flex-direction: column; gap: 8px; min-width: 0; scroll-margin-top: 12px; }
.mem:target { border-color: var(--accent); box-shadow: 0 0 0 2px var(--accent-soft); }
.mh { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }
.mn { text-decoration: none; }
.mn code { font-size: 15px; font-weight: 600; color: var(--fg); }
.bd { font-size: 11.5px; letter-spacing: .03em; padding: 1px 7px; border-radius: 10px; border: 1px solid var(--line); color: var(--muted); }
.bd.req { background: var(--req-soft); color: var(--req); border-color: transparent; }
.bd.def { color: var(--muted); }
.bd.test { background: var(--test-soft); color: var(--test); border-color: transparent; }
.bd.cfg { font-family: var(--mono); font-size: 11px; }
.tbl { overflow-x: auto; border: 1px solid var(--line); border-radius: 6px; background: var(--panel); }
table { border-collapse: collapse; width: 100%; font-size: 14px; }
th, td { text-align: left; vertical-align: top; padding: 6px 10px; border-bottom: 1px solid var(--line); }
tr:last-child td { border-bottom: 0; }
th { font-size: 11.5px; text-transform: uppercase; letter-spacing: .07em; color: var(--muted); font-weight: 600; white-space: nowrap; }
.params td:first-child { white-space: nowrap; }
.params code { font-size: 12.5px; }
.ret { font-size: 14px; margin: 0; }
.ret .k { font-size: 11.5px; text-transform: uppercase; letter-spacing: .07em; color: var(--muted); margin-right: 6px; }
.hide { display: none !important; }
.nores { color: var(--muted); font-size: 14px; }
@media (prefers-reduced-motion: no-preference) { html { scroll-behavior: smooth; } }
'''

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
