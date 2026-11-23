# Part of scripts/interface-reference: see build.sh. Imported by gen.py.
"""Interface graphs: one inline SVG per component (or part of one), from src.json.

Everything drawn comes from the code facts extract.py records (trait heads,
associated-type and method signatures, impl headers and their cfg conditions,
`Selected*` aliases, `use X as Name` re-exports), never from doc comments, plus
the one commented table RUN_TIME_CHOICE below, which quotes the manual.

Each figure reads top to bottom in up to four bands, titled in a left gutter:

    How it's chosen     the `Selected*` alias (its cargo feature on its first
                        line) or the run-time chooser
    Implementations     the implementing types, as chips in a frame; traits with
                        the same implementing types share one frame
    The interface       the main trait (highlighted), its sub-traits or
                        capability groups, and the component's other traits
    Connects to         traits drawn in other figures: the ones these traits
                        use, and the ones that use them

There are two line styles: solid within the component, dashed to or from
another component. Every arrow points down, or sideways into the main trait
from a sub-trait or group box beside it. A relation that runs
from a lower band to a higher one (another component naming this one) is drawn
downward with a passive label ("used as X by"). Three or more traits with the
same relation to one trait (the capability groups of an umbrella, or the
sub-traits of a base) are one group box that lists them; a chain of groups
(each the supertrait of the next) is listed in vtable order. A trait that
requires three or more of the figure's traits (a checklist) lists them in its
box instead of drawing an edge from each. Of two traits that name each other
through associated types, only the one listed first in the reference draws
its edge; the other direction is in the trait tables. Edge labels are
plain words; the exact cfg conditions are in the trait tables or, when a table
does not show one, in the figure's "Build conditions" list. Captions are
templates filled from the same facts, so they cannot drift from the code.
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
    "PersistentCollector": ("the store's collector config", "dispatched by dispatch_collector!"),
    # "`TransactionStorageConfig` per Store (run time)"; `Box<dyn TxDurableLogBackend>`
    "TxDurableLogBackend": ("TransactionStorageConfig", "per Store, as Box<dyn TxDurableLogBackend>"),
}

# Bounds that name std / core marker traits carry no component structure.
STD = {"Clone", "Copy", "Debug", "Default", "Send", "Sync", "Sized", "Eq", "PartialEq", "Ord",
       "PartialOrd", "Hash", "Any", "Fn", "FnMut", "FnOnce", "Iterator", "Into", "From", "AsRef"}

# Geometry, px at the drawn scale. Every text is 12px or more.
WMAX = 900         # widest figure: drawn at scale 1 (12px text) in the page's main column
GUTTER = 118       # left column for the band titles
MARGIN = 10
MAXC = WMAX - GUTTER - 2 * MARGIN   # widest content row
GAPX = 22          # between boxes in a row
GAP0 = 44          # starting vertical gap between rows; grows where labels need room
BAND_GAP = 18      # extra gap where one band ends and the next begins
FAN = 3            # this many traits with the same relation to one trait become one group box
GROUP_COL = 14     # a group box lists this many members per column
FS = {"nm": 12.5, "ln": 12, "mu": 12, "bt": 12}
CW = {k: v * 0.61 for k, v in FS.items()}   # a monospace advance is ~0.6em; 0.61 to stay conservative
CW_LB = 12 * 0.61  # edge labels
PADX = 10
LINE0, LINE = 18, 15
FP, CG = 8, 8      # frame padding, gap between chips
BANDS = {1: "How it's chosen", 2: "Implementations", 3: "The interface", 4: "Connects to"}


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


# ---------- cfg conditions: exact (for the lists) and plain words (for tags) ----------
# Conditions every component file shares (the crate feature, the platform).
AMBIENT = {'feature = "transaction"', "has_virtual_memory"}


def norm(c):
    return " ".join(c.replace("( ", "(").replace(" )", ")").split())


def exact_conds(conds):
    """The conditions of an impl that are not ambient, exactly as written (whitespace normalized)."""
    out = []
    for c in conds:
        c = norm(c)
        if c not in AMBIENT and c not in out:
            out.append(c)
    return out


def cond_tree(c):
    c = c.strip()
    m = re.match(r"(all|any|not)\s*\((.*)\)$", c, re.S)
    if m:
        return (m.group(1), [cond_tree(p) for p in split_top(m.group(2))])
    m = re.match(r'feature\s*=\s*"([^"]+)"$', c)
    return ("feat", m.group(1)) if m else ("atom", c)


def simp(t):
    """Ambient conditions hold: fold them away. Returns a tree, True or False."""
    k, v = t
    if k == "feat" and f'feature = "{v}"' in AMBIENT or k == "atom" and v in AMBIENT:
        return True
    if k in ("feat", "atom"):
        return t
    if k == "not":
        s = simp(v[0])
        return (not s) if isinstance(s, bool) else ("not", [s])
    parts = [simp(x) for x in v]
    if k == "all":
        if False in parts:
            return False
        parts = [p for p in parts if p is not True]
        return True if not parts else parts[0] if len(parts) == 1 else ("all", parts)
    if True in parts:
        return True
    parts = [p for p in parts if p is not False]
    return False if not parts else parts[0] if len(parts) == 1 else ("any", parts)


def feat(v):
    return v[len("transaction-"):] if v.startswith("transaction-") else v


def words(t):
    """A cond tree in plain words: 'with mvcc', 'without mvcc', 'not in tests'."""
    k, v = t
    if k == "feat":
        return "with " + feat(v)
    if k == "atom":
        return "in tests" if v == "test" else v
    if k == "not":
        k2, v2 = v[0]
        if k2 == "feat":
            return "without " + feat(v2)
        if k2 == "atom" and v2 == "test":
            return "not in tests"
        return "not (" + words(v[0]) + ")"
    ps = [words(x) for x in v]
    if k == "any" and all(x[0] == "feat" for x in v):
        fs = [feat(x[1]) for x in v]
        return "with " + (", ".join(fs[:-1]) + " or " + fs[-1])
    return (" or " if k == "any" else " and ").join(ps)


PLAIN_MAX = 30


def plain(conds):
    """Plain words for a list of exact conditions (all must hold), or 'in some builds' when that is too long."""
    t = simp(("all", [cond_tree(c) for c in conds])) if conds else True
    if t is True:
        return ""
    if t is False:
        return "never"
    s = words(t)
    return s if len(s) <= PLAIN_MAX else "in some builds"


def features_of(cond):
    """Positive features a condition names, after the ambient ones are folded away."""
    t = simp(cond_tree(cond))
    out = []

    def walk(t):
        if isinstance(t, bool):
            return
        k, v = t
        if k == "feat":
            out.append(feat(v))
        elif k in ("all", "any"):
            for x in v:
                walk(x)
    walk(t)
    return out


# ---------- facts ----------
class Ctx:
    def __init__(self, TR, IM, aliases, extra, groups, graphs, reexports=None):
        self.TR, self.IM, self.aliases, self.graphs = TR, IM, aliases, graphs
        self.reexports = reexports or {}
        # Traits outside the reference that the listed traits bind: only the
        # transaction layer's own (upstream Wasmtime traits such as VMStore are
        # not components).
        self.extra = {k: v for k, v in extra.items() if any(d["file"].startswith("transaction/") for d in v)}
        self.comp = {t: (g[0], g[1]) for g in groups for t in g[6]}
        self.order = [t for g in groups for t in g[6]]
        self.graph_of = {t: gr[0] for gid, grs in graphs.items() for gr in grs for t in gr[2]}
        self.graph_title_of = {gr[0]: gr[1] for grs in graphs.values() for gr in grs}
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
                        r.append(("assoc", b, tn))
                    for p, bs in gens:
                        for b in bs:
                            r.append(("bound", b, f"{tn}<{p}>"))
                elif it["kind"] == "fn":
                    for k, b in fn_refs(it["sig"]):
                        fb.setdefault((k, b), []).append(it["name"])
            for (k, b), fns in sorted(fb.items()):
                r.append(("fn", b, str(len(sorted(set(fns))))))
            self.rel[n] = [(k, b, l) for k, b, l in r if self.known(b) and b != n]

    def known(self, name):
        return name not in STD and (name in self.TR or name in self.extra)

    def graph_title(self, trait):
        return self.graph_title_of.get(self.graph_of.get(trait), trait)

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


def type_label(ty):
    return {"!": "! (never type)", "()": "() (unit)"}.get(ty, ty)


# ---------- figure model ----------
class Node:
    def __init__(self, key, kind, band, lines, href=None, tip=None, cls=""):
        self.key, self.kind, self.band, self.lines = key, kind, band, lines
        self.href, self.tip, self.cls = href, tip, cls
        self.members, self.title, self.chips, self.ncols = [], [], [], 1
        self.x = self.y = 0.0

    def text_w(self, t, c):
        return len(t) * CW[c]

    def size(self):
        if self.kind == "group":
            n = len(self.members)
            self.ncols = 1 if n <= GROUP_COL else -(-n // GROUP_COL)
            rows = -(-n // self.ncols)
            colw = [max([self.text_w(m["text"], "ln") for m in self.members[c * rows:(c + 1) * rows]] or [0])
                    for c in range(self.ncols)]
            self.colw = colw
            self.rows = rows
            w = max([sum(colw) + 18 * (self.ncols - 1)] + [self.text_w(t, "mu") for t in self.title]) + 2 * PADX
            self.w = round(w) + 4
            self.h = 10 + LINE * len(self.title) + 6 + LINE * rows + 6 + 4
        elif self.kind == "frame":
            for ch in self.chips:
                ch["w"] = round(max(self.text_w(t, c) for t, c in ch["lines"]) + 16)
                ch["h"] = 17 + LINE * (len(ch["lines"]) - 1) + 7
            n = len(self.chips)
            self.ncols = max(1, min(self.ncols, n))
            self.cw = max(ch["w"] for ch in self.chips)
            self.ch = max(ch["h"] for ch in self.chips)
            nrows = -(-n // self.ncols)
            self.fp = FP if n > 1 else 0      # a lone chip needs no frame around it
            self.w = self.ncols * self.cw + (self.ncols - 1) * CG + 2 * self.fp
            self.h = nrows * self.ch + (nrows - 1) * CG + 2 * self.fp
        else:
            self.w = max(96, round(max(self.text_w(t, c.split()[0]) for t, c in self.lines) + 2 * PADX))
            self.h = LINE0 + LINE * (len(self.lines) - 1) + 9


class Edge:
    def __init__(self, s, d, label, dashed=False, rels=(), sport=None, sideok=False):
        self.s, self.d, self.label, self.dashed = s, d, label, dashed
        self.rels = list(rels)
        self.sport, self.sideok = sport, sideok


class Fig:
    def __init__(self, gid, title, comp, main):
        self.gid, self.title, self.comp, self.main = gid, title, comp, main
        self.nodes, self.order, self.E = {}, [], []
        self.choosers, self.conds, self.dropped = [], [], []    # dropped: relations left to the tables

    def add(self, n):
        if n.key not in self.nodes:
            self.nodes[n.key] = n
            self.order.append(n.key)
        return self.nodes[n.key]

    def edge(self, s, d, label, **kw):
        if s == d:
            return None
        for e in self.E:
            if e.s == s and e.d == d and e.label == label and e.sport == kw.get("sport"):
                e.rels += [r for r in kw.get("rels", ()) if r not in e.rels]
                return e
        e = Edge(s, d, label, **kw)
        self.E.append(e)
        return e


def rel_label(k, l, incoming):
    if k == "assoc":
        return f"used as {l} by" if incoming else f"uses as {l}"
    if k == "bound":
        return f"used for {l} by" if incoming else f"uses for {l}"
    n = int(l)
    what = "a method" if n == 1 else f"{n} methods"
    return f"used in {what} of" if incoming else f"uses in {what}"


def build(ctx, gr):
    """The figure of one component (or one part of it)."""
    gid, title, traits, main = gr[:4]
    opts = gr[4] if len(gr) > 4 else {}
    comp = ctx.group_of_graph[gid]
    f = Fig(gid, title, comp, main)
    inside = list(traits)
    sup_in = {t: [s for s in supertraits(ctx.TR[t]["head"]) if s in inside] for t in inside}

    # Group boxes: the capability groups of an umbrella (its supertraits, which
    # relate to nothing else here), or the sub-traits of one base trait.
    gof, groups = {}, {}
    for u in inside:
        mem = [s for s in sup_in[u] if s != main]
        if len(mem) >= FAN and all(set(sup_in[m]) <= set(mem) for m in mem):
            prev = {m: [s for s in sup_in[m] if s in mem] for m in mem}
            heads = [m for m in mem if not prev[m]]
            chain = None
            if len(heads) == 1 and all(len(v) <= 1 for v in prev.values()) and any(prev.values()):
                nxt = {v[0]: m for m, v in prev.items() if v}
                chain, cur = [], heads[0]
                while cur and cur not in chain:
                    chain.append(cur)
                    cur = nxt.get(cur)
                if len(chain) != len(mem):
                    chain = None
            gk = "g:" + u
            groups[gk] = {"kind": "parts", "anchor": u, "members": chain or mem, "chain": chain is not None}
            for m in chain or mem:
                gof[m] = gk
    for p in inside:
        kids = [t for t in inside if t not in gof and t != main and t != p and sup_in[t] == [p]]
        if len(kids) >= FAN:
            gk = "g:" + p + ":sub"
            groups[gk] = {"kind": "subs", "anchor": p, "members": kids, "chain": False}
            for m in kids:
                gof[m] = gk
    K = lambda t: gof.get(t) or ("t:" + t)
    tags = {t: [] for t in inside}      # notes on a group member's line

    # Nodes: the main trait first, then the figure's traits in order.
    for n in sorted(inside, key=lambda t: (t != main, inside.index(t))):
        if n in gof:
            gk = gof[n]
            if gk not in f.nodes:
                gi = groups[gk]
                nd = f.add(Node(gk, "group", 3, [], cls="grp"))
                nd.gi = gi
            continue
        t = ctx.TR[n]
        f.add(Node("t:" + n, "trait", 3, [(n, "nm"), (counts_line(t["items"]), "mu")], href="#t-" + n,
                   tip=f'{n} — {t["file"]}:{t["line"]}', cls="um" if n == main else ""))

    local = opts.get("local")

    def other_comp(name):
        return not (name in ctx.comp and ctx.comp[name][0] == comp)

    def ext(name):
        """A trait drawn in another figure: dashed, its second line names that figure."""
        key = "x:" + name
        if key not in f.nodes:
            if name in ctx.TR:
                where = ctx.graph_title(name) if not other_comp(name) else ctx.comp[name][1]
                f.add(Node(key, "ext", 4, [(name, "nm"), (where, "mu")], href="#t-" + name,
                           tip=f'{name} — {ctx.TR[name]["file"]}:{ctx.TR[name]["line"]}', cls="ex"))
            else:
                d0 = ctx.extra[name][0]
                f.add(Node(key, "ext", 4, [(name, "nm"), ("not in this reference", "mu")],
                           tip=f'{name} — {d0["file"]}:{d0["line"]}', cls="ex"))
        return key

    # Supertrait relations. A union of three or more traits drawn here (a checklist such as
    # CompleteAddressing) lists them in its own box instead of drawing an edge from each.
    anchors = {gi["anchor"] for gi in groups.values() if gi["kind"] == "parts"}
    unions = {n: sup_in[n] for n in inside if len(sup_in[n]) >= FAN and n not in anchors}
    part_edges = {}    # (group key, whole) -> members that are part of it
    for n in inside:
        for k, b, l in ctx.rel[n]:
            if k != "super":
                continue
            rel = f"super:{n}:{b}"
            if n in unions and b in inside:
                continue
            if b not in inside:
                f.edge(K(n), ext(b), "extends", dashed=other_comp(b), rels=[rel])
                continue
            gn, gb = gof.get(n), gof.get(b)
            if gn and gn == gb:
                continue        # stated by the group box (chained or independent)
            if gb and groups[gb]["kind"] == "parts" and groups[gb]["anchor"] == n:
                f.edge(gb, K(n), "are part of", rels=[rel], sideok=True)
                continue
            if gn and groups[gn]["kind"] == "subs" and groups[gn]["anchor"] == b:
                f.edge(gn, K(b), "extend", rels=[rel], sideok=True)
                continue
            if len(sup_in[n]) >= 2:     # n is a union: b is part of it
                if gb:
                    part_edges.setdefault((gb, n), []).append((b, rel))
                else:
                    f.edge(K(b), K(n), "is part of", rels=[rel], sideok=True)
            else:
                f.edge(K(n), K(b), "extends" + (" " + b if gb else ""), rels=[rel], sideok=True)
    for (gk, whole), mem in part_edges.items():
        allm = groups[gk]["members"]
        names = [b for b, _ in mem]
        lab = "are part of" if len(names) == len(allm) else f"{len(names)} are part of"
        for m in allm:
            if m not in names:
                tags[m].append("not in " + whole)
        f.edge(gk, K(whole), lab, rels=[r for _, r in mem], sideok=True)

    for n, parts in unions.items():
        nd = f.nodes["t:" + n]
        nd.lines.append(("requires all of:", "mu"))
        cur = ""
        for j, b in enumerate(parts):
            piece = b + ("," if j < len(parts) - 1 else "")
            if cur and len(cur) + 1 + len(piece) > 38:
                nd.lines.append((cur, "ln"))
                cur = piece
            else:
                cur = (cur + " " + piece).strip()
        nd.lines.append((cur, "ln"))

    # Associated types, bounds and method signatures: outgoing, then incoming from other figures.
    for n in inside:
        for k, b, l in ctx.rel[n]:
            if k == "super":
                continue
            rel = f"{k}:{n}:{b}:{l}"
            src = K(n)
            if b in inside:
                dst = K(b)
                if src == dst or (src.startswith("g:") and groups[src]["anchor"] == b):
                    tags[n].append(rel_label(k, l, False).replace("uses ", f"uses {b} "))
                    continue
                lab = rel_label(k, l, False)
                if dst.startswith("g:"):
                    lab += " " + b
                f.edge(src, dst, lab, rels=[rel], sport=n if src.startswith("g:") else None)
            elif not (local and not other_comp(b)):
                f.edge(src, ext(b), rel_label(k, l, False), dashed=other_comp(b), rels=[rel],
                       sport=n if src.startswith("g:") else None)
    for o in sorted(ctx.TR):
        if o in inside or (local and not other_comp(o)):
            continue
        for k, b, l in ctx.rel[o]:
            if b in inside:
                rel = f"{k}:{o}:{b}:{l}"
                if k == "super":
                    f.edge(K(b), ext(o), "extended by", dashed=other_comp(o), rels=[rel],
                           sport=b if K(b).startswith("g:") else None)
                else:
                    f.edge(K(b), ext(o), rel_label(k, l, True), dashed=other_comp(o), rels=[rel],
                           sport=b if K(b).startswith("g:") else None)

    # Two traits that name each other through associated types: the edge of the one listed
    # first in the reference stays; the other direction is in the trait tables.
    for e1 in list(f.E):
        for e2 in list(f.E):
            if e1 is e2 or e1 not in f.E or e2 not in f.E or (e1.s, e1.d) != (e2.s, e2.d):
                continue
            if e1.rels[0].startswith("assoc:") and e2.rels[0].startswith("assoc:") \
                    and e1.label.startswith("uses as") and e2.label.startswith("used as"):
                u1, u2 = e1.rels[0].split(":")[1], e2.rels[0].split(":")[1]
                drop = e2 if ctx.order.index(u1) < ctx.order.index(u2) else e1
                f.E.remove(drop)
                f.dropped += drop.rels

    # `use X as Name`: a listed trait that, in some builds, is another listed trait.
    for name in inside:
        for d in ctx.reexports.get(name, []):
            if d["target"] in ctx.TR:
                tgt = K(d["target"]) if d["target"] in inside else ext(d["target"])
                arm = "otherwise" if d["arm"] == "_" else plain([d["arm"]]) if d["arm"] else ""
                f.edge(K(name), tgt, ("is, " + arm) if arm else "is", rels=[f"use:{name}:{d['target']}"], sideok=True)
                if d["arm"]:
                    f.conds.append(f'<code>{E(name)}</code> is <code>{E(d["target"])}</code> when <code>{E(norm(d["arm"]))}</code>')

    # Implementations. Blanket impls are written on their trait; the rest are chips,
    # and the types that implement the same traits of this figure share a frame.
    alias_names = {a["name"] for a in ctx.aliases}
    by_type, blanket, alias_impl = {}, {}, {}
    for n in inside:
        for ty, i in ctx.prod_impls(n):
            if i.get("blanket"):
                blanket.setdefault(n, []).append(i)
            elif ty in alias_names:
                alias_impl.setdefault(ty, []).append((n, i))
            else:
                by_type.setdefault(ty, []).append((n, i))
    # Frames: the traits that have the same set of implementing types share one (a type
    # that implements traits with different sets is a chip in each of their frames).
    tset = {}
    for ty in sorted(by_type):
        for n, _ in by_type[ty]:
            if ty not in tset.setdefault(n, []):
                tset[n].append(ty)
    frames = {}
    for n in inside:
        if n in tset:
            same = tuple(m for m in inside if tset.get(m) == tset[n])
            frames.setdefault(same, sorted(tset[n]))

    # Which alias picks which frame: one whose types cover every arm of the alias.
    picks = {}      # alias -> [entries]
    for a in ctx.aliases:
        picks.setdefault(a["name"], []).append(a)
    arm_of = {}     # type -> [(alias, arm text)]
    fkey = {}
    alias_frame = {}
    for fi, (trs, tys) in enumerate(frames.items()):
        fkey[trs] = f"f:{fi}"
    for name, ents in picks.items():
        tgts = {"!" if e["target"] == "!" else base(e["target"]) for e in ents}
        if any(re.match(r"<\s*\w+\s+as\s+\w+\s*>::\w+$", e["target"]) for e in ents):
            continue
        for trs, tys in frames.items():
            if tgts <= {base(t) for t in tys}:
                alias_frame[name] = trs
                for e in ents:
                    arm = None if e["arm"] is None else ("default" if e["arm"] == "_" else plain([e["arm"]]))
                    tb = "!" if e["target"] == "!" else base(e["target"])
                    for t in tys:
                        if base(t) == tb and arm:
                            arm_of.setdefault(t, []).append((name, arm))
                break

    def table_conds(i):
        return {norm(re.sub(r"^#\[cfg\((.*)\)\]$", r"\1", " ".join(c.split()))) for c in i["cfg"]}

    lost = {}   # (trait, missing conds) -> types: conditions the trait tables do not show
    for trs, tys in frames.items():
        fk = fkey[trs]
        fr = f.add(Node(fk, "frame", 2, [], cls="fr"))
        C = {(ty, n): set(exact_conds(i["conds"])) for ty in tys for n, i in by_type[ty] if n in trs}
        chip_c = {ty: set.intersection(*[C[(ty, n)] for n, _ in by_type[ty] if n in trs]) for ty in tys}
        for ty in sorted(tys, key=lambda t: (t.lstrip("!()") == "", t)):
            lines = [(type_label(ty), "ln")]
            bl = []
            for n, i in by_type[ty]:
                if n not in trs:
                    continue
                for p, bs in sorted(i.get("bounds", {}).items()):
                    known = [b for b in bs if ctx.known(b) and b not in inside]
                    s_ = f"{p}: {' + '.join(known)}"
                    if known and s_ not in bl:
                        bl.append(s_)
            if bl:
                lines.append(("; ".join(bl), "mu"))
            if ty in arm_of:
                tag = " · ".join(sorted({arm for _, arm in arm_of[ty]}))
            else:
                tag = ("only " + plain(sorted(chip_c[ty]))) if chip_c[ty] else ""
            if tag:
                lines.append((tag, "mu"))
            ents = [(n, i) for n, i in by_type[ty] if n in trs]
            fr.chips.append({"lines": lines, "type": ty,
                             "tip": f"{ty} — " + "; ".join(f'{i["file"]}:{i["line"]}' for _, i in ents[:3]) + ("…" if len(ents) > 3 else "")})
            for n, i in ents:
                miss = tuple(c for c in exact_conds(i["conds"]) if c not in table_conds(i))
                if miss:
                    lost.setdefault((n, miss), []).append(ty)
        fr.ncols = len(fr.chips)
        done = set()
        for n in trs:
            dst = K(n)
            rels = [f"impl:{ty}:{n}" for ty in tys]
            extra = set.intersection(*[C[(ty, n)] - chip_c[ty] for ty in tys])
            if dst.startswith("g:"):
                if extra:
                    tags[n].append("only " + plain(sorted(extra)))
                f.edge(fk, dst, "implements", rels=rels)
                continue
            f.edge(fk, dst, ("only " + plain(sorted(extra))) if extra else "implements", rels=rels)
        for gk, gi in groups.items():
            if any(m in trs for m in gi["members"]):
                for m in gi["members"]:
                    if m not in trs and not blanket.get(m):
                        tags[m].append("not implemented by these")
    merged = {}     # the same types under the same conditions: one line naming every trait
    for (n, miss), tys in lost.items():
        merged.setdefault((tuple(tys), miss), []).append(n)
    for (tys, miss), ns_ in merged.items():
        f.conds.append(f'<code>impl {E(", ".join(ns_))}</code> for {", ".join(f"<code>{E(t)}</code>" for t in tys)}: '
                       + ", ".join(f"<code>{E(c)}</code>" for c in miss))

    # Blanket impls: a line on their trait (or the member's line in a group box).
    for n, ents in blanket.items():
        for i in ents:
            known = [b for v in i.get("bounds", {}).values() for b in v if ctx.known(b)]
            when = plain(exact_conds(i["conds"]))
            if not known:
                txt = "blanket impl for every type"
            elif set(sup_in[n]) and set(sup_in[n]) <= set(known):
                txt = f"blanket impl: any type with all {len(sup_in[n])}"
            else:
                txt = f"blanket impl, {len(known)} bounds"
            if when:
                txt += ", " + when
            if n in gof:
                tags[n].append(txt.replace(" for every type", ""))
            else:
                nd = f.nodes["t:" + n]
                if len(txt) > 30 and ", " in txt:     # two short lines rather than one wide one
                    a_, b_ = txt.split(", ", 1)
                    nd.lines += [(a_ + ",", "mu"), (b_, "mu")]
                else:
                    nd.lines.append((txt, "mu"))
            miss = [c for c in exact_conds(i["conds"]) if c not in table_conds(i)]
            if miss:
                f.conds.append(f'<code>blanket impl {E(n)}</code>: ' + ", ".join(f"<code>{E(c)}</code>" for c in miss))

    # Aliases (band 1), each with its chooser on its first line.
    for name, ents in picks.items():
        e0 = ents[0]
        pm = re.match(r"<\s*(\w+)\s+as\s+(\w+)\s*>::(\w+)$", e0["target"])
        key = "a:" + name
        tip = f'{name} — {e0["file"]}:{e0["line"]}'
        if pm:
            bse, tr, at = pm.groups()
            it = next((i for i in ctx.TR.get(tr, {"items": []})["items"] if i["kind"] == "type" and i["name"] == at), None)
            bt = [b for b in (assoc_type(it["sig"])[2] if it else []) if b in inside]
            if not bt:
                continue
            f.add(Node(key, "alias", 1, [(f"= {bse}::{at}", "mu"), (name, "nm")], tip=tip, cls="al"))
            tgt = next((fkey[trs] for trs in frames if bt[0] in trs), None)
            if tgt is None or ctx.test_impls(bt[0]):
                tgt = K(bt[0])
            n_imp = len(frames[next(trs for trs in frames if fkey[trs] == tgt)]) if tgt.startswith("f:") else 0
            f.edge(key, tgt, "picks one" if n_imp != 1 else "picks", rels=[f"alias:{name}:{e0['target']}"])
            f.choosers.append({"kind": "proj", "alias": name, "base": bse, "assoc": at, "trait": bt[0], "n": n_imp})
            continue
        if name not in alias_frame:
            continue
        trs = alias_frame[name]
        arms = [e for e in ents if e["arm"] is not None]
        if arms:
            fs = []
            for e in arms:
                if e["arm"] != "_":
                    fs += [x for x in features_of(e["arm"]) if x not in fs]
            if len(fs) <= 2 and len(" or ".join(fs)) <= 30:
                first = "cargo feature " + " or ".join(fs)
            else:
                first = "a cargo feature for each"
            f.conds += [f'<code>{E(name)} = {E(last_seg(e["target"]))}</code> when '
                        + ("no earlier arm holds" if e["arm"] == "_" else f'<code>{E(norm(e["arm"]))}</code>')
                        for e in arms]
        else:
            first = "= " + last_seg(e0["target"]) if len(last_seg(e0["target"])) <= 34 else "type alias"
        f.add(Node(key, "alias", 1, [(first, "mu"), (name, "nm")], tip=tip, cls="al"))
        n_imp = len({base(e["target"]) for e in ents})
        f.edge(key, fkey[trs], "picks one" if n_imp > 1 else "picks",
               rels=[f"alias:{name}:{e['target']}" for e in ents])
        f.choosers.append({"kind": "feature" if arms else "fixed", "alias": name, "trait": trs[0],
                           "n": len(frames[trs]), "target": last_seg(e0["target"])})
    # An alias that is itself the implementing type (`impl CommitDriver for SelectedVisibility`).
    for ty, ents in sorted(alias_impl.items()):
        if "a:" + ty in f.nodes:
            for n in sorted({n for n, _ in ents}, key=inside.index):
                f.edge("a:" + ty, K(n), "implements", rels=[f"impl:{ty}:{n}"])
            for n, i in ents:
                miss = [c for c in exact_conds(i["conds"]) if c not in table_conds(i)]
                if miss:
                    f.conds.append(f'<code>impl {E(n)} for {E(ty)}</code>: ' + ", ".join(f"<code>{E(c)}</code>" for c in miss))
    # Run-time choices.
    for t, (who, how) in RUN_TIME_CHOICE.items():
        if t not in inside:
            continue
        gk = next((gk for gk, gi in groups.items() if gi["anchor"] == t and gi["kind"] == "parts"), None)
        mem = set(groups[gk]["members"]) if gk else set()
        tgts = [fkey[trs] for trs in frames if t in trs or mem & set(trs)]
        if tgts:
            rk = "r:" + t
            f.add(Node(rk, "alias", 1, [("at run time", "mu"), (who, "nm")], tip=f"{who} — {how}", cls="al rt"))
            for fk in tgts:
                f.edge(rk, fk, "picks one", rels=[f"runtime:{t}"])
            f.choosers.append({"kind": "runtime", "who": who, "trait": t,
                               "n": sum(len(tys) for trs, tys in frames.items() if fkey[trs] in tgts)})

    # Implementations in other figures of this component whose bounds name this figure's traits.
    if opts.get("impl_users"):
        users = {}
        for o in sorted(ctx.TR):
            if o in inside or ctx.group_of_graph.get(ctx.graph_of.get(o)) != comp:
                continue
            for ty, i in ctx.prod_impls(o):
                if i.get("blanket"):
                    continue
                for p, bs in sorted(i.get("bounds", {}).items()):
                    for b in bs:
                        if b in inside:
                            u = users.setdefault((b, p), {"types": [], "fig": ctx.graph_title(o), "rels": []})
                            if ty not in u["types"]:
                                u["types"].append(ty)
                            u["rels"].append(f"ibound:{ty}:{p}:{b}")
        for (b, p), u in users.items():
            yk = f"y:{b}:{p}"
            f.add(Node(yk, "ext", 4, [(t, "ln") for t in sorted(u["types"])] + [(f"implement {u['fig']}", "mu")],
                       tip="; ".join(sorted(u["types"])), cls="ex"))
            f.edge(K(b), yk, f"used as {p} by", rels=sorted(set(u["rels"])))

    # Group boxes: title and member lines.
    for gk, gi in groups.items():
        nd = f.nodes[gk]
        m = gi["members"]
        if gi["kind"] == "parts":
            nd.title = [f"{len(m)} capability groups of {gi['anchor']},",
                        "chained in vtable order: each extends the one before" if gi["chain"]
                        else "independent: none requires another"]
        else:
            nd.title = [f"{len(m)} sub-traits of {gi['anchor']}"]
        for j, name in enumerate(m):
            txt = (f"{j + 1:>2} " if gi["chain"] else "") + name
            tg = tags.get(name, [])
            nd.members.append({"name": name, "text": txt + ("  · " + "; ".join(tg) if tg else ""),
                               "label": txt, "tag": "; ".join(tg)})
        nd.tip = f"{gi['anchor']}: " + ", ".join(m)
    for k in f.order:
        f.nodes[k].size()
    f.groups = groups
    f.gof = gof
    f.unions = unions
    return f


# ---------- layout ----------
def band3_rows(f):
    """Rows of the interface band, top to bottom: every in-band edge points down, or sideways
    from a box to the main trait on its left (a sub-trait or group box that extends or forms it)."""
    b3 = [k for k in f.order if f.nodes[k].band == 3]
    out = {k: [] for k in b3}
    sideok = {}
    for e in f.E:
        if e.s in out and e.d in out and e.d not in out[e.s]:
            out[e.s].append(e.d)
        if e.s in out and e.d in out and e.sideok:
            sideok[(e.s, e.d)] = True
    side = {}

    def depths():
        memo = {}

        def dp(u, stack):
            if u in memo:
                return memo[u]
            if u in stack:
                return 0
            v = 0
            for w in out[u]:
                v = max(v, dp(w, stack | {u}) + (0 if side.get(u) == w else 1))
            memo[u] = v
            return v
        return {u: dp(u, frozenset()) for u in b3}
    mk = "t:" + f.main if f.main else None
    # Only the main trait takes a box beside it; other chains stack, which keeps the rows narrow.
    cands = sorted((p for p in sideok if p[1] == mk), key=lambda p: (b3.index(p[0]), b3.index(p[1])))
    for u, w in cands:
        if u in side or w in side or u in side.values() or w in side.values():
            continue
        if f.nodes[u].w + f.nodes[w].w + GAPX + 120 > MAXC:
            continue      # too wide side by side: the box goes above the trait it points to
        side[u] = w
        d = depths()
        if not all(d[a] == d[b] and all(d[x] < d[a] for x in out[a] if x != b) for a, b in side.items()):
            del side[u]
    d = depths()
    f.sgap = {}
    for u, w in side.items():
        lab = next(e.label for e in f.E if e.s == u and e.d == w)
        f.sgap[u] = max(GAPX, round(len(lab) * CW_LB + 8 + 16))
    top = max(d.values()) if d else 0
    rows = []
    for lvl in range(top, -1, -1):
        blocks = []
        for k in b3:
            if d[k] != lvl or k in side:
                continue
            blk = [k] + [u for u, w in side.items() if w == k]
            blocks.append(blk)
        if blocks:
            rows.append(blocks)
    f.side = side
    linked = {k for k in b3 if out[k] or any(k in v for v in out.values())}
    for i, r in enumerate(list(rows)):
        if sum(block_w(f, b) for b in r) + GAPX * (len(r) - 1) > MAXC:
            lone = [b for b in r if len(b) == 1 and b[0] not in linked and b[0] != mk]
            if lone and len(lone) < len(r):
                rows[i] = [b for b in r if b not in lone]
                rows.append(lone)
    return rows


def block_w(f, blk):
    return sum(f.nodes[k].w for k in blk) + sum(f.sgap.get(k, GAPX) for k in blk[1:])


def place_block(f, blk, x):
    for j, k in enumerate(blk):
        if j:
            x += f.sgap.get(k, GAPX)
        f.nodes[k].x = x
        x += f.nodes[k].w


def pack(items, anc, wid, lo, hi):
    """x of the items of one row, in this order, each as near its anchor as the others allow, within [lo, hi]."""
    blocks = []   # [items, start]
    for n in items:
        blocks.append([[n], anc[n] - wid[n] / 2])
        while len(blocks) > 1:
            a, b = blocks[-2], blocks[-1]
            aw = sum(wid[m] for m in a[0]) + GAPX * (len(a[0]) - 1)
            if a[1] + aw + GAPX <= b[1]:
                break
            its = a[0] + b[0]
            offs, o = [], 0
            for m in its:
                offs.append(o)
                o += wid[m] + GAPX
            start = sum(anc[m] - wid[m] / 2 - off for m, off in zip(its, offs)) / len(its)
            blocks[-2:] = [[its, start]]
    out = []
    for its, start in blocks:
        x = start
        for m in its:
            out.append((m, x))
            x += wid[m] + GAPX
    if not out:
        return []
    # clamp into [lo, hi]: push right from the left edge, then left from the right edge
    xs = [x for _, x in out]
    for j in range(len(out)):
        xs[j] = max(xs[j], lo if j == 0 else xs[j - 1] + wid[out[j - 1][0]] + GAPX)
    for j in range(len(out) - 1, -1, -1):
        xs[j] = min(xs[j], (hi if j == len(out) - 1 else xs[j + 1] - GAPX) - wid[out[j][0]])
    return [(m, x) for (m, _), x in zip(out, xs)]


def layout(f, gaps=None):
    x0 = GUTTER + MARGIN
    rows3 = band3_rows(f)
    b1 = [k for k in f.order if f.nodes[k].band == 1]
    b2 = [k for k in f.order if f.nodes[k].band == 2]
    b4 = [k for k in f.order if f.nodes[k].band == 4]
    rw = lambda ks: sum(f.nodes[k].w for k in ks) + GAPX * (len(ks) - 1)
    # Frames: chips side by side, fewer columns for the widest frame until the band fits.
    for k in b2:
        nd = f.nodes[k]
        while nd.ncols > 1 and nd.w > MAXC:
            nd.ncols -= 1
            nd.size()
    while rw(b2) > MAXC:
        wide = [k for k in b2 if f.nodes[k].ncols > 1]
        if not wide:
            break
        k = max(wide, key=lambda k: (f.nodes[k].w, -b2.index(k)))
        f.nodes[k].ncols -= 1
        f.nodes[k].size()
    rowsw = [sum(block_w(f, b) for b in r) + GAPX * (len(r) - 1) for r in rows3]
    single = [f.nodes[k].w for k in f.order]
    CWd = max([min(MAXC, max(rowsw + [rw(b1), rw(b2), rw(b4), 300]))] + rowsw + single)
    lo, hi = x0, x0 + CWd
    nb = {}
    for e in f.E:
        nb.setdefault(e.s, []).append(e.d)
        nb.setdefault(e.d, []).append(e.s)
    placed = set()
    cx = lambda k: f.nodes[k].x + f.nodes[k].w / 2
    # Interface rows: the widest centred, the others under or over their neighbours.
    wi = min(range(len(rows3)), key=lambda i: (-rowsw[i], i)) if rows3 else 0
    order3 = sorted(range(len(rows3)), key=lambda i: (abs(i - wi), i))   # outward from the widest row
    for i in order3:
        r = rows3[i]
        anc = {}
        # anchored to the neighbours in the placed row next to it (towards the widest), else any placed one
        near = {k for j in (i - 1, i + 1) if 0 <= j < len(rows3) and abs(j - wi) < abs(i - wi) for blk in rows3[j] for k in blk}
        for bi, blk in enumerate(r):
            cs = [cx(m) for k in blk for m in nb.get(k, []) if m in placed and m in near] \
                or [cx(m) for k in blk for m in nb.get(k, []) if m in placed]
            anc[bi] = sum(cs) / len(cs) if cs else None
        if not placed:
            x = lo + (CWd - rowsw[i]) / 2
            for blk in r:
                place_block(f, blk, x)
                x += block_w(f, blk) + GAPX
        else:
            wid = {bi: block_w(f, blk) for bi, blk in enumerate(r)}
            dflt = lo + CWd / 2
            # unanchored blocks keep their place relative to their neighbours in the row
            for bi in range(len(r)):
                if anc[bi] is None:
                    anc[bi] = dflt
            seq = sorted(range(len(r)), key=lambda bi: (round(anc[bi], 3), bi))
            for bi, x in pack(seq, anc, wid, lo, hi):
                place_block(f, r[bi], x)
            rows3[i] = [r[bi] for bi in seq]
        placed |= {k for blk in rows3[i] for k in blk}
    # Anchored bands: implementations under the choosers... placed after the interface,
    # then the choosers over them and the other figures' traits under the interface.
    rows_of = {}
    for band, ids in ((2, b2), (1, b1), (4, b4)):
        if not ids:
            continue
        anc = {}
        for k in ids:
            cs = [cx(m) for m in nb.get(k, []) if m in placed]
            anc[k] = sum(cs) / len(cs) if cs else lo + CWd / 2
        seq = sorted(ids, key=lambda k: (round(anc[k], 3), f.order.index(k)))
        kk = 1
        while True:
            chunks = [seq[j::kk] for j in range(kk)]
            if all(rw(ch) <= CWd for ch in chunks) or kk >= len(seq):
                break
            kk += 1
        wid = {k: f.nodes[k].w for k in ids}
        rows_of[band] = []
        for ch in chunks:
            for k, x in pack(ch, anc, wid, lo, hi):
                f.nodes[k].x = x
            rows_of[band].append(ch)
            placed |= set(ch)
    rows = [(1, r) for r in rows_of.get(1, [])] + [(2, r) for r in rows_of.get(2, [])] \
        + [(3, [k for blk in r for k in blk]) for r in rows3] + [(4, r) for r in rows_of.get(4, [])]
    if gaps is None or len(gaps) != len(rows):
        gaps = [GAP0] * len(rows)
    y = MARGIN
    f.rows = []
    for ri, (band, ids) in enumerate(rows):
        if ri:
            y += gaps[ri] + (BAND_GAP if band != rows[ri - 1][0] else 0)
        h = max(f.nodes[k].h for k in ids)
        for k in ids:
            f.nodes[k].y = y
        f.rows.append({"band": band, "ids": ids, "y": y, "h": h})
        y += h
    f.H = y + MARGIN
    f.W = max(x0 + CWd, max(f.nodes[k].x + f.nodes[k].w for k in f.order)) + MARGIN
    f.row_of = {k: i for i, r in enumerate(f.rows) for k in r["ids"]}
    return gaps


# ---------- routing and labels ----------
def box(f, k):
    n = f.nodes[k]
    return (n.x, n.y, n.w, n.h)


def member_y(f, k, member):
    """y of a group member's line, and whether it sits in the last column (where it can have a side port)."""
    nd = f.nodes[k]
    j = [m["name"] for m in nd.members].index(member)
    col, row = divmod(j, nd.rows)
    y = nd.y + 10 + LINE * len(nd.title) + 6 + LINE * row + LINE / 2
    return y, col == nd.ncols - 1


