# Part of scripts/interface-reference: see build.sh. Imported by gen.py.
"""Interface graphs: one inline SVG per component, generated from src.json.

Everything drawn comes from the code facts extract.py records (trait heads,
associated-type and method signatures, impl headers, `Selected*` aliases),
never from doc comments, plus the one commented table RUN_TIME_CHOICE below,
which quotes the manual. The layout is a deterministic layered grid:

    other components' traits / traits outside the reference   (top)
    the component's traits, supertraits above their sub-traits
    implementations (production only; test-only impls are counted)
    Selected* aliases and run-time choices                     (bottom)

Every arrow points from the dependent to what it names: sub-trait to
supertrait, implementation to trait, owner to the trait bounding its
associated type, alias to what it selects. Many supertraits of one umbrella
(the durable tier's capability groups) are drawn in a frame, wrapped into rows;
a chain of groups (each the supertrait of the next) is drawn in vtable order.
"""
import html
import re

E = lambda s: html.escape(s, quote=True)

# Run-time choices: the components whose implementation is not named by a
# `Selected*` alias but picked while the program runs. Quoted from the manual,
# docs/shisoft/component-manuals/00-overview.md, 0.1 (component map) and
# 0.1.2 (dispatch); the code has no alias to read this from.
#   trait whose implementations are chosen: (chooser, how)
RUN_TIME_CHOICE = {
    # "none: each checked store binds one, dispatched by `dispatch_collector!`"
    "PersistentCollector": ("store's collector config", "run time: dispatch_collector!"),
    # "`TransactionStorageConfig` per Store (run time)"; `Box<dyn TxDurableLogBackend>`
    "TxDurableLogBackend": ("TransactionStorageConfig", "run time, per Store: Box<dyn>"),
}

# Bounds that name std / core marker traits carry no component structure.
STD = {"Clone", "Copy", "Debug", "Default", "Send", "Sync", "Sized", "Eq", "PartialEq", "Ord",
       "PartialOrd", "Hash", "Any", "Fn", "FnMut", "FnOnce", "Iterator", "Into", "From", "AsRef"}

# Geometry (px at the drawn scale). Text: names 12.5px, everything else 11px.
MAXW = 900
FRAME_MIN = 8      # an umbrella with this many in-graph supertraits draws them in a frame
MARGIN = 24
GAPX = 22
GAP0 = 46          # starting vertical gap between rows; grows where labels need room
# Font size per text class; a monospace advance is ~0.6em, 0.61em is used to stay conservative.
FS = {"nm": 12.5, "ln": 12, "mu": 11}
CW_TXT = 11 * 0.61
PADX = 10
LINE0, LINE = 18, 15


# ---------- parsing (signatures, heads) ----------
def split_top(s, sep=","):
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


def angle(s, i):
    """s[i] == '<': index after the matching '>'."""
    depth = 0
    for j in range(i, len(s)):
        depth += (s[j] == "<") - (s[j] == ">")
        if depth == 0:
            return j + 1
    return len(s)


def last_seg(t):
    """`crate::a::B<X::Y>` -> `B<X::Y>` (path stripped outside the generics)."""
    depth, cut = 0, 0
    for j, c in enumerate(t):
        depth += (c == "<") - (c == ">")
        if depth == 0 and t.startswith("::", j):
            cut = j + 2
    return t[cut:]


def base(t):
    return last_seg(t).split("<")[0].strip()


def bound_names(b):
    out = []
    for t in split_top(b, "+"):
        t = t.strip().lstrip("?")
        if t and not t.startswith("'") and not t.startswith("("):
            out.append(base(t))
    return out


def generic_bounds(g):
    """`<A: X + Y, B>` -> [(A, [X, Y])]."""
    out = []
    for p in split_top(g[1:-1]):
        n, _, b = p.partition(":")
        if b and not n.strip().startswith("'"):
            out.append((n.strip(), bound_names(b)))
    return out


def supertraits(head):
    m = re.search(r"\btrait\s+[A-Za-z_0-9]+\s*", head)
    rest = head[m.end():]
    if rest.startswith("<"):
        rest = rest[angle(rest, 0):].strip()
    if not rest.startswith(":"):
        return []
    rest = re.split(r"\bwhere\b", rest[1:])[0]
    return bound_names(rest)


def assoc_type(sig):
    """`type State<A: X>: B + C` -> (State, [(A, [X])], [B, C])."""
    m = re.match(r"type\s+([A-Za-z_0-9]+)\s*", sig)
    name, rest = m.group(1), sig[m.end():]
    gens = []
    if rest.startswith("<"):
        j = angle(rest, 0)
        gens, rest = generic_bounds(rest[:j]), rest[j:].strip()
    bounds = bound_names(re.split(r"\bwhere\b", rest[1:])[0]) if rest.startswith(":") else []
    return name, gens, bounds


def fn_refs(sig):
    """Trait names a method signature binds: its generic and where bounds, `impl X` (both 'bound') and `dyn X` ('dyn').
    A projection `<T as X>::Y` names a path, not a bound, and is not counted."""
    out = []
    m = re.match(r".*?\bfn\s+[A-Za-z_0-9]+\s*", sig)
    rest = sig[m.end():] if m else sig
    if rest.startswith("<"):
        j = angle(rest, 0)
        out += [("bound", n) for _, ns in generic_bounds(rest[:j]) for n in ns]
    w = re.search(r"\bwhere\b(.*)$", sig)
    if w:
        for p in split_top(w.group(1)):
            out += [("bound", n) for n in bound_names(p.partition(":")[2])]
    out += [("bound", base(x)) for x in re.findall(r"\bimpl\s+([A-Za-z_][A-Za-z_0-9:]*)", sig)]
    out += [("dyn", base(x)) for x in re.findall(r"\bdyn\s+([A-Za-z_][A-Za-z_0-9:]*)", sig)]
    return out


# ---------- cfg conditions, shortened for labels ----------
def cond_tree(c):
    c = c.strip()
    m = re.match(r"(all|any|not)\s*\((.*)\)$", c, re.S)
    if m:
        return (m.group(1), [cond_tree(p) for p in split_top(m.group(2))])
    m = re.match(r'feature\s*=\s*"([^"]+)"$', c)
    return ("feat", m.group(1)) if m else ("atom", c)


