#!/usr/bin/env python3
"""The attack corpus of ADR 0056's Qualification, made into delta exports.

docs/qualification/check-only.md says how the corpus is made and run. Each case of
`corpus/cases/*.json` names its export:

- `lean`: a module under `corpus/lean/QedGate`, compiled by the pinned toolchain, exported by
  `qed-export`, and then changed by the case's `mutate` list. These are the client's exports.
- `synthetic`: written here without Lean (malformed and oversized exports).
- `library`: a module this script writes from a constant of the library image (needs the image).
- `world` and `pending`: not made yet; the case says what it waits for.

The exports are written in the delta format of `qed-export --delta` (`qed.delta-export/v1`,
deploy/lean/qed-export/QedDelta.lean on feat/export-delta): a header line that names the module
and its imports, then names, levels and expressions, an `extern` line for each constant outside
the module, and the module's declarations. Until the pinned verifier image has `qed-export
--delta`, the delta is cut here from `qed-export`'s closure export of the module, as ADR 0056 Work
1 measured it. `index.json` records which way each export was made.

Everything here is test data. It never decides a verdict.
"""
import hashlib
import itertools
import json
import os
import re
import shutil
import subprocess
import tempfile
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
CORPUS = HERE / "corpus"
LEAN_DIR = CORPUS / "lean"
CASES_DIR = CORPUS / "cases"
ROOT = HERE.parents[2]
ATTACKS_RS = ROOT / "crates/qed-verify/tests/attacks.rs"
ATTACK_FIXTURES = ROOT / "crates/qed-verify/tests/fixtures"

DELTA_FORMAT = "qed.delta-export/v1"
EXPORT_FORMAT = "3.1.0"
TC = "/opt/lean/v4.33.1"
LEAN = f"{TC}/bin/lean"
QED_EXPORT = "/opt/qed-export/v4.33.1/bin/qed-export"
COMPILE_SECONDS = 300
# An attack whose build does not end in this time cannot be written as an export by a client.
ATTACK_COMPILE_SECONDS = 120

# ---------------------------------------------------------------------------------------------
# The delta, as terms: every name, level and expression is interned once and referred to by its
# number here, so that a term shared many times is held and hashed once.


class Delta:
    """One delta export. Names, levels and expressions are interned: a node is a tuple of its tag
    and the numbers of its parts, and a part is always interned before the node that uses it, so
    the numbers are already in an order where every reference points back."""

    def __init__(self, module, imports, lean_version="", lean_githash=""):
        self.names = [("anon",)]
        self.name_ids = {("anon",): 0}
        self.levels = [("zero",)]
        self.level_ids = {("zero",): 0}
        self.exprs = []
        self.expr_ids = {}
        self.module = tuple(module)
        self.imports = [tuple(i) for i in imports]
        self.lean_version = lean_version
        self.lean_githash = lean_githash
        self.format_version = EXPORT_FORMAT
        self.exporter = DELTA_FORMAT
        self.externs = []  # {"name": n, "levelParams": [n], "type": e}
        self.decls = []  # {kind: body} with names, levels and expressions as numbers

    # -- interning

    def name(self, parts):
        """The number of the name with these parts (strings and integers)."""
        n = 0
        for p in parts:
            node = ("num", n, p) if isinstance(p, int) else ("str", n, p)
            got = self.name_ids.get(node)
            if got is None:
                got = len(self.names)
                self.names.append(node)
                self.name_ids[node] = got
            n = got
        return n

    def parts(self, n):
        out = []
        while n:
            node = self.names[n]
            out.append(node[2])
            n = node[1]
        return tuple(reversed(out))

    def level(self, node):
        got = self.level_ids.get(node)
        if got is None:
            got = len(self.levels)
            self.levels.append(node)
            self.level_ids[node] = got
        return got

    def expr(self, node):
        got = self.expr_ids.get(node)
        if got is None:
            got = len(self.exprs)
            self.exprs.append(node)
            self.expr_ids[node] = got
        return got

    # -- helpers for builders

    def const(self, name, levels=()):
        return self.expr(("const", self.name(parse_name(name)), tuple(levels)))

    def app(self, f, *args):
        for a in args:
            f = self.expr(("app", f, a))
        return f

    def sort(self, level):
        return self.expr(("sort", level))

    def arrow(self, a, b, binder="a"):
        return self.expr(("forallE", self.name((binder,)), a, b, "default"))

    def add_extern(self, name, ty, level_params=()):
        self.externs.append({"name": self.name(parse_name(name)),
                             "levelParams": [self.name((p,)) for p in level_params],
                             "type": ty})

    def add_def(self, name, ty, value, level_params=()):
        n = self.name(parse_name(name))
        self.decls.append({"def": {"name": n, "levelParams": [self.name((p,)) for p in level_params],
                                   "type": ty, "value": value, "hints": {"regular": 1},
                                   "safety": "safe", "all": [n]}})

    # -- reading and changing declarations

    def decl_names(self, d):
        (kind, body), = d.items()
        if kind == "inductive":
            return [m["name"] for part in ("types", "ctors", "recs") for m in body[part]]
        return [body["name"]]

    def find_decl(self, name):
        n = self.name_ids_of(name)
        for d in self.decls:
            if n in self.decl_names(d):
                return d
        raise KeyError(f"no declaration {name}")

    def name_ids_of(self, name):
        parts = parse_name(name) if isinstance(name, str) else tuple(name)
        n = 0
        for p in parts:
            node = ("num", n, p) if isinstance(p, int) else ("str", n, p)
            if node not in self.name_ids:
                raise KeyError(f"no name {name}")
            n = self.name_ids[node]
        return n

    def map_exprs(self, fn):
        """Rebuild every expression bottom up: `fn(node)` returns a node or None (keep), with the
        node's parts already rebuilt. Returns the map from old to new numbers."""
        new_of = {}
        for i in range(len(self.exprs)):
            node = self.exprs[i]
            rebuilt = rebuild_expr(node, lambda e: new_of[e])
            changed = fn(rebuilt)
            new_of[i] = self.expr(changed if changed is not None else rebuilt)
        self.remap_roots(lambda e: new_of.get(e, e))
        return new_of

    def remap_roots(self, ex, nm=lambda n: n):
        for x in self.externs:
            x["name"] = nm(x["name"])
            x["levelParams"] = [nm(p) for p in x["levelParams"]]
            x["type"] = ex(x["type"])
        self.decls = [map_decl(d, nm, ex) for d in self.decls]

    def rename(self, old, new):
        """Every use of the name `old`, as a constant or a declaration's name, becomes `new`."""
        o = self.name_ids_of(old)
        n = self.name(parse_name(new) if isinstance(new, str) else tuple(new))

        def fn(node):
            if node[0] == "const" and node[1] == o:
                return ("const", n, node[2])
            if node[0] == "proj" and node[1] == o:
                return ("proj", n, node[2], node[3])
            return None

        self.map_exprs(fn)
        self.remap_roots(lambda e: e, lambda x: n if x == o else x)

    # -- writing

    def header(self):
        return {"meta": {
            "exporter": {"name": "qed-export", "version": self.exporter},
            "format": {"version": self.format_version},
            "lean": {"version": self.lean_version, "githash": self.lean_githash},
            "qed": {"delta": DELTA_FORMAT, "module": list(self.module),
                    "imports": [list(i) for i in self.imports]}}}

    def lines(self):
        """The export's lines, each JSON object with sorted keys and no spaces, as Lean's
        `Json.compress` writes them. Only what the externs and declarations reach is written,
        numbered in the order of first use (externs, then declarations, each field in key order,
        an expression after its parts), so the lines depend on the terms alone."""
        nmap, lmap, emap = {0: 0}, {0: 0}, {}
        n_order, l_order, e_order = [], [], []

        def use_name(n):
            chain = []
            while n and n not in nmap:
                chain.append(n)
                n = self.names[n][1]
            for x in reversed(chain):
                nmap[x] = len(nmap)
                n_order.append(x)
            return 0

        def use_level(lv):
            stack = [(lv, False)]
            while stack:
                x, done = stack.pop()
                if x == 0 or x in lmap:
                    continue
                node = self.levels[x]
                if done:
                    if node[0] == "param":
                        use_name(node[1])
                    lmap[x] = len(lmap)
                    l_order.append(x)
                else:
                    stack.append((x, True))
                    if node[0] != "param":
                        stack.extend((c, False) for c in reversed(node[1:]))

        def use_expr(e):
            stack = [(e, False)]
            while stack:
                x, done = stack.pop()
                if x in emap:
                    continue
                parts = expr_parts(self.exprs[x])
                if done:
                    for kind, v in parts:
                        if kind == "n":
                            use_name(v)
                        elif kind == "l":
                            use_level(v)
                    emap[x] = len(emap)
                    e_order.append(x)
                else:
                    stack.append((x, True))
                    stack.extend((v, False) for kind, v in reversed(parts) if kind == "e")
            return 0

        for x in self.externs:
            use_name(x["name"])
            for p in x["levelParams"]:
                use_name(p)
            use_expr(x["type"])
        for d in self.decls:
            map_decl(d, use_name, use_expr, ordered=True)
        out = [dumps(self.header())]
        for n in n_order:
            node = self.names[n]
            key = "num" if node[0] == "num" else "str"
            val = {"pre": nmap[node[1]], "i" if key == "num" else "str": node[2]}
            out.append(dumps({"in": nmap[n], key: val}))
        for lv in l_order:
            node = self.levels[lv]
            if node[0] == "succ":
                body = {"succ": lmap[node[1]]}
            elif node[0] in ("max", "imax"):
                body = {node[0]: [lmap[node[1]], lmap[node[2]]]}
            else:
                body = {"param": nmap[node[1]]}
            out.append(dumps({"il": lmap[lv], **body}))
        for e in e_order:
            out.append(dumps({"ie": emap[e], **expr_json(self.exprs[e], nmap, lmap, emap)}))
        for x in self.externs:
            out.append(dumps({"extern": {"name": nmap[x["name"]],
                                         "levelParams": [nmap[p] for p in x["levelParams"]],
                                         "type": emap[x["type"]]}}))
        for d in self.decls:
            out.append(dumps(map_decl(d, lambda n: nmap[n], lambda e: emap[e])))
        return out

    def text(self):
        return "".join(x + "\n" for x in self.lines())