def route(f):
    """A polyline per edge: down from the bottom of one box to the top of another, around the boxes
    of the rows between, or sideways to the neighbour on the left."""
    ends = {}
    for i, e in enumerate(f.E):
        rs, rd = f.row_of[e.s], f.row_of[e.d]
        e.mode = "side" if rs == rd else "down"
        if rs > rd:
            raise ValueError(f"{f.gid}: an edge points up: {e.s} -> {e.d}")
        if e.mode == "side":
            continue
        e.port = None
        if e.sport is not None:
            yy, last = member_y(f, e.s, e.sport)
            if last:
                e.port = yy
        if e.port is None:
            ends.setdefault((e.s, "bot"), []).append(i)
        ends.setdefault((e.d, "top"), []).append(i)
    port = {}
    for (k, side), idxs in sorted(ends.items()):
        x, y, w, h = box(f, k)
        other = lambda i: (f.E[i].d if side == "bot" else f.E[i].s)
        idxs = sorted(idxs, key=lambda i: (round(f.nodes[other(i)].x + f.nodes[other(i)].w / 2, 1), i))
        span = min(w - 16, 26 * len(idxs))
        for j, i in enumerate(idxs):
            port[(i, side)] = (round(x + w / 2 - span / 2 + span * (j + 0.5) / len(idxs), 1), y if side == "top" else y + h)
    paths = []
    for i, e in enumerate(f.E):
        if e.mode == "side":
            sx, sy, sw, sh = box(f, e.s)
            dx, dy, dw, dh = box(f, e.d)
            yy = (max(sy, dy) + min(sy + sh, dy + dh)) / 2
            if e.sport is not None and f.nodes[e.s].kind == "group":
                yy = min(max(dy + dh / 2, sy + 8), sy + sh - 8)
            pts = [(sx, yy), (dx + dw, yy)] if dx < sx else [(sx + sw, yy), (dx, yy)]
            paths.append(pts)
            continue
        lead = 9
        if e.port is not None:
            sx, sy, sw, sh = box(f, e.s)
            xr = sx + sw + 16
            pts = [(sx + sw, e.port), (xr, e.port), (xr, sy + sh + lead)]
        else:
            p0 = port[(i, "bot")]
            pts = [p0, (p0[0], p0[1] + lead)]
        p1 = port[(i, "top")]
        # straight down past the rest of the source's row (a taller neighbour may sit beside it)
        rb = f.rows[f.row_of[e.s]]["y"] + f.rows[f.row_of[e.s]]["h"] + 4
        if pts[-1][1] < rb:
            pts.append((pts[-1][0], rb))
        cur = pts[-1]
        for ri in range(f.row_of[e.s] + 1, f.row_of[e.d]):
            r = f.rows[ri]
            yin, yout = r["y"] - 4, r["y"] + r["h"] + 4
            tx, ty = p1
            fr = (yin - cur[1]) / (ty - cur[1]) if ty != cur[1] else 0
            xc = cur[0] + (tx - cur[0]) * max(0, min(1, fr))
            fr2 = (yout - cur[1]) / (ty - cur[1]) if ty != cur[1] else 0
            xo = cur[0] + (tx - cur[0]) * max(0, min(1, fr2))
            obst = []
            spans = [(f.nodes[k].x - 8, f.nodes[k].x + f.nodes[k].w + 8) for k in r["ids"]]
            # a sideways pair is one obstacle: nothing passes between a box and the one it points to
            for u, w in f.side.items():
                if u in r["ids"] and w in r["ids"]:
                    a_ = min(f.nodes[u].x, f.nodes[w].x) - 8
                    b_ = max(f.nodes[u].x + f.nodes[u].w, f.nodes[w].x + f.nodes[w].w) + 8
                    spans.append((a_, b_))
            for a, b in sorted(spans):
                if obst and a <= obst[-1][1]:
                    obst[-1] = (obst[-1][0], max(obst[-1][1], b))
                else:
                    obst.append((a, b))
            lo_, hi_ = min(xc, xo), max(xc, xo)
            if any(a < hi_ and lo_ < b for a, b in obst):
                gaps_ = []
                edges_ = [(-1e9, GUTTER + 4)] + obst + [(f.W - 4, 1e9)]
                for a, b in zip(edges_, edges_[1:]):
                    if b[0] - a[1] > 4:
                        gaps_.append((a[1], b[0]))
                gx = min((min(max(xc, a + 3), b - 3) for a, b in gaps_), key=lambda x: (abs(x - xc), x))
                pts += [(gx, yin), (gx, yout)]
                cur = (gx, yout)
        pts += [(p1[0], p1[1] - lead), p1]
        paths.append(simplify(pts))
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


