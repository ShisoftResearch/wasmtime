#!/usr/bin/env python3
# Part of scripts/interface-reference: see build.sh.
"""Generate the Component Implementation Reference page, and check that every implementation is documented.

usage: gen_impl.py <repo-root> <commit> <src.json> <out.html> <interface-reference-url>

Reads src.json's "impl_types" (impl_types.py, called by extract.py) and "traits".
One section per component, in the interface reference's order (common.GROUPS);
the addressing and storage components are split into the same families as the
interface graphs (common.graphs_of). Each family opens with a comparison table
(one row per implementation: how it is selected, the associated types and
consts it sets, the optional sub-traits it implements); then one card per
implementation: its definition, doc, fields, and per impl the members it
provides (its own body, or the trait default) and the types and consts it sets.
Every fact comes from the code; the prose comes from the code's `///` docs.
Trait names link to <interface-reference-url>#t-<Trait> (gen.py's anchors).

Prints `ok impls=N fields=M members=K aliases=A documented=P%`; exits 1 when an
implementing type, a field, a blanket impl or a `Selected*` alias has no doc.
"""
import json
import re
import sys

from common import CSS, GROUPS, e, graphs_of, inline, md

REPO, COMMIT, SRC, OUT, IFACE = sys.argv[1:6]
D = json.load(open(SRC))
TR = D["traits"]
IT = D["impl_types"]
TYPES = {t["name"]: t for t in IT["types"]}

# ---------- families: the interface reference's groups, split like its graphs ----------
FAMS = []  # (group id, family id, title, traits)
for g in GROUPS:
    for fid, title, traits, _main, _opts in graphs_of(g):
        FAMS.append((g[0], fid, title, traits))
TRAIT_FAM = {}
for i, (_, fid, _, traits) in enumerate(FAMS):
    for t in traits:
        TRAIT_FAM.setdefault(t, i)
TRAIT_GROUP = {t: FAMS[i][0] for t, i in TRAIT_FAM.items()}


def home_fam(t):
    return min(TRAIT_FAM[i["trait"]] for i in t["impls"])


def type_id(name):
    return "i-" + {"!": "never", "()": "unit", "bool": "bool"}.get(name, name)


def type_label(name):
    return name


def def_of(t):
    """(definition, the struct an alias names or the definition itself)."""
    d = t["def"]
    return d, (d.get("target", d) if d else None)


def file_line(t):
    d = t["def"]
    if d:
        return d["file"], d["line"]
    i = t["impls"][0]
    return i["file"], i["line"]


# ---------- small formatting helpers ----------
def code_val(v):
    """A value as wrappable code: a line may break after `::`."""
    return "<code>" + e(v).replace("::", "::<wbr>") + "</code>"


def short(v):
    """A value with its `crate::..::`/`super::..::` path prefix dropped (the code names it in full)."""
    return re.sub(r"\b(?:crate|super|self)(?:::[A-Za-z_][A-Za-z_0-9]*)*::", "", v)


def cond_txt(c):
    c = re.sub(r'feature\s*=\s*"([^"]+)"', r"\1", c)
    return " ".join(c.split())


def conds_html(cs, none="always"):
    cs = [c for c in cs if c]
    if not cs:
        return f'<span class="muted">{none}</span>'
    return " ".join(f'<span class="bd cfg">{e(cond_txt(c))}</span>' for c in cs)


def trait_link(t):
    return f'<a class="tr" href="{e(IFACE)}#t-{e(t)}"><code>{e(t)}</code></a>'


def member_link(t, m):
    return f'<a href="{e(IFACE)}#{e(t)}-{e(m)}"><code>{e(m)}</code></a>'


def type_link(n):
    return f'<a href="#{e(type_id(n))}"><code>{e(type_label(n))}</code></a>'


def doc_html(d):
    return md(d) if d else '<p class="missing">Not documented yet.</p>'