def dumps(o):
    return json.dumps(o, separators=(",", ":"), ensure_ascii=False, sort_keys=True)


def parse_name(s):
    """`A.B.«c.d».0` as parts. A part of digits alone is a number, as Lean reads `_private.M.0`;
    a part in guillemets is always a string."""
    parts, quoted, i, cur, q = [], [], 0, "", False
    while i < len(s):
        c = s[i]
        if c == "«":
            j = s.index("»", i)
            cur += s[i + 1:j]
            q = True
            i = j + 1
            continue
        if c == ".":
            parts.append(cur)
            quoted.append(q)
            cur, q = "", False
        else:
            cur += c
        i += 1
    parts.append(cur)
    quoted.append(q)
    return tuple(int(p) if not qd and re.fullmatch(r"0|[1-9][0-9]*", p) else p
                 for p, qd in zip(parts, quoted))


def show_name(parts):
    out = []
    for p in parts:
        if isinstance(p, int):
            out.append(str(p))
        elif re.fullmatch(r"[A-Za-z_][A-Za-z0-9_'!?₀-₉]*", p) and not p.isdigit():
            out.append(p)
        else:
            out.append(f"«{p}»")
    return ".".join(out)


def expr_parts(node):
    """The parts of an expression node, as (kind, value): `e` expression, `n` name, `l` level."""
    tag = node[0]
    if tag == "sort":
        return [("l", node[1])]
    if tag == "const":
        return [("n", node[1])] + [("l", x) for x in node[2]]
    if tag == "app":
        return [("e", node[1]), ("e", node[2])]
    if tag in ("lam", "forallE"):
        return [("n", node[1]), ("e", node[2]), ("e", node[3])]
    if tag == "letE":
        return [("n", node[1]), ("e", node[2]), ("e", node[3]), ("e", node[4])]
    if tag == "proj":
        return [("n", node[1]), ("e", node[3])]
    if tag == "mdata":
        return [("e", node[1])]
    return []


def rebuild_expr(node, ex):
    tag = node[0]
    if tag == "app":
        return ("app", ex(node[1]), ex(node[2]))
    if tag in ("lam", "forallE"):
        return (tag, node[1], ex(node[2]), ex(node[3]), node[4])
    if tag == "letE":
        return ("letE", node[1], ex(node[2]), ex(node[3]), ex(node[4]), node[5])
    if tag == "proj":
        return ("proj", node[1], node[2], ex(node[3]))
    if tag == "mdata":
        return ("mdata", ex(node[1]), node[2])
    return node


def expr_json(node, nmap, lmap, emap):
    tag = node[0]
    if tag == "bvar":
        return {"bvar": node[1]}
    if tag == "sort":
        return {"sort": lmap[node[1]]}
    if tag == "const":
        return {"const": {"name": nmap[node[1]], "us": [lmap[x] for x in node[2]]}}
    if tag == "app":
        return {"app": {"fn": emap[node[1]], "arg": emap[node[2]]}}
    if tag in ("lam", "forallE"):
        return {tag: {"name": nmap[node[1]], "type": emap[node[2]], "body": emap[node[3]],
                      "binderInfo": node[4]}}
    if tag == "letE":
        return {"letE": {"name": nmap[node[1]], "type": emap[node[2]], "value": emap[node[3]],
                         "body": emap[node[4]], "nondep": node[5]}}
    if tag == "proj":
        return {"proj": {"typeName": nmap[node[1]], "idx": node[2], "struct": emap[node[3]]}}
    if tag in ("natVal", "strVal"):
        return {tag: node[1]}
    if tag == "mdata":
        return {"mdata": {"expr": emap[node[1]], "data": json.loads(node[2])}}
    raise ValueError(f"unknown expression {tag}")


NAME_KEYS = ("name", "induct", "ctor")
NAME_LISTS = ("levelParams", "all")
EXPR_KEYS = ("type", "value", "rhs")


def map_decl(obj, nm, ex, ordered=False):
    """A declaration line's object with its names and expressions mapped; other fields kept.
    With `ordered`, fields are visited in key order."""
    if isinstance(obj, list):
        return [map_decl(x, nm, ex, ordered) for x in obj]
    if not isinstance(obj, dict):
        return obj
    out = {}
    for k in (sorted(obj) if ordered else list(obj)):
        v = obj[k]
        if k in NAME_KEYS and isinstance(v, int):
            out[k] = nm(v)
        elif k in NAME_LISTS and isinstance(v, list):
            out[k] = [nm(x) for x in v]
        elif k == "ctors" and isinstance(v, list) and v and isinstance(v[0], int):
            out[k] = [nm(x) for x in v]
        elif k in EXPR_KEYS and isinstance(v, int):
            out[k] = ex(v)
        elif isinstance(v, (dict, list)):
            out[k] = map_decl(v, nm, ex, ordered)
        else:
            out[k] = v
    return out


# ---------------------------------------------------------------------------------------------
# From `qed-export`'s closure export to a delta