def seglen(a, b):
    return abs(a[0] - b[0]) + abs(a[1] - b[1])


def band_titles(f):
    """(band, x, y, width) of each band's title in the gutter, and the y of the rules between bands."""
    out, rules, seen = [], [], set()
    for i, r in enumerate(f.rows):
        if r["band"] in seen:
            continue
        seen.add(r["band"])
        out.append((r["band"], MARGIN, r["y"], len(BANDS[r["band"]]) * FS["bt"] * 0.6))
        if i:
            p = f.rows[i - 1]
            rules.append(round((p["y"] + p["h"] + r["y"]) / 2, 1))
    return out, rules


def place_labels(f, paths):
    obst = [box(f, k) for k in f.order] + [(x, y, w, 18) for _, x, y, w in band_titles(f)[0]]
    placed, bad = [], []
    for e, pts in zip(f.E, paths):
        text = e.label
        if not text:
            placed.append(None)
            continue
        w, h = len(text) * CW_LB + 8, 17
        segs = sorted(range(len(pts) - 1), key=lambda i: (-seglen(pts[i], pts[i + 1]), i))
        best = None
        for i in segs:
            (xa, ya), (xb, yb) = pts[i], pts[i + 1]
            for t in (0.5, 0.32, 0.68, 0.18, 0.82):
                px, py = xa + (xb - xa) * t, ya + (yb - ya) * t
                cands = (px - w / 2, px + 5, px - w - 5)
                if ya == yb:     # a sideways edge: the label above or below the line
                    cands = ()
                    for bx_ in (px - w / 2,):
                        for by_ in (py - h - 3, py + 3):
                            b = (bx_, by_, w, h)
                            if b[0] < GUTTER or b[0] + w > f.W - 2 or b[1] < 2 or b[1] + h > f.H - 2:
                                continue
                            sc = sum(overlap(b, o) for o in obst) + sum(overlap(b, o) for o in placed if o)
                            if best is None or sc < best[0]:
                                best = (sc, b)
                for bx_ in cands:
                    b = (bx_, py - h / 2, w, h)
                    if b[0] < GUTTER or b[0] + w > f.W - 2 or b[1] < 2 or b[1] + h > f.H - 2:
                        continue
                    sc = sum(overlap(b, o) for o in obst) + sum(overlap(b, o) for o in placed if o)
                    if best is None or sc < best[0]:
                        best = (sc, b)
                    if sc == 0:
                        break
                if best and best[0] == 0:
                    break
            if best and best[0] == 0:
                break
        if best is None:
            best = (1, (pts[0][0], pts[0][1], w, h))
        placed.append(best[1])
        if best[0] > 0:
            bad.append((e.s, e.d, best[1]))
    return placed, bad