def cond_str(t, top=True):
    k, v = t
    if k == "feat":
        return v[len("transaction-"):] if v.startswith("transaction-") else v
    if k == "atom":
        return v
    if k == "not":
        return "not " + cond_str(v[0], False)
    parts = [cond_str(x, False) for x in v]
    s = (" | " if k == "any" else " & ").join(parts)
    return s if top or len(parts) == 1 else "(" + s + ")"


# Conditions every component file shares (the crate feature, the platform).
AMBIENT = {'feature = "transaction"', "has_virtual_memory"}


def short_conds(conds):
    return tuple(cond_str(cond_tree(c)) for c in conds if " ".join(c.split()) not in AMBIENT)


# ---------- graph model ----------
class Node:
    def __init__(self, nid, kind, lines, href=None, title=None, cls=""):
        self.id, self.kind, self.lines, self.href, self.title, self.cls = nid, kind, lines, href, title, cls
        self.w = max(len(t) * FS[c.split()[0]] * 0.61 for t, c in lines) + 2 * PADX
        self.w = max(96, round(self.w))
        self.h = LINE0 + LINE * (len(lines) - 1) + 9
        self.x = self.y = 0
        self.frame = None


class Graph:
    def __init__(self, gid):
        self.gid = gid
        self.nodes = {}
        self.order = []
        self.edges = {}      # (src, dst) -> [kind, [labels]]
        self.frames = []     # {id, members, chain, umbrella, title}

    def add(self, n):
        if n.id not in self.nodes:
            self.nodes[n.id] = n
            self.order.append(n.id)
        return self.nodes[n.id]

    def edge(self, s, d, kind, label=""):
        if s == d:
            return
        k = (s, d)
        if k not in self.edges:
            self.edges[k] = [kind, []]
        if label and label not in self.edges[k][1]:
            self.edges[k][1].append(label)


def counts_line(items):
    c = {k: sum(1 for i in items if i["kind"] == k) for k in ("const", "type", "fn")}
    parts = []
    if c["const"]:
        parts.append(f'{c["const"]} fact{"s" * (c["const"] != 1)}')
    if c["type"]:
        parts.append(f'{c["type"]} type{"s" * (c["type"] != 1)}')
    if c["fn"]:
        parts.append(f'{c["fn"]} method{"s" * (c["fn"] != 1)}')
    return " · ".join(parts) if parts else "no own members"


class Ctx:
    def __init__(self, TR, IM, aliases, extra, groups, graphs):
        self.TR, self.IM, self.aliases, self.graphs = TR, IM, aliases, graphs
        # Traits outside the reference that the listed traits bind: only the
        # transaction layer's own (upstream Wasmtime traits such as VMStore are
        # not components).
        self.extra = {k: v for k, v in extra.items() if any(d["file"].startswith("transaction/") for d in v)}
        self.comp = {t: (g[0], g[1]) for g in groups for t in g[6]}
        self.graph_of = {t: gr[0] for gid, grs in graphs.items() for gr in grs for t in gr[2]}
        self.group_of_graph = {gr[0]: gid for gid, grs in graphs.items() for gr in grs}
        self.rel = {}   # trait -> [(kind, target, label)]
        for n, t in TR.items():
            r = []
            for s in supertraits(t["head"]):
                r.append(("super", s, "supertrait"))
            fb = {}
            for it in t["items"]:
                if it["kind"] == "type":
                    tn, gens, bounds = assoc_type(it["sig"])
                    for b in bounds:
                        r.append(("assoc", b, f"assoc type {tn}"))
                    for p, bs in gens:
                        for b in bs:
                            r.append(("bound", b, f"bound {tn}<{p}>"))
                elif it["kind"] == "fn":
                    for k, b in fn_refs(it["sig"]):
                        fb.setdefault((k, b), []).append(it["name"])
            for (k, b), fns in sorted(fb.items()):
                fns = sorted(set(fns))
                what = fns[0] if len(fns) == 1 else f"{len(fns)} fns"
                r.append((k, b, f"{k} in {what}"))
            self.rel[n] = [(k, b, l) for k, b, l in r if self.known(b) and b != n]

    def graph_title(self, trait):
        gid = self.graph_of.get(trait)
        return next((gr[1] for grs in self.graphs.values() for gr in grs if gr[0] == gid), trait)

    def known(self, name):
        return name not in STD and (name in self.TR or name in self.extra)

    def prod_impls(self, trait):
        """Production impls (normalized type, impl entry), macro impls expanded."""
        out = []
        for i in sorted(self.IM.get(trait, []), key=lambda i: (i["file"], i["line"])):
            if i.get("test"):
                continue
            if i.get("macro"):
                out += [(last_seg(a), i) for a in i.get("expanded", [])]
            else:
                out.append((last_seg(i["type"]), i))
        return out

    def test_impls(self, trait):
        return sum(1 for i in self.IM.get(trait, []) if i.get("test"))


def trait_node(ctx, name, umbrella=False, vt=None):
    t = ctx.TR[name]
    det = counts_line(t["items"])
    if vt is not None:
        det = f"vtable {vt} · " + det
    lines = [(name, "nm um" if umbrella else "nm"), (det, "mu")]
    nt = ctx.test_impls(name)
    if nt:
        lines.append((f"+{nt} test-only impl{'s' * (nt != 1)}", "mu"))
    return Node("t:" + name, "trait", lines, href="#t-" + name, title=f'{t["file"]}:{t["line"]}',
                cls="um" if umbrella else "")


def ext_node(ctx, name):
    if name in ctx.TR:
        gid, title = ctx.comp[name]
        return Node("x:" + name, "ext", [(name, "nm"), (title, "mu")], href="#t-" + name,
                    title=f'{ctx.TR[name]["file"]}:{ctx.TR[name]["line"]}', cls="ex")
    lines = [(name, "nm"), ("not in this reference", "mu")]
    for d in ctx.extra[name]:
        arm = "" if not d["arm"] else ("otherwise" if d["arm"] == "_" else cond_str(cond_tree(d["arm"])))
        what = f'use {d["target"]}' if d["def"] == "use" else f'trait at {d["file"].split("/")[-1]}:{d["line"]}'
        lines.append(((arm + ": " if arm else "") + what, "mu"))
    return Node("x:" + name, "ext", lines, title=", ".join(f'{d["file"]}:{d["line"]}' for d in ctx.extra[name]), cls="ex")