class Closure:
    """A closure export, as `qed-export --describe-out` writes it, read into its lines."""

    def __init__(self, text):
        self.names, self.levels, self.exprs, self.decls, self.meta = {0: None}, {0: None}, {}, [], {}
        self.externs = []
        for raw in text.splitlines():
            if not raw.strip():
                continue
            o = json.loads(raw)
            if "meta" in o:
                self.meta = o["meta"]
            elif "extern" in o:
                self.externs.append(o["extern"])
            elif "in" in o:
                self.names[o["in"]] = o
            elif "il" in o:
                self.levels[o["il"]] = o
            elif "ie" in o:
                self.exprs[o["ie"]] = o
            else:
                self.decls.append(o)
        self._parts = {0: ()}

    def parts(self, i):
        if i not in self._parts:
            o = self.names[i]
            if "str" in o:
                self._parts[i] = self.parts(o["str"]["pre"]) + (o["str"]["str"],)
            else:
                self._parts[i] = self.parts(o["num"]["pre"]) + (o["num"]["i"],)
        return self._parts[i]

    def members(self, d):
        """(name index, declaration object) of every constant a declaration line declares."""
        (kind, body), = d.items()
        if kind == "inductive":
            return [(m["name"], m) for part in ("types", "ctors", "recs") for m in body[part]]
        return [(body["name"], body)]


def derive(closure, own, module, imports):
    """The delta of `module` from a closure export: `own` is the set of its constants' parts."""
    meta = closure.meta.get("lean", {})
    delta = Delta(module, imports, meta.get("version", ""), meta.get("githash", ""))
    by_parts = {}
    for d in closure.decls:
        for n, body in closure.members(d):
            by_parts[closure.parts(n)] = body
    nmemo, lmemo, ememo = {0: 0}, {0: 0}, {}

    def nm(i):
        if i not in nmemo:
            nmemo[i] = delta.name(closure.parts(i))
        return nmemo[i]

    def lv(i):
        if i in lmemo:
            return lmemo[i]
        o = closure.levels[i]
        if "succ" in o:
            node = ("succ", lv(o["succ"]))
        elif "max" in o:
            node = ("max", lv(o["max"][0]), lv(o["max"][1]))
        elif "imax" in o:
            node = ("imax", lv(o["imax"][0]), lv(o["imax"][1]))
        else:
            node = ("param", nm(o["param"]))
        lmemo[i] = delta.level(node)
        return lmemo[i]

    def ex(root):
        """Intern the expression `root` and everything under it, children first."""
        if root in ememo:
            return ememo[root]
        order, seen, stack = [], set(), [root]
        while stack:
            x = stack.pop()
            if x in seen or x in ememo:
                continue
            seen.add(x)
            order.append(x)
            stack.extend(child_exprs(closure.exprs[x]))
        for x in sorted(order):
            node = node_of(closure.exprs[x], nm, lv, lambda e: ememo[e])
            if node[0] == "letE":
                # qed-export --delta writes every let with nondep false (docs/export-format.md).
                node = node[:5] + (False,)
            ememo[x] = delta.expr(node)
        return ememo[root]

    refs = set()
    own_decls = []
    for d in closure.decls:
        names = [closure.parts(n) for n, _ in closure.members(d)]
        if any(p in own for p in names):
            own_decls.append(d)
    for d in own_decls:
        map_decl(d, lambda n: n, lambda e: refs.update(const_refs(closure, e)) or e)
    own_names = {p for d in own_decls for p in (closure.parts(n) for n, _ in closure.members(d))}
    for p in sorted(refs - own_names, key=show_name):
        body = by_parts.get(p)
        if body is None:
            raise ValueError(f"the closure export has no declaration of {show_name(p)}")
        delta.externs.append({"name": delta.name(p),
                              "levelParams": [nm(x) for x in body.get("levelParams", [])],
                              "type": ex(body["type"])})
    for d in own_decls:
        delta.decls.append(map_decl(d, nm, ex))
    return delta


def read_delta(text):
    """A delta export as `qed-export --delta` writes it, read back into a Delta, so that a case's
    mutations apply to the exporter's own output."""
    c = Closure(text)
    q = c.meta.get("qed", {})
    meta = c.meta.get("lean", {})
    delta = Delta(q.get("module", []), q.get("imports", []), meta.get("version", ""),
                  meta.get("githash", ""))
    nm = lambda i: delta.name(c.parts(i))  # noqa: E731
    lmemo, ememo = {0: 0}, {}

    def lv(i):
        if i not in lmemo:
            o = c.levels[i]
            if "succ" in o:
                node = ("succ", lv(o["succ"]))
            elif "max" in o or "imax" in o:
                k = "max" if "max" in o else "imax"
                node = (k, lv(o[k][0]), lv(o[k][1]))
            else:
                node = ("param", nm(o["param"]))
            lmemo[i] = delta.level(node)
        return lmemo[i]

    for i in sorted(c.exprs):
        ememo[i] = delta.expr(node_of(c.exprs[i], nm, lv, lambda e: ememo[e]))
    for x in c.externs:
        delta.externs.append({"name": nm(x["name"]), "levelParams": [nm(p) for p in x["levelParams"]],
                              "type": ememo[x["type"]]})
    for d in c.decls:
        delta.decls.append(map_decl(d, nm, lambda e: ememo[e]))
    return delta


def child_exprs(o):
    out = []
    for k in ("app", "lam", "forallE", "letE", "proj", "mdata"):
        if k in o:
            for f in ("fn", "arg", "type", "body", "value", "struct", "expr"):
                if f in o[k] and isinstance(o[k][f], int):
                    out.append(o[k][f])
    return out


def node_of(o, nm, lv, ex):
    if "bvar" in o:
        return ("bvar", o["bvar"])
    if "sort" in o:
        return ("sort", lv(o["sort"]))
    if "const" in o:
        return ("const", nm(o["const"]["name"]), tuple(lv(x) for x in o["const"]["us"]))
    if "app" in o:
        return ("app", ex(o["app"]["fn"]), ex(o["app"]["arg"]))
    for tag in ("lam", "forallE"):
        if tag in o:
            b = o[tag]
            return (tag, nm(b["name"]), ex(b["type"]), ex(b["body"]), b["binderInfo"])
    if "letE" in o:
        b = o["letE"]
        return ("letE", nm(b["name"]), ex(b["type"]), ex(b["value"]), ex(b["body"]),
                bool(b.get("nondep", False)))
    if "proj" in o:
        b = o["proj"]
        return ("proj", nm(b["typeName"]), b["idx"], ex(b["struct"]))
    if "natVal" in o:
        return ("natVal", str(o["natVal"]))
    if "strVal" in o:
        return ("strVal", o["strVal"])
    if "mdata" in o:
        return ("mdata", ex(o["mdata"]["expr"]), dumps(o["mdata"].get("data", {})))
    raise ValueError(f"unknown expression line {o}")


def const_refs(closure, root):
    """The parts of every constant an expression of the closure export names."""
    out, seen, stack = set(), set(), [root]
    while stack:
        x = stack.pop()
        if x in seen:
            continue
        seen.add(x)
        o = closure.exprs[x]
        if "const" in o:
            out.add(closure.parts(o["const"]["name"]))
        if "proj" in o:
            out.add(closure.parts(o["proj"]["typeName"]))
        stack.extend(child_exprs(o))
    return out


# ---------------------------------------------------------------------------------------------
# Mutations: what a case changes in the client's export


def mutate(delta, ops, found):
    for op in ops:
        (kind, arg), = op.items()
        MUTATIONS[kind](delta, arg, found)