def labelled(doc, label):
    """The text of a `**Label:** ...` paragraph of a doc, or ''."""
    for p in re.split(r"\n\s*\n", doc or ""):
        p = " ".join(p.split())
        m = re.match(r"\*\*" + re.escape(label) + r":?\*\*:?\s*(.*)$", p)
        if m:
            return m.group(1)
    return ""


def first_sentence(s):
    m = re.match(r"(.+?\.)(?=\s+[A-Z(`]|$)", s)
    return m.group(1) if m else s


def summary(doc):
    """The doc's first paragraph."""
    p = re.split(r"\n\s*\n", doc or "")[0]
    return " ".join(p.split())


# ---------- facts per type ----------
ALIASES = IT["aliases"]
ALIAS_NAMES = {a["name"] for a in ALIASES}


def alias_arm_txt(a):
    if a["arm"] is None:
        return ""
    if a["arm"] == "_":
        return "otherwise"
    return cond_txt(a["arm"])


def named_by():
    """type name -> [(implementing type, trait, associated type)] that set it as an associated type (through aliases too)."""
    res = {}
    for t in IT["types"]:
        for i in t["impls"]:
            for it in i["items"]:
                if it["kind"] != "type" or not it["value"]:
                    continue
                v = re.sub(r"<.*>$", "", short(it["value"])).split("::")[-1].strip()
                for x in [v]:
                    if x in TYPES and x != t["name"]:
                        res.setdefault(x, []).append((t["name"], i["trait"], it["name"]))
    return {k: sorted(set(v)) for k, v in res.items()}


NAMED_BY = named_by()


def selected_by_html(t):
    facts = []
    for a in ALIASES:
        if a["target_name"] == t["name"]:
            arm = alias_arm_txt(a)
            facts.append(f'<code>{e(a["name"])}</code>' + (f' <span class="muted">when</span> <code>{e(arm)}</code>' if arm else ""))
    # A type a `Selected*` alias names is selected by that alias; the types that name it back
    # (a staging type's `Addressing = Self`) do not select it.
    for u, tr, assoc in ([] if facts else NAMED_BY.get(t["name"], [])):
        facts.append(f'{type_link(u)}<span class="muted">’s</span> <code>{e(tr)}::{e(assoc)}</code>')
    if facts:  # the code's own selection facts; else the first sentence of the doc's **Selected by:**
        return '<div class="facts">' + "<br>".join(facts) + "</div>"
    doc = (t["def"] or {}).get("doc") or " ".join(i["doc"] for i in t["impls"] if i["doc"])
    s = labelled(doc, "Selected by")
    return f'<div class="sel">{inline(first_sentence(s))}</div>' if s else '<span class="muted">–</span>'


def const_type(ti):
    m = re.match(r".*?\bconst\s+[A-Za-z_0-9]+\s*:\s*(.+)$", ti["sig"])
    return m.group(1).strip() if m else ""


def show(val, ti):
    """A value as the table shows it: path prefixes dropped, and `T::V` as `V` when T is the const's declared type."""
    v = short(val)
    t = const_type(ti) if ti["kind"] == "const" else ""
    if t and re.fullmatch(re.escape(t) + r"::[A-Za-z_0-9]+", v):
        v = v[len(t) + 2:]
    return v


def impl_sets(i):
    """name -> (value, from trait default?) for the impl's associated types and consts, trait defaults included."""
    own = {it["name"]: it for it in i["items"] if it["kind"] in ("type", "const")}
    res = {}
    for ti in TR[i["trait"]]["items"]:
        if ti["kind"] not in ("type", "const"):
            continue
        if ti["name"] in own and own[ti["name"]]["value"] is not None:
            res[ti["name"]] = (own[ti["name"]]["value"], False, own[ti["name"]])
        elif ti.get("default") is not None:
            res[ti["name"]] = (ti["default"], True, ti)
    return res