def build(ctx, gr):
    """The graph of one component (or one part of the storage component)."""
    gid, title, traits, umbrella = gr
    g = Graph(gid)
    inside = set(traits)
    tn = lambda n: ("t:" + n) if n in inside else ("x:" + n)

    # Frames: an umbrella whose own supertraits include >= FRAME_MIN of this graph's traits.
    framed = {}
    for u in traits:
        mem = [s for s in supertraits(ctx.TR[u]["head"]) if s in inside]
        if len(mem) >= FRAME_MIN:
            # A chain: each member's only in-graph supertrait is another member.
            prev = {m: [s for s in supertraits(ctx.TR[m]["head"]) if s in mem] for m in mem}
            heads = [m for m in mem if not prev[m]]
            chain = None
            if len(heads) == 1 and all(len(v) <= 1 for v in prev.values()):
                nxt = {v[0]: m for m, v in prev.items() if v}
                chain, cur = [], heads[0]
                while cur and cur not in chain:
                    chain.append(cur)
                    cur = nxt.get(cur)
                if len(chain) != len(mem):
                    chain = None
            order = chain or mem
            fid = "f:" + u
            g.frames.append({"id": fid, "umbrella": u, "members": order, "chain": chain is not None})
            for m in order:
                framed[m] = fid

    for n in traits:
        vt = None
        if n in framed:
            fr = next(f for f in g.frames if f["id"] == framed[n])
            vt = fr["members"].index(n) + 1 if fr["chain"] else None
        nd = g.add(trait_node(ctx, n, umbrella=(n == umbrella), vt=vt))
        nd.frame = framed.get(n)

    # Trait relations, outgoing (to this graph or elsewhere) and incoming from other graphs.
    for n in traits:
        for k, b, l in ctx.rel[n]:
            fr = next((f for f in g.frames if f["umbrella"] == n), None)
            if k == "super" and fr and b in fr["members"]:
                continue   # drawn once, umbrella -> frame
            if b not in inside:
                g.add(ext_node(ctx, b))
            if k == "super" and n in framed and b in framed and framed[n] == framed[b]:
                g.edge(tn(n), tn(b), "chain")
                continue
            # In-graph supertrait edges are told apart by their style (legend), not a label.
            g.edge(tn(n), tn(b), k, "" if k == "super" and b in inside else l)
    for fr in g.frames:
        g.edge("t:" + fr["umbrella"], fr["id"], "super", f"supertrait ×{len(fr['members'])}")
    for o in sorted(ctx.TR):
        if o in inside:
            continue
        for k, b, l in ctx.rel[o]:
            if b in inside:
                g.add(ext_node(ctx, o))
                g.edge("x:" + o, "t:" + b, k, l)
    # Traits outside the reference that re-export one of ours (`use X as Name`).
    for name in [n[2:] for n in g.order if n.startswith("x:") and n[2:] in ctx.extra]:
        for d in ctx.extra[name]:
            if d["def"] == "use" and d["target"] in inside:
                arm = "otherwise" if d["arm"] == "_" else cond_str(cond_tree(d["arm"])) if d["arm"] else ""
                g.edge("x:" + name, "t:" + d["target"], "use", "is, under " + arm if arm else "is")

    # Aliases that live in this graph.
    impl_types = {}
    for n in traits:
        for ty, i in ctx.prod_impls(n):
            # Each blanket impl is its own implementor (`impl<T> X for T` and
            # `impl<T: ..> Y for T` share only the parameter's name).
            key = f'{ty}\x00{i["file"]}:{i["line"]}' if i.get("blanket") else ty
            impl_types.setdefault(key, []).append((n, i))
    alias_nodes = {}    # alias name -> node id
    alias_sel = {}      # impl base name -> [(alias, arm)]
    for a in ctx.aliases:
        tgt = a["target"]
        pm = re.match(r"<\s*\w+\s+as\s+(\w+)\s*>::(\w+)$", tgt)
        if pm:
            tr, at = pm.group(1), pm.group(2)
            it = next((i for i in ctx.TR.get(tr, {"items": []})["items"] if i["kind"] == "type" and i["name"] == at), None)
            bt = [b for b in (assoc_type(it["sig"])[2] if it else []) if b in inside]
            if bt:
                nid = "a:" + a["name"]
                g.add(Node(nid, "alias", [(a["name"], "nm"), (f"= {tr}::{at}", "mu")],
                           title=f'{a["file"]}:{a["line"]}', cls="al")).proj = True
                g.edge(nid, "t:" + bt[0], "sel")
            continue
        b = base(tgt) if tgt != "!" else "!"
        # Attach a feature-chosen alias only where one trait of this graph is
        # implemented by every type its arms name (`!` alone is ambiguous).
        arms_of = {base(x["target"]) if x["target"] != "!" else "!" for x in ctx.aliases if x["name"] == a["name"]}
        if any(arms_of <= {base(ty) for ty, _ in ctx.prod_impls(n)} for n in traits):
            alias_nodes.setdefault(a["name"], "a:" + a["name"])
            arm = None if a["arm"] is None else ("default" if a["arm"] == "_" else cond_str(cond_tree(a["arm"])))
            alias_sel.setdefault(b, []).append((a["name"], arm, tgt, a))

    # Implementation clusters: types with the same traits, bounds and chooser.
    cl = {}
    for ty in sorted(impl_types, key=lambda t: (min(traits.index(n) for n, _ in impl_types[t]), t)):
        ents = impl_types[ty]
        if ty in alias_nodes:   # `impl CommitDriver for SelectedVisibility`: the alias is the implementor
            continue
        blanket = all(i.get("blanket") for _, i in ents)
        tset = tuple(sorted({n for n, _ in ents}, key=traits.index))
        bounds = tuple(sorted({(p, b) for _, i in ents for p, bs in i.get("bounds", {}).items()
                               for b in bs if ctx.known(b) and not blanket}))
        chooser = tuple(sorted({al for al, *_ in alias_sel.get(base(ty), [])}))
        key = ("blanket" + ty if blanket else "", tset, bounds, chooser)
        cl.setdefault(key, []).append(ty)

    # Which clusters a run-time choice picks.
    rt = [(t, RUN_TIME_CHOICE[t]) for t in traits if t in RUN_TIME_CHOICE]

    for ci, (key, tys) in enumerate(cl.items()):
        blanket, tset, bounds, chooser = key
        cid = f"i:{ci}"
        lines = []
        per_trait_conds = {}
        for ty in tys:
            ents = impl_types[ty]
            sc = [set(short_conds(i["conds"])) for _, i in ents]
            common = set.intersection(*sc) if sc else set()
            sel = [arm for _, arm, _, _ in alias_sel.get(base(ty), []) if arm]
            tag = " · ".join(sorted(set(sel))) if sel else " & ".join(sorted(common))
            label = ty = ty.split("\x00")[0]
            if blanket:
                i0 = ents[0][1]
                nb = sum(len(v) for v in i0.get("bounds", {}).values())
                label = f"blanket impl for {ty}"
                tag = (f"{ty}: {nb} bounds" if nb else f"every {ty}") + (f" · {' & '.join(sorted(common))}" if common else "")
            elif ty == "!":
                label = "! (never type)"
            lines.append((label + (f" · {tag}" if tag and not blanket else ""), "ln"))
            if blanket:
                lines.append((tag, "mu"))
            for n, i in ents:
                per_trait_conds.setdefault(n, []).append(set(short_conds(i["conds"])) - common)
        nd = g.add(Node(cid, "impl", lines, title="; ".join(t.split("\x00")[0] for t in tys), cls="im bl" if blanket else "im"))
        nd.types = tys
        # Edges to traits. An edge to a trait that an unconditional edge to one of
        # its sub-traits already implies (`impl S for X` needs `X: T` when
        # `S: T`) is not drawn; one to a frame stands for most of its members.
        lab = {}
        for n in tset:
            cs = per_trait_conds.get(n, [])
            lab[n] = " & ".join(sorted(set.intersection(*cs) if cs else set()))
        targets = [n for n in tset if not any(
            o != n and not lab[o] and n in ancestors(ctx, o, inside) for o in tset)]
        for fr in g.frames:
            hit = [m for m in fr["members"] if m in targets]
            if len(hit) >= len(fr["members"]) - 2 and len(hit) >= 5:
                miss = [m for m in fr["members"] if m not in hit]
                pre = common_prefix(fr["members"])
                lab = f"impl all {len(hit)}" if not miss else f"impl {len(hit)} of {len(fr['members'])}, not " + ", ".join(m[len(pre):] for m in miss)
                g.edge(cid, fr["id"], "impl", lab)
                targets = [t for t in targets if t not in hit]
        for n in targets:
            g.edge(cid, "t:" + n, "impl", lab[n])
        for p, b in bounds:
            if b not in inside:
                g.add(ext_node(ctx, b))
            g.edge(cid, tn(b), "ibound", f"bound {p}")
        for al in chooser:
            g.add(Node("a:" + al, "alias", [(al, "nm"), ("cargo feature" if any(
                arm for ty in tys for a2, arm, _, _ in alias_sel.get(base(ty), []) if a2 == al) else "type alias", "mu")],
                title=next(f'{a["file"]}:{a["line"]}' for ty in tys for a2, _, _, a in alias_sel.get(base(ty), []) if a2 == al),
                cls="al"))
            noarm = [t for ty in tys for a2, arm, t, _ in alias_sel.get(base(ty), []) if a2 == al and not arm]
            g.edge("a:" + al, cid, "sel", ("= " + last_seg(noarm[0])) if noarm else "selects one, by feature")
        for t, (who, how) in rt:
            fr = next((f for f in g.frames if f["umbrella"] == t), None)
            if not blanket and (t in tset or (fr and any(m in tset for m in fr["members"]))):
                rid = "r:" + t
                g.add(Node(rid, "alias", [(who, "nm"), (how, "mu")], cls="al rt"))
                g.edge(rid, cid, "sel", "selects one")

    # An alias that is itself the implementing type (`impl CommitDriver for SelectedVisibility`).
    for ty, ents in sorted(impl_types.items()):
        if any(a["name"] == ty for a in ctx.aliases) and ("a:" + ty) in g.nodes:
            for n, i in ents:
                g.edge("a:" + ty, "t:" + n, "impl", " & ".join(short_conds(i["conds"])))

    # Impl bounds from other graphs of the same component that name this graph's traits.
    comp = ctx.group_of_graph[gid]
    for o in sorted(ctx.TR):
        if o in inside or ctx.group_of_graph.get(ctx.graph_of.get(o)) != comp:
            continue
        for ty, i in ctx.prod_impls(o):
            for p, bs in sorted(i.get("bounds", {}).items()):
                for b in bs:
                    if b in inside and not i.get("blanket"):
                        xid = "y:" + ty
                        g.add(Node(xid, "ext", [(ty, "nm"), (f"implements {ctx.graph_title(o)}", "mu")],
                                   title=f'{i["file"]}:{i["line"]}', cls="ex"))
                        g.edge(xid, "t:" + b, "ibound", f"bound {p}")
    return g