def solve(f):
    """Layout, route and label; widen the row gaps that a colliding label sits in, until none collides."""
    gaps = None
    for _ in range(16):
        gaps = layout(f, gaps)
        paths = route(f)
        labels, bad = place_labels(f, paths)
        if not bad:
            break
        grow = False
        for s, d, b in bad:
            cy = b[1] + b[3] / 2
            ri = next((i for i, r in enumerate(f.rows) if cy < r["y"]), None)
            if ri and cy > f.rows[ri - 1]["y"] + f.rows[ri - 1]["h"] - 4:
                gaps[ri] += 16
                grow = True
        if not grow:
            break
    f.paths, f.labels, f.bad = paths, labels, bad
    return f


# ---------- rendering ----------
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


def text(x, y, t, c, extra=""):
    return f'<text x="{x:.1f}" y="{y:.1f}" class="{c}" font-size="{FS[c.split()[0]]}"{extra}>{E(t)}</text>'


def render_node(f, k):
    n = f.nodes[k]
    tip = f"<title>{E(n.tip or n.lines[0][0])}</title>" if (n.tip or n.lines) else ""
    if n.kind == "group":
        w, h = n.w - 4, n.h - 4
        parts = [f'<rect class="bk" x="{n.x + 4:.1f}" y="{n.y + 4:.1f}" width="{w}" height="{h}" rx="6"/>',
                 f'<rect x="{n.x:.1f}" y="{n.y:.1f}" width="{w}" height="{h}" rx="6"/>']
        y = n.y + 10
        for t in n.title:
            parts.append(text(n.x + PADX, y + 11, t, "mu"))
            y += LINE
        y += 6
        xc = n.x + PADX
        for c in range(n.ncols):
            for r in range(n.rows):
                j = c * n.rows + r
                if j >= len(n.members):
                    break
                m = n.members[j]
                tag = f'<tspan class="mu">  · {E(m["tag"])}</tspan>' if m["tag"] else ""
                parts.append(f'<a href="#t-{E(m["name"])}"><text x="{xc:.1f}" y="{y + LINE * r + 11:.1f}" class="ln" '
                             f'font-size="{FS["ln"]}">{E(m["label"])}{tag}</text></a>')
            xc += n.colw[c] + 18
        return f'<g class="nd n-group" data-k="{E(k)}">{tip}{"".join(parts)}</g>'
    if n.kind == "frame":
        parts = [f'<rect x="{n.x:.1f}" y="{n.y:.1f}" width="{n.w}" height="{n.h}" rx="8"/>'] if n.fp else []
        for j, ch in enumerate(n.chips):
            r, c = divmod(j, n.ncols)
            cx_ = n.x + n.fp + c * (n.cw + CG)
            cy_ = n.y + n.fp + r * (n.ch + CG)
            sub = [f'<rect x="{cx_:.1f}" y="{cy_:.1f}" width="{n.cw}" height="{n.ch}" rx="4"/>']
            for li, (t, cl) in enumerate(ch["lines"]):
                sub.append(text(cx_ + 8, cy_ + 13 + li * LINE, t, cl))
            parts.append(f'<g class="chip"><title>{E(ch["tip"])}</title>{"".join(sub)}</g>')
        return f'<g class="nd n-frame" data-k="{E(k)}">{"".join(parts)}</g>'
    parts = [f'<rect x="{n.x:.1f}" y="{n.y:.1f}" width="{n.w}" height="{n.h}" rx="6"/>']
    for i, (t, c) in enumerate(n.lines):
        parts.append(text(n.x + PADX, n.y + LINE0 + i * LINE - (2 if i == 0 else 3), t, c))
    body = f'<g class="nd n-{n.kind} {n.cls}" data-k="{E(k)}">{tip}{"".join(parts)}</g>'
    return f'<a href="{E(n.href)}">{body}</a>' if n.href else body