# ---------- the comparison table of a family ----------
def family_table(fi):
    gid, fid, title, traits = FAMS[fi]
    rows = [t for t in IT["types"] if any(i["trait"] in traits for i in t["impls"])]
    rows.sort(key=lambda t: (home_fam(t) != fi, file_line(t)))
    if not rows:
        return "", rows
    # columns: associated types and consts of the family's traits (in trait order), then sub-traits
    sets = {t["name"]: {} for t in rows}
    impl_of = {t["name"]: {} for t in rows}
    for t in rows:
        for i in t["impls"]:
            if i["trait"] in traits:
                impl_of[t["name"]].setdefault(i["trait"], []).append(i)
                for k, v in impl_sets(i).items():
                    sets[t["name"]][(i["trait"], k)] = v
    cols = []
    for tr in traits:
        for ti in TR[tr]["items"]:
            if ti["kind"] in ("type", "const") and not ti["test_only"] and any((tr, ti["name"]) in sets[r["name"]] for r in rows):
                cols.append((tr, ti["name"], ti["kind"], ti))
    subs = [tr for tr in traits if any(tr in impl_of[r["name"]] for r in rows)]

    def cell(r, c):
        v = sets[r["name"]].get((c[0], c[1]))
        if v is None:
            return "–", '<span class="muted">–</span>'
        val, dflt, _ = v
        key = ("d:" if dflt else "") + show(val, c[3])
        h = code_val(show(val, c[3]))
        return key, (f'<span class="dflt" title="trait default">{h}</span>' if dflt else h)

    def sub_cell(r, tr):
        ims = impl_of[r["name"]].get(tr)
        if not ims:
            return "no", '<span class="muted">–</span>'
        cs = sorted({cond_txt(c) for i in ims for c in i["conds"]})
        key = "yes|" + "|".join(cs)
        return key, '<span class="yes">✓</span>' + ("".join(f' <span class="bd cfg">{e(c)}</span>' for c in cs) if cs else "")

    vcols, uniform, uniform_impl = [], [], []
    for c in cols:
        cells = [cell(r, c) for r in rows]
        if len(rows) > 1 and len({k for k, _ in cells}) == 1:
            uniform.append((f'{member_link(c[0], c[1])} = {cells[0][1]}'))
        else:
            vcols.append((member_link(c[0], c[1]), cells))
    for tr in subs:
        cells = [sub_cell(r, tr) for r in rows]
        if len(rows) > 1 and len({k for k, _ in cells}) == 1:
            uniform_impl.append(trait_link(tr) + (cells[0][1].replace('<span class="yes">✓</span>', "") if cells[0][0] != "no" else ""))
        else:
            vcols.append((f'<span class="ck">impl</span> {trait_link(tr)}', cells))
    cconds = []
    for r in rows:
        d, _ = def_of(r)
        cs = d["conds"] if d else sorted({c for i in r["impls"] for c in i["conds"]})
        cconds.append(("|".join(cs), conds_html(cs)))
    ccol = not (len(rows) > 1 and len({k for k, _ in cconds}) == 1)
    if not ccol:
        uniform.insert(0, "compiled " + cconds[0][1])
    head = "<th>Implementation</th><th>Selected by</th>" + ("<th>Compiled when</th>" if ccol else "") + "".join(f"<th>{h}</th>" for h, _ in vcols)
    body = []
    for k, r in enumerate(rows):
        away = "" if home_fam(r) == fi else '<div class="away">card in ' + e(FAMS[home_fam(r)][2]) + "</div>"
        tds = f'<td class="nm">{type_link(r["name"])}{away}</td><td class="sb">{selected_by_html(r)}</td>' + (f"<td>{cconds[k][1]}</td>" if ccol else "")
        tds += "".join(f"<td>{cells[k][1]}</td>" for _, cells in vcols)
        body.append(f"<tr>{tds}</tr>")
    uni = ""
    if uniform or uniform_impl:
        uni = '<div class="uniform"><span class="k">Same for every row</span><ul>' + "".join(f"<li>{u}</li>" for u in uniform)
        uni += (f'<li>implements {", ".join(uniform_impl)}</li>' if uniform_impl else "") + "</ul></div>"
    tab = f'<div class="tbl cmp"><table><thead><tr>{head}</tr></thead><tbody>{"".join(body)}</tbody></table></div>{uni}'
    return tab, rows