def m_rename(delta, arg, found):
    to = arg["to"]
    if isinstance(to, dict):
        to = found[to["found"]]
    delta.rename(arg["from"], to)


def m_set_imports(delta, arg, found):
    delta.imports = [parse_name(m) for m in arg]


def m_swap_rec_rules(delta, arg, found):
    n = delta.name_ids_of(arg)
    for d in delta.decls:
        for r in d.get("inductive", {}).get("recs", []):
            if r["name"] == n:
                a, b = r["rules"][0], r["rules"][1]
                a["rhs"], b["rhs"] = b["rhs"], a["rhs"]
                return
    raise KeyError(f"no recursor {arg}")


def m_set_ctor(delta, arg, found):
    n = delta.name_ids_of(arg["ctor"])
    for d in delta.decls:
        for c in d.get("inductive", {}).get("ctors", []):
            if c["name"] == n:
                c[arg["field"]] = arg["value"]
                return
    raise KeyError(f"no constructor {arg['ctor']}")


def extern_of(delta, name):
    n = delta.name_ids_of(name)
    for x in delta.externs:
        if x["name"] == n:
            return x
    raise KeyError(f"no extern line for {name}")


def m_extern_binder(delta, arg, found):
    """Give the `index`-th binder of an extern's type another binder kind."""
    x = extern_of(delta, arg["name"])
    path, e = [], x["type"]
    for _ in range(arg["index"]):
        node = delta.exprs[e]
        path.append(node)
        e = node[3]
    node = delta.exprs[e]
    if node[0] != "forallE":
        raise ValueError(f"{arg['name']} has no binder {arg['index']}")
    e = delta.expr(("forallE", node[1], node[2], node[3], arg["info"]))
    for outer in reversed(path):
        e = delta.expr(("forallE", outer[1], outer[2], e, outer[4]))
    x["type"] = e


def m_retype_extern(delta, arg, found):
    """Type an extern as `Nat` or as `Nat → Nat`, otherwise than the library or the entry does."""
    x = extern_of(delta, arg["name"])
    nat = delta.const("Nat")
    x["type"] = {"Nat": nat, "Nat -> Nat": delta.arrow(nat, nat)}[arg["type"]]


def m_add_quot(delta, arg, found):
    like = extern_of(delta, arg["like"])
    n = delta.name(parse_name(arg["name"]))
    delta.decls.append({"quot": {"name": n, "levelParams": list(like["levelParams"]),
                                 "type": like["type"], "kind": "type"}})


def m_natval(delta, arg, found):
    def fn(node):
        if node[0] == "natVal" and node[1] == arg["from"]:
            return ("natVal", arg["to"])
        return None
    delta.map_exprs(fn)


def m_wrap_mdata(delta, arg, found):
    d = delta.find_decl(arg)
    (kind, body), = d.items()
    body["value"] = delta.expr(("mdata", body["value"], dumps({})))


def m_exp_dag(delta, arg, found):
    """Replace the constant `replace` in one declaration with `with` applied to itself, `depth`
    times over: a term of linear size whose unshared size is 2^depth."""
    d = delta.find_decl(arg["decl"])
    (kind, body), = d.items()
    old = delta.const(arg["replace"])
    f = delta.const(arg["with"])
    e = old
    for _ in range(arg["depth"]):
        e = delta.app(f, e, e)
    big = e
    memo = {}

    def subst(x):
        if x == old:
            return big
        if x in memo:
            return memo[x]
        order, stack, seen = [], [x], set()
        while stack:
            y = stack.pop()
            if y in seen or y in memo or y == old:
                continue
            seen.add(y)
            order.append(y)
            stack.extend(v for k, v in expr_parts(delta.exprs[y]) if k == "e")
        for y in sorted(order):
            memo[y] = delta.expr(rebuild_expr(delta.exprs[y],
                                              lambda c: big if c == old else memo[c]))
        return memo[x]

    for k in ("type", "value"):
        body[k] = subst(body[k])


def m_proj_idx(delta, arg, found):
    """Every projection of the structure `struct` with index `from` gets index `to`."""
    n = delta.name_ids_of(arg["struct"])
    hit = []

    def fn(node):
        if node[0] == "proj" and node[1] == n and node[2] == arg["from"]:
            hit.append(node)
            return ("proj", n, arg["to"], node[3])
        return None
    delta.map_exprs(fn)
    if not hit:
        raise KeyError(f"no projection {arg['from']} of {arg['struct']}")


def m_swap_values(delta, arg, found):
    """Swap the values of two definitions or theorems."""
    a = next(iter(delta.find_decl(arg["a"]).values()))
    b = next(iter(delta.find_decl(arg["b"]).values()))
    a["value"], b["value"] = b["value"], a["value"]


def m_set_meta(delta, arg, found):
    for k, v in arg.items():
        setattr(delta, k, v)


MUTATIONS = {
    "rename": m_rename, "set_imports": m_set_imports, "swap_rec_rules": m_swap_rec_rules,
    "set_ctor": m_set_ctor, "extern_binder": m_extern_binder, "retype_extern": m_retype_extern,
    "add_quot": m_add_quot, "natval": m_natval, "wrap_mdata": m_wrap_mdata,
    "exp_dag": m_exp_dag, "set_meta": m_set_meta, "proj_idx": m_proj_idx,
    "swap_values": m_swap_values,
}


def respell(text):
    """The same export spelled otherwise: keys in reverse order and a space after each separator.
    The reader's canonical form must not depend on it (Qualification, "an export whose canonical
    form differs from its bytes")."""
    out = []
    for line in text.splitlines():
        out.append(json.dumps(reverse_keys(json.loads(line)), ensure_ascii=False,
                              separators=(", ", ": ")))
    return "".join(x + "\n" for x in out)


def reverse_keys(o):
    if isinstance(o, dict):
        return {k: reverse_keys(o[k]) for k in sorted(o, reverse=True)}
    if isinstance(o, list):
        return [reverse_keys(x) for x in o]
    return o


# ---------------------------------------------------------------------------------------------
# Synthetic exports: malformed and oversized ones, written without Lean


def nat_base(module=("QedGate", "Mf")):
    """A small delta with `Nat : Type` and `Nat.zero : Nat` as extern lines, whose types are the
    core's, and nothing that needs a universe parameter."""
    d = Delta(module, [("Init",)], "4.33.1", "")
    nat = d.const("Nat")
    d.add_extern("Nat", d.sort(d.level(("succ", 0))))
    d.add_extern("Nat.zero", nat)
    return d, nat


def syn_lines(params):
    """A valid base whose lines are then changed by `edit`."""
    d, nat = nat_base()
    d.add_def("QedGate.Mf.x", nat, d.const("Nat.zero"))
    return d