def ancestors(ctx, t, inside):
    """In-graph supertraits of t, transitively."""
    out, todo = set(), [t]
    while todo:
        for s in supertraits(ctx.TR[todo.pop()]["head"]):
            if s in inside and s not in out:
                out.add(s)
                todo.append(s)
    return out


def common_prefix(names):
    p = names[0]
    for n in names[1:]:
        while not n.startswith(p):
            p = p[:-1]
    # Cut at a word boundary (an upper-case letter starts the suffix).
    while p and not (len(p) < len(names[0]) and names[0][len(p)].isupper()):
        p = p[:-1]
    return p


# ---------- layout ----------
def rank_nodes(g):
    """Rows, top to bottom: longest path to a sink over the 'points up' edges (cycles broken by DFS in node order)."""
    trait_like = [n for n in g.order if (g.nodes[n].kind == "trait" and not g.nodes[n].frame)
                  or getattr(g.nodes[n], "proj", False)]
    fids = [f["id"] for f in g.frames]
    pts = trait_like + fids
    rep = lambda n: g.nodes[n].frame if n in g.nodes and g.nodes[n].frame else n
    adj = {n: [] for n in pts}
    for (s, d), (k, _) in g.edges.items():
        s, d = rep(s), rep(d)
        if s in adj and d in adj and s != d and d not in adj[s]:
            adj[s].append(d)
    # Impl-bound sources from elsewhere ('y:') are ranked like other ext nodes.
    state, back = {}, set()

    def dfs(u):
        state[u] = 1
        for v in adj[u]:
            if state.get(v) == 1:
                back.add((u, v))
            elif v not in state:
                dfs(v)
        state[u] = 2
    for n in pts:
        if n not in state:
            dfs(n)
    memo = {}

    def rk(u):
        if u not in memo:
            memo[u] = 0
            memo[u] = max([rk(v) + 1 for v in adj[u] if (u, v) not in back] or [0])
        return memo[u]
    return {n: rk(n) for n in pts}, back