def blanket_block(traits):
    bs = [b for b in IT["blanket"] if b["trait"] in traits]
    if not bs:
        return ""
    items = "".join(
        f'<li><pre class="sig"><code>{e(b["head"])}</code></pre><span class="path">{e(b["file"])}:{b["line"]}</span>'
        f'<div class="md">{doc_html(b["doc"])}</div></li>' for b in bs)
    return f'<div class="blanket"><h4 class="sh">Blanket impls <span class="n">{len(bs)}</span></h4><ul>{items}</ul></div>'


def tests_block(traits):
    ts = [t for t in IT["tests"] if t["trait"] in traits]
    if not ts:
        return ""
    lis = "".join(f'<li><code>{e(short(t["type"]))}</code> · {trait_link(t["trait"])} · <span class="path">{e(t["file"])}:{t["line"]}</span></li>' for t in ts)
    return f'<details class="tests"><summary>Test-only implementations <span class="n">{len(ts)}</span></summary><ul>{lis}</ul></details>'


# ---------- one card per implementation ----------
def inline_field(d, f):
    """A field declared on its type's head line (`struct X(u32);`): it cannot carry its own `///`."""
    return d["shape"] == "tuple" and f["line"] == d["line"]


def field_doc_html(d, f):
    if not f["doc"] and inline_field(d, f):
        return '<p class="muted">Declared on the type\'s line; described in the type doc.</p>'
    return doc_html(f["doc"])


def fields_table(d):
    if not d or not d["fields"]:
        return ""
    var = d["shape"] == "variants"
    rows = "".join(
        f'<tr><td><code>{e(f["name"])}</code>{"".join(f" <span class=\"bd cfg\">{e(cond_txt(a[6:-2]))}</span>" for a in f["attrs"] if a.startswith("#[cfg("))}</td>'
        f'<td><code>{e(short(f["type"])) if f["type"] else "–"}</code></td><td class="md">{field_doc_html(d, f)}</td></tr>'
        for f in d["fields"])
    h = "Variant" if var else "Field"
    return (f'<h4 class="sh">{"Variants" if var else "Fields"} <span class="n">{len(d["fields"])}</span></h4>'
            f'<div class="tbl fields"><table><thead><tr><th>{h}</th><th>{"Payload" if var else "Type"}</th><th>Doc</th></tr></thead><tbody>{rows}</tbody></table></div>')