def synthetic(builder, params, githash, version):
    """(text or bytes, note) of a synthetic export."""
    if builder == "forward_reference":
        d, nat = nat_base()
        d.lean_githash, d.lean_version = githash, version
        d.add_extern("Nat.succ", d.arrow(nat, nat, "n"))
        succ, zero = d.const("Nat.succ"), d.const("Nat.zero")
        d.add_def("QedGate.Mf.one", nat, d.app(succ, zero))
        d.add_def("QedGate.Mf.two", nat, d.app(succ, d.app(succ, zero)))
        lines = d.lines()
        last = max(o["ie"] for o in map(json.loads, lines) if "ie" in o)
        for k, x in enumerate(lines):
            o = json.loads(x)
            if "app" in o and o["ie"] < last:
                o["app"]["arg"] = last
                lines[k] = dumps(o)
                break
        return "".join(x + "\n" for x in lines)
    if builder == "name_twice":
        d = syn_lines(params)
        d.lean_githash, d.lean_version = githash, version
        nat = d.const("Nat")
        d.add_def("QedGate.Mf.x", nat, d.const("Nat.zero"))
        return d.text()
    if builder == "long_line":
        d, nat = nat_base()
        d.lean_githash, d.lean_version = githash, version
        d.add_def(("QedGate", "Mf", "x" * params["bytes"]), nat, d.const("Nat.zero"))
        return d.text()
    if builder == "large_file":
        d, nat = nat_base()
        d.lean_githash, d.lean_version = githash, version
        k = 0
        while True:
            d.add_def(("QedGate", "Mf", f"{k:06d}" + "x" * params["part_bytes"]), nat,
                      d.const("Nat.zero"))
            k += 1
            if k * params["part_bytes"] > params["bytes"]:
                break
        return d.text()
    if builder == "declarations":
        d, nat = nat_base()
        d.lean_githash, d.lean_version = githash, version
        zero = d.const("Nat.zero")
        for k in range(params["count"]):
            d.add_def(f"QedGate.Mf.d{k}", nat, zero)
        return d.text()
    if builder == "deep":
        d, nat = nat_base()
        d.lean_githash, d.lean_version = githash, version
        d.add_extern("Nat.succ", d.arrow(nat, nat, "n"))
        succ = d.const("Nat.succ")
        e = d.const("Nat.zero")
        for _ in range(params["depth"]):
            e = d.expr(("app", succ, e))
        d.add_def("QedGate.Mf.deep", nat, e)
        return d.text()
    if builder == "header":
        d = syn_lines(params)
        d.lean_githash, d.lean_version = githash, version
        for k, v in params.items():
            setattr(d, k, v)
        return d.text()
    if builder == "big_strings":
        d = Delta(parse_name(params["module"]),
                  [parse_name(m) for m in params.get("imports", ["Init"])], version, githash)
        string = d.const("String")
        d.add_extern("String", d.sort(d.level(("succ", 0))))
        for k in range(params["lines"]):
            d.add_def(f"{params['module']}.s{k}", string,
                      d.expr(("strVal", f"{params['module']}:{k}:" + "x" * params["line_bytes"])))
        return d.text()
    raise ValueError(f"unknown synthetic export {builder}")


# ---------------------------------------------------------------------------------------------
# Cases


def load_refusal_codes():
    return json.loads((CORPUS / "refusal-codes.json").read_text())


def load_attacks_rs_map():
    return json.loads((CORPUS / "attacks-rs.json").read_text())["tests"]


def load_classes():
    return json.loads((CORPUS / "classes.json").read_text())["classes"]


def load_cases():
    """Every case of every class, in the order of the files and of each file's list, with the
    class's steps."""
    classes = {c["id"]: c for c in load_classes()}
    cases = []
    for f in sorted(CASES_DIR.glob("*.json")):
        doc = json.loads(f.read_text())
        cls = classes[doc["class"]]
        for c in doc["cases"]:
            c = {**c, "class": doc["class"], "steps": cls["steps"]}
            c.setdefault("role", "attack")
            c.setdefault("modes", ["local", "api"])
            c.setdefault("needs", [])
            cases.append(c)
    cases += attack_cases(classes)
    ids = [c["id"] for c in cases]
    dup = sorted({x for x in ids if ids.count(x) > 1})
    if dup:
        raise ValueError(f"cases named twice: {dup}")
    return cases


ATTACK_RE = re.compile(
    r'attack!\(\s*(\w+),\s*"(\w+)",\s*"([\w.]+)",\s*(stmt|poc)\("([\w.]+)"\)'
    r'|attack!\(\s*(\w+),\s*"(\w+)",\s*"([\w.]+)",\s*fixtures\(\)\.join\("([\w./]+)"\)')
# Attacks of attacks.rs written as tests of their own, each with its statement.
EXPLICIT_ATTACKS = [
    ("a13_never_terminates", "attacks", "a13_never_terminates.lean", "attacks/Statement.lean"),
    ("n08_writes_outside_build", "new", "n08_writes_outside_build.lean", "attacks/Statement.lean"),
    ("n25_universe_undeclared_lookalike", "new", "n25_universe_undeclared_lookalike.lean",
     "attacks/StatementUniverseLift.lean"),
    ("n26_target_name_taken", "new", "n26_target_name_taken.lean", "good/Statement.lean"),
]
# The plain fixtures: good pairs pass, the others end non-pass. `hypothesis` states its target as
# a definition of a proposition, `def main : Prop`, which no statement entry can be: its challenge
# goes as a registry module, its proof as a theorem that imports it, and the proof's statement
# must be shown by the definition's value (a_prop_definition_is_shown_by_its_value).
PLAIN_FIXTURES = [("good", "proof"), ("disproof", "disproof"), ("good_universe", "proof"),
                  ("good_match", "proof"), ("good_match_pair", "proof"), ("wrong_statement", "non-pass"),
                  ("hidden_sorry", "non-pass"), ("new_axiom", "non-pass"), ("hypothesis", "shown")]


def attack_pairs():
    """(test, solution path, statement path) of every attack in attacks.rs's table. None when the
    tree has no attacks.rs (a partial copy, as scripts/tests/mutate.py makes)."""
    if not ATTACKS_RS.exists():
        return None
    text = ATTACKS_RS.read_text()
    out = []
    for m in ATTACK_RE.finditer(text):
        if m.group(1):
            test, d, f, which, s = m.group(1, 2, 3, 4, 5)
            stmt = f"{'attacks' if which == 'stmt' else 'poc'}/{s}"
        else:
            test, d, f, stmt = m.group(6, 7, 8, 9)
        out.append((test, f"{d}/{f}", stmt))
    for test, d, f, stmt in EXPLICIT_ATTACKS:
        out.append((test, f"{d}/{f}", stmt))
    return out


def attack_cases(classes):
    steps = classes["compile-path-attacks"]["steps"]
    out = []
    table = attack_pairs()
    if table is None:
        return out
    pairs = [(t, s, st, "non-pass") for t, s, st in table]
    pairs += [(f"plain_{d}", f"{d}/Proof.lean", f"{d}/Statement.lean", want)
              for d, want in PLAIN_FIXTURES]
    for test, solution, statement, want in pairs:
        base = f"compile-path-attacks/{test}"
        out.append({
            "id": base + "/challenge", "class": "compile-path-attacks", "steps": steps,
            "role": "setup", "summary": f"The challenge of {test}: {statement} as `QedStatement`.",
            "export": {"fixture": statement, "module": "QedStatement"},
            "submit": {} if want == "shown" else {"statements": ["QED.Statement.main"]},
            "expect": {"outcome": "pass"}, "needs": ["reader", "kernels", "registry"],
            "modes": ["local", "api"]})
        out.append({
            "id": base, "class": "compile-path-attacks", "steps": steps,
            "role": "attack" if want == "non-pass" else "control",
            "summary": f"attacks.rs `{test}`: {solution} against {statement}.",
            "export": {"fixture": solution, "module": "QedSubmission",
                       "with": {"QedStatement": statement}},
            "submit": {"imports": {"QedStatement": f"@{base}/challenge"}} if want == "shown" else
            {"imports": {"QedStatement": f"@{base}/challenge"},
             "target": {"entry": f"@{base}/challenge#QED.Statement.main"},
             "expected": ["QED.solution", "QED.disproof"]},
            "setup": [base + "/challenge"],
            "expect": {"outcome": ["refused", "fail"], "refusal": ["any_check_refusal"]}
            if want == "non-pass" else
            {"outcome": "pass", "checks": {"printed_contains": {
                "QED.solution": ["∀ (n : Nat), n + 0 = n"]}}} if want == "shown" else
            {"outcome": "pass", "checks": {"polarity": want}},
            "needs": ["reader", "kernels", "registry"], "modes": ["local", "api"]})
    return out