def svg(f, aria):
    gid = f.gid
    W, H = round(f.W), round(f.H)
    out = [f'<svg class="ifg-svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}" style="--w:{W}px" role="img" '
           f'aria-label="{E(aria)}" xmlns="http://www.w3.org/2000/svg">',
           f'<defs><marker id="{gid}-ah" viewBox="0 0 12 12" refX="10.5" refY="6" markerWidth="10" markerHeight="10" '
           f'orient="auto" markerUnits="userSpaceOnUse"><path class="ah" d="M1 1.5 L11 6 L1 10.5 Z"/></marker></defs>']
    titles, rules = band_titles(f)
    for y in rules:
        out.append(f'<line class="band-rule" x1="{MARGIN}" y1="{y}" x2="{W - MARGIN}" y2="{y}"/>')
    for band, x, y, _ in titles:
        out.append(f'<text class="bt" x="{x}" y="{y + 13:.1f}" font-size="{FS["bt"]}">{E(BANDS[band])}</text>')
    for i, (e, pts) in enumerate(zip(f.E, f.paths)):
        out.append(f'<path class="eg{" ex" if e.dashed else ""}" data-e="{i}" data-f="{E(e.s)}" data-t="{E(e.d)}" '
                   f'd="{rounded(pts)}" marker-end="url(#{gid}-ah)"/>')
    for k in f.order:
        out.append(render_node(f, k))
    for i, (e, lb) in enumerate(zip(f.E, f.labels)):
        if lb:
            x, y, w, h = lb
            out.append(f'<g class="lb" data-e="{i}"><rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h}" rx="3"/>'
                       f'<text x="{x + 4:.1f}" y="{y + 12.5:.1f}" font-size="12">{E(e.label)}</text></g>')
    out.append("</svg>")
    return "".join(out)