def impl_block(t, i):
    trait = i["trait"]
    titems = TR[trait]["items"]
    own = {}
    for it in i["items"]:
        own.setdefault(it["name"], it)
    sets = impl_sets(i)
    srows, mrows = [], []
    for ti in titems:
        if ti["kind"] in ("type", "const"):
            if ti["name"] not in sets:
                continue
            val, dflt, src = sets[ti["name"]]
            o = own.get(ti["name"])
            tag = '<span class="bd def">trait default</span>' if dflt else ('<span class="bd own">own</span>' + (f' <span class="bd mac">{e(o["via"])}!</span>' if o and o["via"] else ""))
            tst = ' <span class="bd test">test only</span>' if (o or ti)["test_only"] else ""
            d = o["doc"] if o and not dflt else ""
            srows.append((f'<tr><td><span class="ck">{ti["kind"]}</span> {member_link(trait, ti["name"])}{tst}</td><td><code>{e(show(val, ti))}</code></td><td>{tag}</td>', f'<td class="md">{md(d) if d else ""}</td></tr>', bool(d)))
        else:
            o = own.get(ti["name"])
            tst = ' <span class="bd test">test only</span>' if ti["test_only"] else ""
            if o:
                tag = '<span class="bd own">own body</span>' + (f' <span class="bd mac">{e(o["via"])}!</span>' if o["via"] else "")
                d = o["doc"]
            elif ti["has_default"]:
                tag, d = '<span class="bd def">trait default</span>', ""
            else:
                tag, d = '<span class="bd warn">not found</span>', ""
            mrows.append((f'<tr><td>{member_link(trait, ti["name"])}{tst}</td><td>{tag}</td>', f'<td class="md">{md(d) if d else ""}</td></tr>', bool(d)))
    via = []
    if i["via_alias"]:
        via.append(f'on <code>{e(i["via_alias"])}</code>')
    if i.get("macro"):
        via.append(f'by <code>{e(i["macro"])}!</code>')
    def tab(cls, heads, note, rows):
        if not rows:
            return ""
        withn = any(r[2] for r in rows)
        hs = "".join(f"<th>{h}</th>" for h in heads) + (f"<th>{note}</th>" if withn else "")
        b = "".join(a + (n if withn else "</tr>") for a, n, _ in rows)
        return f'<div class="tbl {cls}"><table><thead><tr>{hs}</tr></thead><tbody>{b}</tbody></table></div>'
    stab = tab("sets", ("Sets", "Value", "From"), "Note", srows)
    mtab = tab("mems", ("Method", "Body"), "How this impl meets the contract", mrows)
    nown = sum(1 for ti in titems if ti["kind"] == "fn" and ti["name"] in own)
    ndef = sum(1 for ti in titems if ti["kind"] == "fn" and ti["name"] not in own and ti["has_default"])
    return f'''<div class="impl">
<div class="ih"><span class="k">impl</span> {trait_link(trait)} <span class="muted">for</span> <code>{e(type_label(t["name"]))}</code>{" " + " ".join(via) if via else ""}
<span class="path">{e(i["file"])}:{i["line"]}</span> {conds_html(i["conds"], "")}<span class="cnt">{nown} own, {ndef} default</span></div>
{f'<div class="md">{md(i["doc"])}</div>' if i["doc"] else ""}
{stab}{mtab}
</div>'''


def card(t):
    d, f = def_of(t)
    fl, ln = file_line(t)
    head = f'<pre class="sig head"><code>{e(d["head"])}</code></pre>' if d else ""
    conds = d["conds"] if d else []
    doc = d["doc"] if d else ""
    tgt = ""
    if d and f is not d:
        tgt = (f'<p class="meta">Names <code>{e(f["head"])}</code> · <span class="path">{e(f["file"])}:{f["line"]}</span></p>'
               f'<div class="md">{doc_html(f["doc"])}</div>')
    impls = "".join(impl_block(t, i) for i in t["impls"])
    defn = (f'<span class="path">{e(fl)}:{ln}</span> · compiled {conds_html(conds)}' if d
            else f'<span class="muted">a built-in type: the docs are on its impl blocks</span>')
    search = e(f'{t["name"]} {" ".join(i["trait"] for i in t["impls"])} {summary(doc)[:300]}'.lower())
    return f'''<section class="card" id="{e(type_id(t["name"]))}" data-s="{search}">
<header class="th"><h3><code>{e(type_label(t["name"]))}</code></h3>{head}
<p class="meta">{defn} · implements {" ".join(trait_link(x) for x in dict.fromkeys(i["trait"] for i in t["impls"]))}</p></header>
{f'<div class="md lead">{doc_html(doc)}</div>' if d else ""}
{tgt}
{fields_table(f)}
<h4 class="sh">Trait impls <span class="n">{len(t["impls"])}</span></h4>
{impls}
</section>'''