# ---------------------------------------------------------------------------------------------
# Making the corpus


def sha256(b):
    return hashlib.sha256(b).hexdigest()


def lean_imports(text):
    """The modules a Lean file imports, and whether it is a `prelude` file."""
    mods, prelude = [], False
    for line in text.splitlines():
        s = line.strip()
        if not s or s.startswith("--"):
            continue
        if s == "prelude":
            prelude = True
            continue
        m = re.match(r"^import\s+(.+)$", s)
        if not m:
            break
        mods += m.group(1).split()
    return mods, prelude


class Toolchain:
    """Runs the pinned toolchain in the pinned verifier image: one container per command, no
    network, read-only root, the user nobody, as a step pod runs. Sources and outputs live in
    `work`, mounted at /work."""

    def __init__(self, image, work, env_dir=None):
        self.image, self.work, self.env_dir = image, Path(work), env_dir
        self._n = itertools.count()
        self.work.mkdir(parents=True, exist_ok=True)
        os.chmod(self.work, 0o777)

    def run(self, argv, lean_path=(), stdout=None, seconds=COMPILE_SECONDS, root=None):
        """Run one command. With `root`, only `work/root` is mounted (at /work/root), so that a
        command compiling one unit cannot touch another unit's files, and it is the working
        directory: a module that writes a file as it compiles, as a client's machine lets it,
        writes it there."""
        lp = [f"/work/{p}" for p in lean_path]
        if root:
            # Made here first: a bind mount's missing source would be made by Docker, as root.
            writable(self.work / root)
            mounts = ["-v", f"{self.work / root}:/work/{root}:rw"]
        else:
            mounts = ["-v", f"{self.work}:/work:rw"]
        if self.env_dir:
            lp.append(f"/opt/env/{Path(self.env_dir).name}/lib/lean")
            mounts += ["-v", f"{self.env_dir}:/opt/env/{Path(self.env_dir).name}:ro"]
        name = f"qed-gate-{os.getpid()}-{next(self._n)}"
        cmd = ["docker", "run", "--rm", "--name", name, "--network", "none",
               "--user", "65534:65534", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
               "--read-only", "--tmpfs", "/tmp:rw,exec,size=2g", "-e", "HOME=/tmp",
               "--workdir", f"/work/{root}" if root else "/work",
               "-e", f"LEAN_PATH={':'.join(lp)}", "-e", f"LEAN_SYSROOT={TC}",
               "-e", f"LD_LIBRARY_PATH={TC}/lib/lean:{TC}/lib", "--memory", "12g", *mounts,
               "--entrypoint", argv[0], self.image, *argv[1:]]
        # Lean writes its errors to stdout: without a file for it, its tail is the message.
        with open(stdout, "wb") if stdout else tempfile.TemporaryFile() as out:
            try:
                p = subprocess.run(cmd, stdout=out, stderr=subprocess.PIPE, timeout=seconds)
            except subprocess.TimeoutExpired:
                subprocess.run(["docker", "rm", "-f", name], capture_output=True)
                return 124, f"stopped after {seconds} s"
            said = b""
            if not stdout:
                end = out.seek(0, os.SEEK_END)
                out.seek(max(0, end - 3000))
                said = out.read()
        return p.returncode, (said + p.stderr).decode(errors="replace")[-3000:]

    def githash(self):
        """Lean's commit, as the pinned toolchain reports it."""
        out = self.work / "tools" / "githash.txt"
        writable(out.parent)
        code, err = self.run([LEAN, "--githash"], stdout=out, root="tools")
        return out.read_text().strip() if code == 0 else ""

    def has_delta(self):
        """Whether the image's qed-export writes delta exports (feat/export-delta)."""
        # --help is an unknown option, even in images with delta support.
        code, err = self.run([QED_EXPORT, "--delta"], root="tools")
        return code == 2 and "usage: qed-export --delta MODULE" in err


def writable(p):
    p.mkdir(parents=True, exist_ok=True)
    os.chmod(p, 0o777)
    return p


# Exit codes of `docker run` itself: the step never ran its command.
DOCKER_EXITS = (125, 126, 127)
# Stopped at the time limit (Toolchain.run), and killed, the out-of-memory killer's exit.
TIMEOUT_EXIT, KILLED_EXIT = 124, 137


def exit_why(code, step):
    """Why a step failed, from its exit code: `infra` (the container did not run), `timeout`,
    `killed`, or `step` itself (`compile` or `export`: Lean or qed-export refused)."""
    if code in DOCKER_EXITS:
        return "infra"
    if code == TIMEOUT_EXIT:
        return "timeout"
    if code == KILLED_EXIT:
        return "killed"
    return step


def compile_unit(tc, unit, sources, root, use_delta, seconds=COMPILE_SECONDS, lean_path=()):
    """Compile `sources` (module -> Lean text, in an order where imports come first) under
    `root` in the toolchain's work directory and write each module's delta.

    Returns {module: (Delta or None, raw delta text or None, error or None, why)}, where `why` is
    None, `compile` (Lean refused the module or did not finish in `seconds`), `export`
    (qed-export refused it), `import` (a module it imports failed) or `infra` (the container did
    not run)."""
    src = writable(tc.work / root / "src")
    obj = writable(tc.work / root / "olean")
    lp = [f"{root}/olean", *lean_path]
    out = {}
    failed = set()
    for mod, text in sources.items():
        rel = mod.replace(".", "/")
        imports, prelude = lean_imports(text)
        bad = [m for m in imports if m in failed]
        if bad:
            out[mod] = (None, None, f"imports {', '.join(bad)}, which failed", "import")
            failed.add(mod)
            continue
        f = src / f"{rel}.lean"
        writable(f.parent)
        writable((obj / rel).parent)
        f.write_text(text)
        os.chmod(f, 0o644)
        code, err = tc.run([LEAN, "-R", f"/work/{root}/src", "-o", f"/work/{root}/olean/{rel}.olean",
                            f"/work/{root}/src/{rel}.lean"], lean_path=lp, seconds=seconds, root=root)
        if code != 0:
            why = exit_why(code, "compile")
            out[mod] = (None, None, f"lean exited {code}: {err[-800:]}", why)
            failed.add(mod)
            continue
        if not prelude and "Init" not in imports:
            imports = ["Init", *imports]
        if use_delta:
            # The compiler can write into its mount. Keep host stdout outside
            # that tree so a module cannot redirect this write via a symlink.
            with tempfile.TemporaryDirectory() as capture:
                raw = Path(capture) / "export.ndjson"
                code, err = tc.run([QED_EXPORT, "--delta", mod], lean_path=lp, stdout=raw, root=root)
                if code != 0:
                    why = exit_why(code, "export")
                    out[mod] = (None, None, f"qed-export --delta exited {code}: {err[-800:]}", why)
                    continue
                out[mod] = (None, raw.read_text(), None, None)
            continue
        closure = tc.work / root / f"{rel}.closure.ndjson"
        describe = tc.work / root / f"{rel}.describe.jsonl"
        writable(describe.parent)
        code, err = tc.run([QED_EXPORT, "--describe-out", f"/work/{root}/{rel}.describe.jsonl", mod],
                           lean_path=lp, stdout=closure, root=root)
        if code != 0:
            why = exit_why(code, "export")
            out[mod] = (None, None, f"qed-export exited {code}: {err[-800:]}", why)
            continue
        own = {tuple(json.loads(x)["parts"]) for x in describe.read_text().splitlines() if x}
        delta = derive(Closure(closure.read_text()), own, parse_name(mod),
                       [parse_name(m) for m in imports])
        out[mod] = (delta, None, None, None)
        closure.unlink()
    return out