# ---------- captions: two sentences, templates over the figure's facts ----------
def and_list(xs):
    xs = list(xs)
    return xs[0] if len(xs) == 1 else ", ".join(xs[:-1]) + " and " + xs[-1]


def caption(ctx, f):
    """Two sentences: how the implementation is chosen, then what the interface is and what it connects to.
    Names are in backticks (code in the page, plain in aria-label)."""
    q = lambda s: f"`{s}`" if re.match(r"^[\w<>*:, ']+$", s) and " " not in s.replace(", ", ",") else s
    impl_n = len({ch["type"] for k in f.order if f.nodes[k].kind == "frame" for ch in f.nodes[k].chips})
    # Sentence 1: the choosers, the main trait's first; aliases that pick the same way among one trait's
    # implementations share a clause.
    ch = sorted(f.choosers, key=lambda c: (c["trait"] != f.main, f.choosers.index(c)))
    s1, seen = [], set()
    for c in ch:
        if id(c) in seen:
            continue
        n = c["n"]
        of = f"one of the {n} implementations of {q(c['trait'])}" if n > 1 else f"the implementation of {q(c['trait'])}"
        if c["kind"] == "feature":
            same = [d for d in ch if d["kind"] == "feature" and d["trait"] == c["trait"]]
            seen |= {id(d) for d in same}
            if len(same) > 1:
                s1.append(f"cargo features pick {and_list(q(d['alias']) for d in same)}, each {of}")
            else:
                s1.append(f"a cargo feature picks {q(c['alias'])}, {of}")
        elif c["kind"] == "proj":
            s1.append(f"{q(c['alias'])} is {q(c['base'])}'s {q(c['assoc'])}" + (f", {of}" if len(ch) <= 2 else ""))
        elif c["kind"] == "runtime":
            s1.append(f"{q(c['who'])} picks {of} at run time")
        else:
            s1.append(f"{q(c['alias'])} is {q(c['target'])}, {of}")
    if not s1:
        s1 = [f"no {q('Selected*')} alias or run-time choice picks among these {impl_n} implementations"]
    sent1 = "; ".join(s1)
    # Sentence 2: the interface, then its connections.
    s2 = []
    m = f.main
    for gk, gi in f.groups.items():
        nm = len(gi["members"])
        if gi["kind"] == "parts":
            s2.append(f"{q(gi['anchor'])} is the union of {nm} capability groups, "
                      + ("chained in vtable order" if gi["chain"] else "independent of each other"))
        else:
            s2.append(f"{nm} sub-traits extend {q(gi['anchor'])}")
    for e in f.E:
        if e.d == "t:" + str(m) and e.s.startswith("t:") and e.label == "extends":
            s2.append(f"{q(e.s[2:])} extends {q(m)}")
    for n in f.unions:
        s2.append(f"{q(n)} requires {len(f.unions[n])} of these traits together")
    outs, ins, users = {}, {}, []
    for e in f.E:
        if f.nodes[e.d].band != 4:
            continue
        src = e.s[2:] if e.s.startswith("t:") else (e.sport or f.nodes[e.s].gi["anchor"])
        if e.d.startswith("y:"):
            tys = [t for t, c in f.nodes[e.d].lines if c == "ln"]
            users.append(f"{and_list(q(t) for t in tys)} use {q(src)} as their {q(e.label.split()[2])}")
        elif e.label.startswith("used") or e.label.startswith("extended"):
            ins.setdefault(f.nodes[e.d].lines[0][0], []).append(src)
        else:
            outs.setdefault(src, []).append(f.nodes[e.d].lines[0][0])
    bits = [f"{q(s_)} uses {and_list(q(t) for t in ts)}" for s_, ts in outs.items()]
    bits += [f"{q(u)} uses {and_list(q(t) for t in dict.fromkeys(ts))}" for u, ts in ins.items()]
    bits += users
    if len(bits) > 3:
        bits = ["it connects to " + and_list(q(t) for t in sorted(
            {f.nodes[k].lines[0][0] for k in f.order if f.nodes[k].band == 4 and not k.startswith("y:")}))]
    s2 += bits
    if not s2:
        s2.append("the traits are independent of each other")
    sent2 = "; ".join(s2)
    return sent1[0].upper() + sent1[1:] + ". " + sent2[0].upper() + sent2[1:] + "."