# ---------- aliases ----------
def alias_group(a):
    if a["target_name"] in TYPES:
        return FAMS[home_fam(TYPES[a["target_name"]])][0]
    m = re.search(r"\bas\s+([A-Za-z_0-9]+)\s*>", a["target"])
    if m and m.group(1) in TRAIT_GROUP:
        return TRAIT_GROUP[m.group(1)]
    for t in IT["types"]:  # an alias of a non-component type: the component of the types defined beside it
        if t["def"] and t["def"]["file"] == a["file"]:
            return FAMS[home_fam(t)][0]
    return GROUPS[0][0]


def alias_block(gid):
    al = [a for a in ALIASES if alias_group(a) == gid]
    if not al:
        return ""
    rows = "".join(
        f'<tr><td><code>{e(a["name"])}</code></td><td>{conds_html([a["arm"]] if a["arm"] not in (None, "_") else [], "always" if a["arm"] is None else "otherwise")}</td>'
        f'<td>{type_link(a["target_name"]) if a["target_name"] in TYPES else "<code>" + e(short(a["target"])) + "</code>"}</td>'
        f'<td class="md">{doc_html(a["doc"])}</td><td class="path">{e(a["file"])}:{a["line"]}</td></tr>' for a in al)
    return (f'<h4 class="sh">Build selection: <code>Selected*</code> aliases <span class="n">{len(al)}</span></h4>'
            f'<div class="tbl aliases"><table><thead><tr><th>Alias</th><th>Arm</th><th>Names</th><th>Doc</th><th>Where</th></tr></thead><tbody>{rows}</tbody></table></div>')


# ---------- sections ----------
CARDS = {i: [] for i in range(len(FAMS))}
for t in IT["types"]:
    CARDS[home_fam(t)].append(t)
for k in CARDS:
    CARDS[k].sort(key=file_line)


def group_block(g):
    gid, title, role = g[0], g[1], g[2]
    fams = [i for i, f in enumerate(FAMS) if f[0] == gid]
    parts = []
    for fi in fams:
        _, fid, ftitle, traits = FAMS[fi]
        tab, rows = family_table(fi)
        if not rows and not blanket_block(traits):
            continue
        h = f'<h3 class="fam">{e(ftitle)}</h3>' if len(fams) > 1 else ""
        tl = " ".join(trait_link(t) for t in traits)
        parts.append(f'''<div class="family" id="f-{e(fid)}">{h}
<p class="meta">Traits: {tl}</p>
{tab}{blanket_block(traits)}{tests_block(traits)}
{"".join(card(t) for t in CARDS[fi])}
</div>''')
    n = sum(len(CARDS[fi]) for fi in fams)
    return f'''<section class="group" id="{gid}">
<div class="gh"><h2>{title}</h2><p class="role">{role}</p>
<p class="meta">{n} implementation{"s" if n != 1 else ""} · interface: <a href="{e(IFACE)}#{e(gid)}">{e(title)} in the interface reference</a></p></div>
{alias_block(gid)}
{"".join(parts)}
</section>'''


# ---------- the documentation check ----------
undoc = []
nf = nmem = nmemdoc = nimpl = ninline = 0
for t in IT["types"]:
    d, f = def_of(t)
    if d:
        if not d["doc"]:
            undoc.append(f'type {t["name"]} {d["file"]}:{d["line"]}')
        for x in (f or d)["fields"]:
            nf += 1
            if not x["doc"] and inline_field(f or d, x):
                ninline += 1  # a one-line tuple struct's field: a `///` would need a code change; the type doc covers it
            elif not x["doc"]:
                undoc.append(f'field {t["name"]}.{x["name"]} {(f or d)["file"]}:{x["line"]}')
    for i in t["impls"]:
        nimpl += 1
        if not d and not i["doc"]:
            undoc.append(f'impl {i["trait"]} for {t["name"]} {i["file"]}:{i["line"]}')
        for it in i["items"]:
            nmem += 1
            nmemdoc += bool(it["doc"])
for b in IT["blanket"]:
    if not b["doc"]:
        undoc.append(f'blanket impl {b["trait"]} {b["file"]}:{b["line"]}')