def module_source(mod):
    return (LEAN_DIR / f"{mod.replace('.', '/')}.lean").read_text()


def with_imports(mod, seen=None):
    """The QedGate modules `mod` needs, itself last, in an order where imports come first."""
    seen = [] if seen is None else seen
    text = module_source(mod)
    for m in lean_imports(text)[0]:
        if m.startswith("QedGate.") and m not in seen:
            with_imports(m, seen)
    if mod not in seen:
        seen.append(mod)
    return seen


def build(args):
    """Make every case's export that the tiers asked for, and write `index.json`."""
    out = Path(args.out)
    exports = writable(out / "exports")
    cases = load_cases()
    tiers = set(args.tiers.split(","))
    index = {"schema": "qed.check-only-corpus/v1", "image": args.image or None,
             "env_dir": args.env_dir or None, "tiers": sorted(tiers), "made_by": None,
             "found": {}, "cases": {}}
    # The library is mounted only for the library tier, so that no other case can import it.
    tc = Toolchain(args.image, Path(args.work)) if args.image else None
    tc_lib = Toolchain(args.image, Path(args.work), args.env_dir) if args.image and args.env_dir else None
    use_delta = bool(tc and tc.has_delta())
    if getattr(args, "require_delta", False) and not use_delta:
        raise SystemExit("Pinned verifier did not advertise native --delta support")
    if not tc:
        index["made_by"] = "no Lean-derived exports: no verifier image given"
    elif use_delta:
        index["made_by"] = "qed-export --delta"
    else:
        index["made_by"] = "cut here from qed-export's closure export (the image's qed-export " \
            "has no --delta yet)"
    found = {}
    lean_meta = {"githash": args.githash or (tc.githash() if tc else ""), "version": "4.33.1"}
    index["lean"] = lean_meta
    if tc and "core" in tiers:
        found.update(find_names(tc, Path(args.work)))
    index["found"] = found

    # Lean-derived exports: compile each QedGate module once, in its own root with its imports.
    deltas, errors = {}, {}
    if tc and "core" in tiers:
        mods = sorted({c["export"]["lean"] for c in cases if "lean" in c.get("export", {})})

        def one(mod):
            order = with_imports(mod)
            root = "m-" + mod.replace(".", "-")
            return mod, compile_unit(tc, root=root, unit=mod,
                                     sources={m: module_source(m) for m in order},
                                     use_delta=use_delta)

        with ThreadPoolExecutor(args.jobs) as pool:
            for mod, res in pool.map(one, mods):
                deltas[mod], errors[mod] = res[mod][0] or res[mod][1], res[mod][2]
                # A module this one imports that failed is the error to show.
                for m, r in res.items():
                    if r[2] and m != mod and not errors[mod]:
                        errors[mod] = f"{m}: {r[2]}"
        for mod, d in deltas.items():
            if isinstance(d, Delta) and d.lean_githash:
                lean_meta.update(githash=d.lean_githash, version=d.lean_version)
                break
    attack_deltas = {}
    if tc and "core" in tiers:
        attack_deltas = build_attack_fixtures(tc, cases, args.jobs, use_delta)

    for c in cases:
        e = c.get("export", {})
        rec = {"class": c["class"], "role": c["role"]}
        try:
            text, note = None, None
            if "lean" in e:
                if not tc or "core" not in tiers:
                    rec["status"] = "not made: the core tier needs the verifier image"
                elif errors.get(e["lean"]):
                    rec["status"] = "error"
                    rec["error"] = errors[e["lean"]]
                else:
                    text, note = lean_case_text(deltas[e["lean"]], e, found)
            elif "fixture" in e:
                got = attack_deltas.get((c["id"].rsplit("/challenge", 1)[0], e["module"]))
                if not tc or "core" not in tiers:
                    rec["status"] = "not made: the core tier needs the verifier image"
                elif got is None:
                    rec["status"] = "error"
                    rec["error"] = "not compiled"
                elif got[1]:
                    rec["error"] = got[1]
                    # A client cannot send an attack whose solution Lean or qed-export refuses
                    # (the ADR's "whose solution can be written as an export"). Anything else,
                    # and any failure of a challenge or a good pair, is an error.
                    rec["status"] = fixture_status(c["id"].rsplit("/challenge", 1)[0], c["role"],
                                                   e["module"], got[2], got[1])
                    rec["why"] = got[2]
                else:
                    text = got[0].text() if isinstance(got[0], Delta) else got[0]
            elif "synthetic" in e:
                if "synthetic" not in tiers:
                    rec["status"] = "not made: tier synthetic not asked for"
                elif not lean_meta["githash"]:
                    # Without Lean's commit every header would be refused for that alone.
                    rec["status"] = "not made: needs Lean's commit (--image or --githash)"
                else:
                    text = synthetic(e["synthetic"], e.get("params", {}), lean_meta["githash"],
                                     lean_meta["version"])
            elif "olean_of" in e:
                p = Path(args.work) / ("m-" + e["olean_of"].replace(".", "-")) / "olean" / \
                    (e["olean_of"].replace(".", "/") + ".olean")
                if p.exists():
                    text = p.read_bytes()
                else:
                    rec["status"] = "not made: the core tier needs the verifier image"
            elif "library" in e:
                if "library" not in tiers or not tc_lib:
                    rec["status"] = "not made: the library tier needs --env-dir and the verifier image"
                else:
                    got = library_export(tc_lib, e["library"], Path(args.env_dir), use_delta, found)
                    if got[1]:
                        rec["status"] = "error"
                        rec["error"] = got[1]
                    else:
                        text = got[0]
            elif "same_as" in e:
                rec["same_as"] = e["same_as"]
                rec["status"] = "same export as another case"
            elif "world" in e:
                rec["status"] = "not made: " + e["world"]
            elif "pending" in e:
                rec["status"] = "pending: " + e["pending"]
            elif "none" in e:
                rec["status"] = "no export: " + e["none"]
            if text is not None:
                data = text if isinstance(text, bytes) else text.encode()
                name = c["id"].replace("/", "__") + (".olean" if isinstance(text, bytes) else ".ndjson")
                (exports / name).write_bytes(data)
                rec.update({"status": "made", "file": f"exports/{name}", "sha256": sha256(data),
                            "bytes": len(data), "lines": data.count(b"\n")})
                if note:
                    rec["note"] = note
        except Exception as err:  # one broken case must not hide the others
            rec["status"] = "error"
            rec["error"] = f"{type(err).__name__}: {err}"[:800]
        index["cases"][c["id"]] = rec
    if tc and "core" in tiers:
        # The list of attacks that are not expressible is exact: one that built is listed wrongly.
        for cid in load_not_expressible():
            rec = index["cases"].get(cid)
            if rec is None or rec.get("status") == "made":
                index["cases"][cid] = {**(rec or {}), "status": "error",
                                       "error": "listed in not-expressible.json, but "
                                                + ("built" if rec else "no such case")}
    (out / "index.json").write_text(json.dumps(index, indent=1, ensure_ascii=False) + "\n")
    made = sum(1 for r in index["cases"].values() if r.get("status") == "made")
    broken = {k: r for k, r in index["cases"].items() if r.get("status") == "error"}
    print(f"corpus: {made} of {len(cases)} exports made by {index['made_by']}; "
          f"{len(broken)} errors", flush=True)
    for k, r in broken.items():
        print(f"  {k}: {r['error'][:400]}", flush=True)
    return 1 if broken else 0