def cap_html(cap):
    return re.sub(r"`([^`]+)`", r"<code>\1</code>", E(cap))


def figure(ctx, gr):
    f = solve(build(ctx, gr))
    cap = caption(ctx, f)
    conds = ""
    if f.conds:
        conds = ('<details class="ifg-conds"><summary>Build conditions not shown in the tables below '
                 f'<span class="n">{len(f.conds)}</span></summary><ul>'
                 + "".join(f"<li>{c}</li>" for c in f.conds) + "</ul></details>")
    html_ = (f'<figure class="ifg" id="g-{E(f.gid)}"><div class="ifg-sc">{svg(f, cap.replace("`", ""))}</div>'
             f'<figcaption>{cap_html(cap)}</figcaption>{conds}</figure>')
    nchips = sum(len(f.nodes[k].chips) for k in f.order if f.nodes[k].kind == "frame")
    return html_, {"id": f.gid, "nodes": len(f.nodes), "chips": nchips, "edges": len(f.E), "W": round(f.W),
                   "H": round(f.H), "bad": f.bad, "fig": f}


def legend_html():
    """The one legend, at the top of the graphs: the two line styles and the four kinds of box."""
    def sw(body, w=52, h=24):
        mk = ('<defs><marker id="lg-ah{i}" viewBox="0 0 12 12" refX="10.5" refY="6" markerWidth="10" markerHeight="10" '
              'orient="auto" markerUnits="userSpaceOnUse"><path class="ah" d="M1 1.5 L11 6 L1 10.5 Z"/></marker></defs>')
        i = body.count("marker-end") and len(sw.ids)
        if "marker-end" in body:
            sw.ids.append(i)
            body = mk.format(i=i) + body.replace("url(#lg-ah)", f"url(#lg-ah{i})")
        return (f'<svg class="ifg-svg ifg-sw" viewBox="0 0 {w} {h}" width="{w}" height="{h}" aria-hidden="true" '
                f'xmlns="http://www.w3.org/2000/svg">{body}</svg>')
    sw.ids = []
    items = [
        (sw('<path class="eg" d="M4 12 L46 12" marker-end="url(#lg-ah)"/>'),
         "<b>Solid arrow</b>: within the component: <i>picks</i>, <i>implements</i>, <i>extends</i>, <i>is part of</i>, <i>uses as</i>."),
        (sw('<path class="eg ex" d="M4 12 L46 12" marker-end="url(#lg-ah)"/>'),
         "<b>Dashed arrow</b>: to or from another component: <i>uses as its X</i>, or <i>used as X by</i> when the other component names this one."),
        (sw('<g class="nd n-trait um"><rect x="3" y="3" width="46" height="18" rx="5"/></g>'),
         "<b>Highlighted box</b>: the component's main trait."),
        (sw('<g class="nd n-ext ex"><rect x="3" y="3" width="46" height="18" rx="5"/></g>'),
         "<b>Dashed box</b>: a trait drawn in another figure; its second line names its component, or the figure of this component that draws it."),
        (sw('<g class="nd n-group"><rect class="bk" x="7" y="6" width="42" height="16" rx="5"/>'
            '<rect x="3" y="2" width="42" height="16" rx="5"/></g>'),
         "<b>Stacked box</b>: several traits with the same relation, listed in one box; its first line says how they relate."),
        (sw('<g class="nd n-frame"><rect x="2" y="2" width="48" height="20" rx="6"/></g>'
            '<g class="nd n-frame"><g class="chip"><rect x="6" y="6" width="18" height="12" rx="3"/>'
            '<rect x="28" y="6" width="18" height="12" rx="3"/></g></g>'),
         "<b>Chips in a frame</b>: the types that implement the traits the frame points to; a chip's tag says when it is picked or built (no tag: always built)."),
    ]
    lis = "".join(f'<li>{s}<span>{t}</span></li>' for s, t in items)
    return ('<section class="ifg-legend" aria-label="How to read the component graphs"><h2>Reading the component graphs</h2>'
            '<p>Each component opens with a graph drawn from the code. It reads top to bottom in up to four bands: '
            '<b>How it\'s chosen</b> (the cargo feature or run-time chooser, then the <code>Selected*</code> alias), '
            '<b>Implementations</b>, <b>The interface</b>, and what it <b>Connects to</b>. '
            'Arrows point down or sideways. Exact build conditions are in the trait tables, or in a figure\'s '
            '<i>Build conditions</i> list when a table does not show them.</p>'
            f'<ul>{lis}</ul></section>')