for a in ALIASES:
    if not a["doc"]:
        undoc.append(f'alias {a["name"]} {a["file"]}:{a["line"]}')
ntypes = len(IT["types"])
total = ntypes + nf + len(IT["blanket"]) + len(ALIASES)
pct = 100 * (total - len(undoc)) / total
pct_s = "100" if not undoc else f"{min(pct, 99.9):.1f}"
shape = [t["name"] for t in IT["types"] if t["def"] and not labelled(t["def"]["doc"], "Selected by")]

nav = "".join(
    f'<div class="ng"><a class="g" href="#{g[0]}">{g[1]}</a>'
    + "".join(f'<a class="t" href="#{e(type_id(t["name"]))}">{e(type_label(t["name"]))}</a>'
              for fi, f in enumerate(FAMS) if f[0] == g[0] for t in CARDS[fi]) + "</div>"
    for g in GROUPS)
body = "\n".join(group_block(g) for g in GROUPS)

CSS2 = r'''
/* Implementation reference: a comparison table per family, then one card per implementation. */
.muted { color: var(--muted); }
.family { display: flex; flex-direction: column; gap: 14px; }
h3.fam { font-size: 22px; margin-top: 8px; }
.family { scroll-margin-top: 12px; }
.card { background: var(--panel); border: 1px solid var(--line); border-radius: 10px; padding: 16px 18px; display: flex; flex-direction: column; gap: 10px; min-width: 0; scroll-margin-top: 12px; }
.card:target { border-color: var(--accent); box-shadow: 0 0 0 2px var(--accent-soft); }
.card .th h3 code { color: var(--accent); }
.cmp table { font-size: 13.5px; }
.cmp td.nm { font-weight: 600; }
.cmp td.nm a { white-space: nowrap; }
.cmp .away { font-weight: 400; font-size: 12px; color: var(--muted); }
.cmp td.sb { min-width: 200px; max-width: 300px; }
.cmp .sel { font-size: 13.5px; }
.cmp .facts { font-size: 13px; }
.cmp th { white-space: nowrap; }
.cmp th a { text-transform: none; letter-spacing: 0; }
.cmp td { max-width: 240px; }
.cmp td code { overflow-wrap: normal; }
.cmp .facts { color: var(--fg); }
.cmp .facts .muted { color: var(--muted); }
.ck { font-size: 10.5px; text-transform: uppercase; letter-spacing: .07em; color: var(--muted); font-weight: 600; }
.yes { color: var(--req); font-weight: 600; }
.dflt code { color: var(--muted); font-style: italic; }
.uniform { font-size: 13.5px; }
.uniform ul { margin: 2px 0 0; padding-left: 18px; columns: 2 320px; column-gap: 28px; }
.uniform li { break-inside: avoid; }
.uniform .k, .ih .k { font-size: 11px; text-transform: uppercase; letter-spacing: .07em; color: var(--muted); margin-right: 4px; font-weight: 600; }
.impl { border-top: 1px solid var(--line); padding-top: 10px; display: flex; flex-direction: column; gap: 8px; }
.ih { display: flex; flex-wrap: wrap; gap: 4px 8px; align-items: baseline; font-size: 15px; }
.ih .cnt { margin-left: auto; font-size: 12.5px; color: var(--muted); font-variant-numeric: tabular-nums; }
.tr code { font-weight: 600; }
.bd.own { background: var(--accent-soft); color: var(--accent); border-color: transparent; }
.bd.mac { font-family: var(--mono); font-size: 11px; }
.bd.warn { color: var(--warn); }
.fields td:first-child, .sets td:first-child, .mems td:first-child { white-space: nowrap; }
.fields td.md p, .mems td.md p, .sets td.md p, .aliases td.md p { margin: 0 0 4px; }
.fields td.md, .mems td.md, .aliases td.md { min-width: 260px; font-size: 14px; }
.sets td:nth-child(2) { min-width: 120px; }
.blanket ul, .tests ul { margin: 4px 0; padding-left: 20px; display: flex; flex-direction: column; gap: 6px; font-size: 14px; }
.blanket li { display: flex; flex-direction: column; gap: 4px; }
.tests { font-size: 14px; color: var(--muted); }
.tests summary { cursor: pointer; }
.tests .n, .card .n { font-family: var(--mono); font-size: 12.5px; }
'''