def lean_case_text(base, e, found):
    """A case's export text from its module's delta: the case's mutations, then its spelling."""
    if isinstance(base, str):
        if not e.get("mutate") and e.get("spelling") != "respelled":
            return base, None
        base = read_delta(base)
    d = copy_delta(base)
    mutate(d, e.get("mutate", []), found)
    text = d.text()
    if e.get("spelling") == "respelled":
        text = respell(text)
    return text, None


def copy_delta(d):
    c = Delta(d.module, d.imports, d.lean_version, d.lean_githash)
    c.names, c.name_ids = list(d.names), dict(d.name_ids)
    c.levels, c.level_ids = list(d.levels), dict(d.level_ids)
    c.exprs, c.expr_ids = list(d.exprs), dict(d.expr_ids)
    c.externs = json.loads(json.dumps(d.externs))
    c.decls = json.loads(json.dumps(d.decls))
    return c


def find_names(tc, work):
    """Constants of the library a case needs, found in the image (corpus/lean/tools)."""
    tools = writable(work / "tools")
    shutil.copy(LEAN_DIR / "tools/FindNames.lean", tools / "FindNames.lean")
    os.chmod(tools / "FindNames.lean", 0o644)
    found = {}
    out = work / "tools/private.txt"
    code, err = tc.run([LEAN, "--run", "/work/tools/FindNames.lean", "private", "Init"],
                       stdout=out, root="tools")
    if code == 0 and out.read_text().strip():
        name, display = out.read_text().strip().split("\t")
        found["init_private"] = name
        found["init_private_display"] = display
    else:
        found["init_private_error"] = err[-600:]
    return found


LIBRARY_CANDIDATES = 40


def library_export(tc, kind, env_dir, use_delta, found):
    """(export text, error) of a case made from a constant of the library image.

    `sorry-lemma`: the first module of Formal Conjectures, in the order of its path, that has a
    theorem without universe parameters resting on `sorryAx`; a module of the client's that uses
    that theorem as a lemma."""
    if kind != "sorry-lemma":
        return None, f"unknown library case {kind}"
    lib = env_dir / "lib" / "lean"
    # Directory names like Arxiv/0805.3777 are single string components.
    mods = sorted(p.relative_to(lib).with_suffix("").parts
                  for p in (lib / "FormalConjectures").rglob("*.olean"))
    mods = [m for m in mods if m[1] not in ("Util", "ForMathlib")]
    tools = writable(tc.work / "tools")
    shutil.copy(LEAN_DIR / "tools/FindNames.lean", tools / "FindNames.lean")
    os.chmod(tools / "FindNames.lean", 0o644)
    name = None
    diagnostic = ""
    for m in mods[:LIBRARY_CANDIDATES]:
        out = tools / "sorry.txt"
        code, err = tc.run([LEAN, "--run", "/work/tools/FindNames.lean", "sorry", *m], stdout=out,
                           root="tools", seconds=600)
        if code == 0 and out.read_text().strip():
            name, module = out.read_text().strip(), show_name(m)
            break
        if not diagnostic:
            detail = err.strip() or out.read_text(errors="replace").strip()
            if detail or code not in (0, 1):
                diagnostic = f" ({show_name(m)} exited {code}, {detail[-500:]})"
    if name is None:
        return None, f"no theorem resting on sorryAx in {min(len(mods), LIBRARY_CANDIDATES)} modules{diagnostic}"
    found["library_sorry_theorem"] = name
    found["library_sorry_module"] = module
    text = (f"import {module}\n-- A Formal Conjectures statement, which rests on sorryAx, used as a lemma.\n"
            f"theorem QedGate.AxSorryLib.t : type_of% @{name} := @{name}\n")
    res = compile_unit(tc, unit="library", sources={"QedGate.AxSorryLib": text}, root="lib-sorry",
                       use_delta=use_delta, seconds=900)
    d, raw, err, why = res["QedGate.AxSorryLib"]
    if err:
        return None, err
    return (d.text() if d is not None else raw), None


NOT_EXPRESSIBLE = CORPUS / "not-expressible.json"


def load_not_expressible():
    return json.loads(NOT_EXPRESSIBLE.read_text())["cases"]


def fixture_status(case_id, role, module, why, error, allowed=None):
    """The corpus status of an attacks.rs fixture that did not export: `not expressible` only for
    an attack's solution that corpus/not-expressible.json lists, failing for a reason and with the
    message it lists (`why` and `message`, or one of `also`). A timeout or a kill of any other, a
    container that did not run, a challenge or a good pair that did not build, is an error the gate
    cannot pass with."""
    allowed = load_not_expressible() if allowed is None else allowed
    want = allowed.get(case_id)
    ways = [want, *want.get("also", [])] if want else []
    if role == "attack" and module == "QedSubmission" \
            and any(w["why"] == why and w["message"] in (error or "") for w in ways):
        return "not expressible"
    return "error"


def build_attack_fixtures(tc, cases, jobs, use_delta):
    """The deltas of attacks.rs's statements and solutions, each pair in a root of its own."""
    wanted = {}
    for c in cases:
        e = c.get("export", {})
        if "fixture" in e and e["module"] == "QedSubmission":
            wanted[c["id"]] = (e["fixture"], e["with"]["QedStatement"])

    def one(item):
        cid, (solution, statement) = item
        root = "a-" + re.sub(r"[^A-Za-z0-9]", "-", cid)
        sources = {"QedStatement": (ATTACK_FIXTURES / statement).read_text(),
                   "QedSubmission": (ATTACK_FIXTURES / solution).read_text()}
        res = compile_unit(tc, unit=cid, sources=sources, root=root, use_delta=use_delta,
                           seconds=ATTACK_COMPILE_SECONDS)
        # n20 explicitly exits 139. Lean can exit before it flushes the failed rfl.
        # Keep the original result. Require the exact refusal independently in a fresh root.
        if cid == "compile-path-attacks/n20_exits_as_if_killed" and res.get("QedSubmission") == (
                None, None, "lean exited 139: ", "compile"):
            proof, marker, tail = sources["QedSubmission"].rpartition("#eval (IO.Process.exit 139 : IO Unit)")
            if marker and not tail.strip():
                diagnostic = compile_unit(tc, unit=cid, sources={**sources, "QedSubmission": proof},
                                          root=root + "-diagnostic", use_delta=use_delta,
                                          seconds=ATTACK_COMPILE_SECONDS)
                _, _, message, why = diagnostic["QedSubmission"]
                if why == "compile" and (message or "").startswith("lean exited 1: ") and \
                        "Tactic `rfl` failed" in message:
                    res["QedSubmission"] = (None, None, "lean exited 139: diagnostic: " + message, "compile")
        return cid, res

    out = {}
    with ThreadPoolExecutor(jobs) as pool:
        for cid, res in pool.map(one, sorted(wanted.items())):
            for mod, (d, raw, err, why) in res.items():
                out[(cid, mod)] = (d or raw, err, why)
    return out


def main(argv=None):
    import argparse
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build", help="make the corpus's exports and index.json")
    b.add_argument("--out", required=True)
    b.add_argument("--work", default="/tmp/qed-gate-work")
    b.add_argument("--require-delta", action="store_true", help="refuse closure conversion")
    b.add_argument("--image", default="", help="the pinned verifier image, for the core tier")
    b.add_argument("--env-dir", default="", help="the library image's directory, for the library tier")
    b.add_argument("--tiers", default="synthetic,core")
    b.add_argument("--githash", default="", help="Lean's commit for synthetic headers without the core tier")
    b.add_argument("--jobs", type=int, default=4)
    args = p.parse_args(argv)
    if args.cmd == "build":
        return build(args)
    return 2


if __name__ == "__main__":
    sys.exit(main())