def layout(g, gaps=None):
    rank, back = rank_nodes(g)
    maxr = max(rank.values()) if rank else 0
    rows = []   # each: {"ids": [...], "frame": fid or None}
    by_rank = {}
    for n, r in rank.items():
        by_rank.setdefault(r, []).append(n)
    impls = [n for n in g.order if g.nodes[n].kind == "impl"]
    alias = [n for n in g.order if g.nodes[n].kind == "alias" and n not in rank]
    ext = [n for n in g.order if g.nodes[n].kind == "ext"]
    rows.append({"ids": ext, "frame": None})
    for r in range(maxr + 1):
        ids = sorted(by_rank.get(r, []), key=lambda n: (n.startswith("f:"), order_key(g, n)))
        plain = [n for n in ids if not n.startswith("f:")]
        rows.append({"ids": plain, "frame": None})
        for fid in [n for n in ids if n.startswith("f:")]:
            fr = next(f for f in g.frames if f["id"] == fid)
            mem = ["t:" + m for m in fr["members"]]
            cw = max(g.nodes[m].w for m in mem)
            cols = max(1, min(len(mem), int((MAXW - 2 * MARGIN - 28 + GAPX) // (cw + GAPX))))
            for m in mem:
                g.nodes[m].w = cw
            sub = [mem[i:i + cols] for i in range(0, len(mem), cols)]
            for si, s in enumerate(sub):
                if fr["chain"] and si % 2 == 1:
                    s = list(reversed(s))
                    s = [None] * (cols - len(s)) + s   # snake: keep columns aligned
                rows.append({"ids": s, "frame": fid, "cols": cols, "cw": cw})
    rows.append({"ids": impls, "frame": None})
    rows.append({"ids": alias, "frame": None})
    rows = [r for r in rows if any(r["ids"])]
    # Order each layer by its neighbours first, then wrap the wide ones into rows.
    reorder(g, rows)
    rows = [{"ids": c, "frame": None} if not r["frame"] else r
            for r in rows for c in (wrap(g, r["ids"]) if not r["frame"] else [None])]
    # y
    if gaps is None:
        # Rows inside one frame sit closer: only chain arrows cross between them.
        gaps = [30 if i and rows[i]["frame"] and rows[i]["frame"] == rows[i - 1]["frame"] else GAP0
                for i in range(len(rows))] + [GAP0]
    y = MARGIN
    frame_box = {}
    prev_frame = None
    for ri, r in enumerate(rows):
        fr = r["frame"]
        if ri:
            y += gaps[ri]
            if fr and prev_frame != fr:
                y += 30
            if prev_frame and prev_frame != fr:
                y += 14
        elif fr:
            y += 30
        r["y"] = y
        r["h"] = max(g.nodes[n].h for n in r["ids"] if n)
        y += r["h"]
        prev_frame = fr
    if prev_frame:
        y += 14
    H = y + MARGIN
    # x
    widths = []
    for r in rows:
        if r["frame"]:
            widths.append(r["cols"] * r["cw"] + (r["cols"] - 1) * GAPX + 28)
        else:
            widths.append(sum(g.nodes[n].w for n in r["ids"]) + GAPX * (len(r["ids"]) - 1))
    W = max(widths + [360]) + 2 * MARGIN
    for r, wd in zip(rows, widths):
        x = (W - wd) / 2
        if r["frame"]:
            x += 14
            for c, n in enumerate(r["ids"]):
                if n:
                    g.nodes[n].x, g.nodes[n].y = x + c * (r["cw"] + GAPX), r["y"]
        else:
            for n in r["ids"]:
                g.nodes[n].x, g.nodes[n].y = x, r["y"]
                x += g.nodes[n].w + GAPX
    for fr in g.frames:
        mem = [g.nodes["t:" + m] for m in fr["members"]]
        rs = [r for r in rows if r["frame"] == fr["id"]]
        x0 = min(r_x(g, r) for r in rs) - 14
        x1 = max(r_x(g, r, end=True) for r in rs) + 14
        y0 = rs[0]["y"] - 30
        y1 = rs[-1]["y"] + rs[-1]["h"] + 12
        frame_box[fr["id"]] = (x0, y0, x1 - x0, y1 - y0)
    g.rows, g.W, g.H, g.frame_box, g.back = rows, W, H, frame_box, back
    return gaps


def r_x(g, r, end=False):
    xs = [(g.nodes[n].x + (g.nodes[n].w if end else 0)) for n in r["ids"] if n]
    if r["frame"]:
        # full grid width, even for a short last row
        first = min(g.nodes[n].x for n in r["ids"] if n) - r["ids"].index(next(n for n in r["ids"] if n)) * (r["cw"] + GAPX)
        return first + (r["cols"] * r["cw"] + (r["cols"] - 1) * GAPX if end else 0)
    return max(xs) if end else min(xs)


def order_key(g, n):
    return g.order.index(n) if n in g.nodes else 10 ** 6 + [f["id"] for f in g.frames].index(n)


def wrap(g, ids):
    out, cur, w = [], [], 0
    for n in ids:
        nw = g.nodes[n].w
        if cur and w + GAPX + nw > MAXW - 2 * MARGIN:
            out.append(cur)
            cur, w = [], 0
        w += (GAPX if cur else 0) + nw
        cur.append(n)
    if cur:
        out.append(cur)
    return out


def reorder(g, rows):
    """Barycenter sweeps over the plain rows (frames keep their order); ties keep node order."""
    rep = lambda n: g.nodes[n].frame if n in g.nodes and g.nodes[n].frame else n
    nb = {}
    for (s, d) in g.edges:
        nb.setdefault(rep(s), []).append(rep(d))
        nb.setdefault(rep(d), []).append(rep(s))
    for sweep in range(4):
        pos = {}
        for r in rows:
            k = len([x for x in r["ids"]])
            for i, n in enumerate(r["ids"]):
                if n:
                    pos[n] = (i + 0.5) / max(1, k)
            if r["frame"]:
                pos[r["frame"]] = 0.5
        seq = rows if sweep % 2 == 0 else list(reversed(rows))
        for r in seq:
            if r["frame"]:
                continue
            def bc(n):
                ps = [pos[m] for m in nb.get(n, []) if m in pos and m not in r["ids"]]
                return sum(ps) / len(ps) if ps else pos.get(n, 0.5)
            r["ids"] = sorted(r["ids"], key=lambda n: (round(bc(n), 6), order_key(g, n)))


# ---------- routing and labels ----------
def box(g, nid):
    if nid.startswith("f:"):
        return g.frame_box[nid]
    n = g.nodes[nid]
    return (n.x, n.y, n.w, n.h)


def row_of(g, nid):
    if nid.startswith("f:"):
        rs = [i for i, r in enumerate(g.rows) if r["frame"] == nid]
        return rs
    return [next(i for i, r in enumerate(g.rows) if nid in r["ids"])]


def route(g):
    """Polyline per edge: vertical ports on the facing sides, detours through row gaps around nodes."""
    ends = {}
    plans = []
    for (s, d), (k, labels) in g.edges.items():
        rs, rd = row_of(g, s), row_of(g, d)
        if k == "chain" or (len(rs) == 1 and rs == rd):
            plans.append((s, d, k, labels, "side"))
            continue
        up = min(rd) < min(rs)
        plans.append((s, d, k, labels, "up" if up else "down"))
        ends.setdefault((s, "top" if up else "bot"), []).append(d)
        ends.setdefault((d, "bot" if up else "top"), []).append(s)
    port = {}
    for (nid, side), others in ends.items():
        x, y, w, h = box(g, nid)
        others = sorted(others, key=lambda o: (box(g, o)[0] + box(g, o)[2] / 2, o))
        span = min(w - 16, 26 * len(others))
        for i, o in enumerate(others):
            px = x + w / 2 - span / 2 + (span * (i + 0.5) / len(others) if others else 0)
            port[(nid, side, o)] = (round(px, 1), y if side == "top" else y + h)
    paths = []
    for s, d, k, labels, mode in plans:
        if mode == "side":
            sx, sy, sw, sh = box(g, s)
            dx, dy, dw, dh = box(g, d)
            if abs((sy + sh / 2) - (dy + dh / 2)) < 1:
                if dx > sx:
                    pts = [(sx + sw, sy + sh / 2), (dx, dy + dh / 2)]
                else:
                    pts = [(sx, sy + sh / 2), (dx + dw, dy + dh / 2)]
            else:   # snake wrap: vertical between stacked members
                if dy > sy:
                    pts = [(sx + sw / 2, sy + sh), (dx + dw / 2, dy)]
                else:
                    pts = [(sx + sw / 2, sy), (dx + dw / 2, dy + dh)]
            paths.append((s, d, k, labels, pts))
            continue
        up = mode == "up"
        p0 = port[(s, "top" if up else "bot", d)]
        p1 = port[(d, "bot" if up else "top", s)]
        rs, rd = row_of(g, s), row_of(g, d)
        # The rows strictly between the two ends, in travel order.
        mids = range(min(rs) - 1, max(rd), -1) if up else range(max(rs) + 1, min(rd))
        lead = 9
        pts = [p0, (p0[0], p0[1] - lead if up else p0[1] + lead)]
        cur = pts[-1]
        for ri in mids:
            r = g.rows[ri]
            ytop, ybot = r["y"] - 4, r["y"] + r["h"] + 4
            yin, yout = (ybot, ytop) if up else (ytop, ybot)
            # x where the straight line to the target crosses this row
            tx, ty = p1
            f = (yin - cur[1]) / (ty - cur[1]) if ty != cur[1] else 0
            xc = cur[0] + (tx - cur[0]) * max(0, min(1, f))
            obst = sorted((g.nodes[n].x - 6, g.nodes[n].x + g.nodes[n].w + 6) for n in r["ids"] if n
                          and n not in (s, d))
            if r["frame"] and (r["frame"] in (s, d)):
                obst = []
            if r["frame"] and r["frame"] not in (s, d):
                fb = g.frame_box[r["frame"]]
                if not (g.nodes.get(s) and g.nodes[s].frame == r["frame"]) and not (g.nodes.get(d) and g.nodes[d].frame == r["frame"]):
                    obst = [(fb[0] - 6, fb[0] + fb[2] + 6)]
            merged = []
            for o in obst:
                if merged and o[0] <= merged[-1][1]:
                    merged[-1] = (merged[-1][0], max(merged[-1][1], o[1]))
                else:
                    merged.append(o)
            obst = merged
            hitting = [o for o in obst if o[0] < xc < o[1]]
            if hitting:
                gaps = []
                edges_ = [(-1e9, 4)] + obst + [(g.W - 4, 1e9)]
                for a, b in zip(edges_, edges_[1:]):
                    if b[0] - a[1] > 4:
                        gaps.append((a[1], b[0]))
                gx = min(((min(max(xc, a + 3), b - 3)) for a, b in gaps), key=lambda x: (abs(x - xc), x))
                pts += [(gx, yin), (gx, yout)]
                cur = (gx, yout)
        pts += [(p1[0], p1[1] + lead if up else p1[1] - lead), p1]
        paths.append((s, d, k, labels, simplify(pts)))
    return paths


def simplify(pts):
    out = []
    for p in pts:
        p = (round(p[0], 1), round(p[1], 1))
        if out and abs(out[-1][0] - p[0]) < .05 and abs(out[-1][1] - p[1]) < .05:
            continue
        out.append(p)
    return out


def overlap(a, b):
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    w = min(ax + aw, bx + bw) - max(ax, bx)
    h = min(ay + ah, by + bh) - max(ay, by)
    return w * h if w > 0 and h > 0 else 0


def node_boxes(g):
    out = [(n, box(g, n)) for n in g.order]
    for fid, (x, y, w, h) in g.frame_box.items():
        out.append((fid + ":title", (x, y, w, 26)))
    return out


def place_labels(g, paths):
    obst = [b for _, b in node_boxes(g)]
    placed, bad = [], []
    for s, d, k, labels, pts in paths:
        text = "; ".join(labels)
        if not text:
            placed.append(None)
            continue
        w, h = len(text) * CW_TXT + 8, 16
        segs = sorted(range(len(pts) - 1), key=lambda i: (-seglen(pts[i], pts[i + 1]), i))
        best = None
        for i in segs:
            (x0, y0), (x1, y1) = pts[i], pts[i + 1]
            for t in (0.5, 0.32, 0.68, 0.18, 0.82):
                px, py = x0 + (x1 - x0) * t, y0 + (y1 - y0) * t
                for bx in (px - w / 2, px + 4, px - w - 4):
                    b = (bx, py - h / 2, w, h)
                    if b[0] < 2 or b[0] + w > g.W - 2 or b[1] < 2 or b[1] + h > g.H - 2:
                        continue
                    sc = sum(overlap(b, o) for o in obst) + sum(overlap(b, o) for o in placed if o)
                    if best is None or sc < best[0]:
                        best = (sc, b, i)
                    if sc == 0:
                        break
                if best and best[0] == 0:
                    break
            if best and best[0] == 0:
                break
        if best is None:
            best = (1, (pts[0][0], pts[0][1], w, h), 0)
        placed.append(best[1])
        if best[0] > 0:
            bad.append((s, d, best[1]))
    return placed, bad


def seglen(a, b):
    return abs(a[0] - b[0]) + abs(a[1] - b[1])


def solve(g):
    """Layout, route and label; widen the row gaps that a colliding label sits in, until none collides."""
    gaps = None
    for _ in range(12):
        gaps = layout(g, gaps)
        paths = route(g)
        labels, bad = place_labels(g, paths)
        if not bad:
            break
        for s, d, b in bad:
            cy = b[1] + b[3] / 2
            ri = next((i for i, r in enumerate(g.rows) if cy < r["y"]), len(g.rows) - 1)
            gaps[ri] = gaps[ri] + 16
    g.paths, g.labels, g.bad = paths, labels, bad
    return g


# ---------- rendering ----------
MARKERS = {
    # kind: (marker shape, class)
    "super": "tri", "chain": "tri", "impl": "tri", "assoc": "open", "bound": "open",
    "ibound": "open", "dyn": "open", "sel": "fill", "use": "open",
}


def rounded(pts, r=7):
    """Polyline with its corners rounded (quadratic, radius r or half the shorter leg)."""
    d = f"M{pts[0][0]:.1f} {pts[0][1]:.1f}"
    for i in range(1, len(pts) - 1):
        (ax, ay), (bx, by), (cx, cy) = pts[i - 1], pts[i], pts[i + 1]
        l1, l2 = max(1e-6, ((bx - ax) ** 2 + (by - ay) ** 2) ** .5), max(1e-6, ((cx - bx) ** 2 + (cy - by) ** 2) ** .5)
        k = min(r, l1 / 2, l2 / 2)
        p, q = (bx - (bx - ax) * k / l1, by - (by - ay) * k / l1), (bx + (cx - bx) * k / l2, by + (cy - by) * k / l2)
        d += f" L{p[0]:.1f} {p[1]:.1f} Q{bx:.1f} {by:.1f} {q[0]:.1f} {q[1]:.1f}"
    return d + f" L{pts[-1][0]:.1f} {pts[-1][1]:.1f}"


def svg(g, aria):
    gid = g.gid
    m = lambda k: f"{gid}-mk-{MARKERS[k]}"
    out = [f'<svg class="ifg-svg" viewBox="0 0 {round(g.W)} {round(g.H)}" width="{round(g.W)}" height="{round(g.H)}" '
           f'style="--w:{round(g.W)}px" role="img" aria-label="{E(aria)}" xmlns="http://www.w3.org/2000/svg">',
           "<defs>",
           f'<marker id="{gid}-mk-tri" viewBox="0 0 12 12" refX="11" refY="6" markerWidth="11" markerHeight="11" orient="auto-start-reverse" markerUnits="userSpaceOnUse">'
           f'<path class="mk-tri" d="M1 1 L11 6 L1 11 Z" fill="none" stroke="currentColor"/></marker>',
           f'<marker id="{gid}-mk-open" viewBox="0 0 12 12" refX="10" refY="6" markerWidth="10" markerHeight="10" orient="auto-start-reverse" markerUnits="userSpaceOnUse">'
           f'<path d="M2 1.5 L10 6 L2 10.5" fill="none" stroke="currentColor" stroke-width="1.3"/></marker>',
           f'<marker id="{gid}-mk-fill" viewBox="0 0 12 12" refX="10" refY="6" markerWidth="9" markerHeight="9" orient="auto-start-reverse" markerUnits="userSpaceOnUse">'
           f'<path class="mk-sel" d="M1 1.5 L11 6 L1 10.5 Z" fill="currentColor"/></marker>',
           "</defs>"]
    for fr in g.frames:
        x, y, w, h = g.frame_box[fr["id"]]
        n = len(fr["members"])
        t = (f"{n} groups, chained: each one's supertrait is the one before (vtable order)"
             if fr["chain"] else f"{n} groups: each a supertrait of {fr['umbrella']}, in head order")
        out.append(f'<g class="fr"><rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="10" fill="none" stroke="currentColor"/>'
                   f'<text x="{x + 12:.1f}" y="{y + 19:.1f}" class="mu" font-size="11">{E(t)}</text></g>')
    for (s, d, k, labels, pts), lb in zip(g.paths, g.labels):
        dpath = rounded(pts)
        out.append(f'<path class="eg e-{k}" d="{dpath}" fill="none" stroke="currentColor" marker-end="url(#{m(k)})"/>')
    for nid in g.order:
        n = g.nodes[nid]
        parts = [f'<rect x="{n.x:.1f}" y="{n.y:.1f}" width="{n.w}" height="{n.h}" rx="{3 if n.kind == "impl" else 6}" fill="none" stroke="currentColor"/>']
        for i, (t, c) in enumerate(n.lines):
            ty = n.y + LINE0 + i * LINE - (2 if i == 0 else 3)
            fs = FS[c.split()[0]]
            parts.append(f'<text x="{n.x + PADX:.1f}" y="{ty:.1f}" class="{c}" font-size="{fs}">{E(t)}</text>')
        tip = f"<title>{E(n.lines[0][0] + (' — ' + n.title if n.title else ''))}</title>"
        body = f'<g class="nd n-{n.kind} {n.cls}">{tip}{"".join(parts)}</g>'
        out.append(f'<a href="{E(n.href)}">{body}</a>' if n.href else body)
    for (s, d, k, labels, pts), lb in zip(g.paths, g.labels):
        if lb:
            x, y, w, h = lb
            out.append(f'<g class="lb"><rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h}" rx="3"/>'
                       f'<text x="{x + 4:.1f}" y="{y + 11.6:.1f}" font-size="11">{E("; ".join(labels))}</text></g>')
    out.append("</svg>")
    return "".join(out)


def caption(ctx, g, gr):
    gid, title, traits, umbrella = gr
    ntypes = sum(len(getattr(g.nodes[n], "types", [])) for n in g.order if g.nodes[n].kind == "impl" and "bl" not in g.nodes[n].cls)
    nbl = sum(1 for n in g.order if "bl" in g.nodes[n].cls)
    ntest = sum(ctx.test_impls(t) for t in traits)
    s = f"{title}: {len(traits)} trait{'s' * (len(traits) != 1)}, {ntypes} implementing type{'s' * (ntypes != 1)}"
    if nbl:
        s += f" and {nbl} blanket impl{'s' * (nbl != 1)}"
    if ntest:
        s += f" ({ntest} test-only impl{'s' * (ntest != 1)} counted, not drawn)"
    al = sorted({g.nodes[n].lines[0][0] for n in g.order if g.nodes[n].kind == "alias"})
    if al:
        s += "; chosen by " + ", ".join(al)
    cross = []
    for (a, b), (k, labels) in g.edges.items():
        an, bn = a.split(":", 1)[1], b.split(":", 1)[1]
        if a.startswith("t:") and b.startswith("x:"):
            cross.append(f"{an} → {bn} ({'; '.join(labels)})")
        elif a.startswith("x:") and b.startswith("t:"):
            cross.append(f"{an} → {bn} ({'; '.join(labels)})")
    if cross:
        s += ". Across components: " + "; ".join(sorted(cross))
    return s + "."


def figure(ctx, gr):
    g = solve(build(ctx, gr))
    cap = caption(ctx, g, gr)
    nedges = len(g.edges)
    legend = ('<p class="ifg-key"><span><i class="k-super"></i>supertrait</span><span><i class="k-impl"></i>implements</span>'
              '<span><i class="k-assoc"></i>assoc type / bound</span><span><i class="k-sel"></i>selects</span>'
              '<span><i class="k-ext"></i>other component</span><span>features without the <code>transaction-</code> prefix</span>'
              '<span>an impl also implements the supertraits of the trait it points to</span></p>')
    html_ = (f'<figure class="ifg" id="g-{E(g.gid)}"><div class="ifg-sc">{svg(g, cap)}</div>'
             f'<figcaption>{E(cap)}</figcaption>{legend}</figure>')
    return html_, {"id": g.gid, "nodes": len(g.nodes) + len(g.frames), "edges": nedges, "W": round(g.W), "H": round(g.H),
                   "bad": g.bad, "graph": g}


CSS = r'''
.ifg { margin: 0; background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 12px 14px; display: flex; flex-direction: column; gap: 8px; min-width: 0; }
.ifg-sc { overflow-x: auto; }
.ifg-svg { display: block; max-width: 100%; height: auto; margin: 0 auto; color: var(--fg); font-family: var(--mono); }
@media (max-width: 700px) { .ifg-svg { max-width: none; width: calc(var(--w) * .78); } }
.ifg-svg a { color: inherit; }
.ifg-svg text { fill: currentColor; }
.ifg-svg .mu { fill: var(--muted); }
.ifg-svg .nm { font-weight: 600; }
.ifg-svg .nd rect { fill: var(--panel); stroke: var(--muted); stroke-width: 1.1; }
.ifg-svg .nd.um rect { stroke: var(--accent); stroke-width: 2.2; }
.ifg-svg .nd.um .nm { fill: var(--accent); }
.ifg-svg .n-impl rect { fill: var(--code-bg); stroke: var(--line); }
.ifg-svg .n-impl .ln { font-weight: 400; }
.ifg-svg .n-alias rect { fill: var(--req-soft); stroke: var(--req); }
.ifg-svg .n-alias .nm { fill: var(--req); }
.ifg-svg .n-alias.rt rect { stroke-dasharray: 5 3; }
.ifg-svg .n-ext rect { stroke-dasharray: 4 3; fill: var(--bg); }
.ifg-svg a:hover rect, .ifg-svg a:focus rect { stroke: var(--accent); }
.ifg-svg .fr rect { stroke: var(--line); stroke-width: 1.2; stroke-dasharray: 6 4; }
.ifg-svg .eg { stroke: var(--muted); stroke-width: 1.2; }
.ifg-svg .e-impl { stroke-dasharray: 6 3; }
.ifg-svg .e-assoc, .ifg-svg .e-bound, .ifg-svg .e-ibound, .ifg-svg .e-dyn, .ifg-svg .e-use { stroke-dasharray: 2 3; stroke: var(--fg); }
.ifg-svg .e-sel { stroke: var(--req); }
.ifg-svg marker path { stroke: var(--muted); }
.ifg-svg .mk-tri { fill: var(--panel); }
.ifg-svg .mk-sel { fill: var(--req); stroke: none; }
.ifg-svg .lb rect { fill: var(--panel); stroke: var(--line); stroke-width: .8; }
.ifg-svg .lb text { fill: var(--fg); }
.ifg figcaption { font-size: 14px; color: var(--fg); max-width: 92ch; }
.ifg-key { display: flex; flex-wrap: wrap; gap: 4px 16px; font-size: 12.5px; color: var(--muted); margin: 0; }
.ifg-key span { display: inline-flex; align-items: center; gap: 6px; }
.ifg-key i { display: inline-block; width: 26px; height: 0; border-top: 1.5px solid var(--muted); }
.ifg-key i.k-impl { border-top-style: dashed; }
.ifg-key i.k-assoc { border-top: 1.5px dotted var(--fg); }
.ifg-key i.k-sel { border-top-color: var(--req); }
.ifg-key i.k-ext { width: 18px; height: 11px; border: 1.2px dashed var(--muted); border-radius: 3px; }
'''