JS = r'''
(function(){
  var q = document.getElementById('q'), info = document.getElementById('qinfo');
  if (!q) return;
  var cards = Array.prototype.slice.call(document.querySelectorAll('section.card'));
  q.addEventListener('input', function(){
    var v = q.value.trim().toLowerCase(), shown = 0;
    cards.forEach(function(c){ var ok = !v || c.getAttribute('data-s').indexOf(v) >= 0; c.classList.toggle('hide', !ok); if (ok) shown++; });
    info.textContent = v ? (shown + ' matching implementations') : '';
  });
})();
'''

nfam = sum(1 for fi in range(len(FAMS)) if CARDS[fi])
page = f'''<title>Component Implementation Reference</title>
<meta name="claude:viewport-fit-sides" content="cover">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=JetBrains+Mono:wght@400;600&family=Source+Sans+3:wght@400;600&family=Source+Serif+4:opsz,wght@8..60,600&display=swap">
<style>{CSS}{CSS2}</style>
<div class="wrap">
<aside>
<div><label for="q">Filter implementations</label><input id="q" type="search" placeholder="name, trait or word, e.g. undo" autocomplete="off"><div id="qinfo" class="nores"></div></div>
<nav aria-label="Components">{nav}</nav>
</aside>
<main>
<section class="intro">
<span class="meta">main line at {e(COMMIT)} · generated from the implementing types, their impls and their doc comments</span>
<h1>Component Implementation Reference</h1>
<p>The companion to the <a href="{e(IFACE)}">Component Interface Reference</a>. That page lists each component's traits; this one lists the types that implement them: how a build or a store selects each one, the associated types and constants it sets, which optional sub-traits it implements, its state, and for every trait it implements which members it provides itself and which it takes from the trait's default.</p>
<div class="stats"><div><b>{ntypes}</b><span>implementations</span></div><div><b>{nimpl}</b><span>trait impls</span></div><div><b>{nf}</b><span>fields</span></div><div><b>{nmem}</b><span>impl members</span></div><div><b>{pct_s}%</b><span>documented</span></div></div>
<div class="howto"><b>Reading this page</b><ol>
<li>Each component opens with its <code>Selected*</code> aliases (how a build picks an implementation) and a comparison table per family: one row per implementation. A column whose value is the same in every row moves to the <i>Same for every row</i> line under the table. Values in <span class="dflt"><code>italics</code></span> are the trait's default.</li>
<li>Each card gives the type's definition, its doc (what it is, what selects it, how it differs from its siblings, its state, its hot-path cost, the manual section), its fields, and one block per trait impl.</li>
<li>In an impl block, <span class="bd own">own body</span> marks a member the type writes itself, <span class="bd def">trait default</span> one it inherits. The note column says how this implementation meets the trait's contract where that is not obvious.</li>
<li>Trait and member names link to the interface reference.</li>
</ol></div>
</section>
{body}
</main>
</div>
<script>{JS}</script>
'''
open(OUT, "w").write(page)
status = "ok" if not undoc else "FAIL"
print(f"{status} impls={ntypes} fields={nf} members={nmem} aliases={len(ALIASES)} documented={pct_s}%")
print(f"  trait impls={nimpl} (blanket {len(IT['blanket'])}, test-only listed {len(IT['tests'])}), families={nfam}, "
      f"impl members with a doc={nmemdoc}, one-line tuple fields covered by the type doc={ninline}, "
      f"types without a **Selected by:** paragraph={len(shape)}")
for u in undoc:
    print("  undocumented:", u)
sys.exit(1 if undoc else 0)