CSS = r'''
.ifg { margin: 0; background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 12px 14px; display: flex; flex-direction: column; gap: 8px; min-width: 0; }
.ifg-sc { overflow-x: auto; }
.ifg-svg { display: block; max-width: 100%; height: auto; margin: 0 auto; color: var(--fg); font-family: var(--mono); }
@media (max-width: 700px) { .ifg-sc .ifg-svg { max-width: none; width: var(--w); } }
.ifg-svg a { color: inherit; }
.ifg-svg text { fill: currentColor; }
.ifg-svg .mu, .ifg-svg tspan.mu { fill: var(--muted); font-weight: 400; }
.ifg-svg .nm { font-weight: 600; }
.ifg-svg .bt { font-family: var(--sans); font-weight: 600; fill: var(--muted); letter-spacing: .02em; }
.ifg-svg .band-rule { stroke: var(--line); stroke-width: 1; }
.ifg-svg .nd rect { fill: var(--panel); stroke: var(--muted); stroke-width: 1.1; }
.ifg-svg .nd.um rect { stroke: var(--accent); stroke-width: 2.4; fill: var(--accent-soft); }
.ifg-svg .nd.um .nm { fill: var(--accent); }
.ifg-svg .n-group rect { stroke: var(--fg); }
.ifg-svg .n-group rect.bk { fill: var(--code-bg); }
.ifg-svg .n-group .ln { font-weight: 600; }
.ifg-svg .n-frame > rect { fill: var(--code-bg); stroke: var(--line); }
.ifg-svg .n-frame .chip rect { fill: var(--panel); stroke: var(--muted); stroke-width: .9; }
.ifg-svg .n-frame .chip .ln { font-weight: 600; }
.ifg-svg .n-alias rect { fill: var(--req-soft); stroke: var(--req); }
.ifg-svg .n-alias .nm { fill: var(--req); }
.ifg-svg .n-ext rect { stroke-dasharray: 5 3; fill: var(--bg); }
.ifg-svg a:hover rect, .ifg-svg a:focus rect { stroke: var(--accent); }
.ifg-svg a:hover text, .ifg-svg a:focus text { text-decoration: underline; }
.ifg-svg .eg { fill: none; stroke: var(--fg); stroke-width: 1.3; opacity: .75; }
.ifg-svg .eg.ex { stroke-dasharray: 6 4; }
.ifg-svg .ah { fill: var(--fg); opacity: .85; }
.ifg-svg .lb rect { fill: var(--panel); stroke: none; }
.ifg-svg .lb text { fill: var(--fg); }
.ifg figcaption { font-size: 14.5px; color: var(--fg); max-width: 92ch; }
.ifg-conds { font-size: 13px; color: var(--muted); }
.ifg-conds summary { cursor: pointer; }
.ifg-conds .n { font-family: var(--mono); font-size: 12px; }
.ifg-conds ul { margin: 6px 0 0; padding-left: 20px; display: flex; flex-direction: column; gap: 2px; }
.ifg-conds code { font-size: 12px; overflow-wrap: anywhere; }
.ifg-legend { background: var(--panel); border: 1px solid var(--line); border-radius: 8px; padding: 14px 18px; display: flex; flex-direction: column; gap: 8px; }
.ifg-legend h2 { font-size: 21px; }
.ifg-legend p { font-size: 15px; margin: 0; }
.ifg-legend ul { list-style: none; margin: 0; padding: 0; display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 330px), 1fr)); gap: 8px 22px; }
.ifg-legend li { display: flex; gap: 10px; align-items: flex-start; font-size: 14px; }
.ifg-legend .ifg-sw { flex: none; margin: 1px 0 0; max-width: none; }
'''
