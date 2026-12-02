"""What QED knows about the layout of a Left to Solve checkout. Pure functions: nothing here runs Lean.

  proofs/<id>.lean          a proof. It declares `OMA.solution` or `OMA.disproof`.
  statements/<id>.lean      module OMAStatements.S_<san(id)>, statement `OMA.S_<san(id)>.main`
  reductions/<id>.R<k>.lean module OMAReductions.R_<san(id.R<k>)>: `def H1 : Prop`, ..., `def Hn : Prop` and
                            `theorem main : H1 → ... → Hn → <the statement of id>` in namespace OMA.R_<san(id.R<k>)>
  proofs/<id>.R<k>.H<j>.lean  a step: a proof of hypothesis Hj of that reduction

`<id>.R<k>.H<j>` is a step only when the reduction file `<id>.R<k>` exists. A few catalogue problems have ids
that end in `.R2`; the name alone does not make them reductions.

The importer and the verifier both plan with `plan()`, so the number of entries the site reports as
checkable in the Mathlib-only environment is the number the verifier will accept.
"""
from __future__ import annotations
import os, re, stat

from . import lint as lintmod

STEP_RE = re.compile(r"^(.*)\.R(\d+)\.H(\d+)$")
RED_RE = re.compile(r"^(.*)\.R(\d+)$")

# Module roots that the Mathlib-only verification environment (verifier/env) provides: the toolchain's own
# libraries, Mathlib and Mathlib's dependencies.
ENV_ROOTS = ("Init", "Std", "Lean", "Lake", "Mathlib", "Batteries", "Aesop", "Qq", "Plausible", "ProofWidgets",
             "ImportGraph", "LeanSearchClient", "Cli")
L2S_ROOTS = ("OMAStatements", "OMAReductions")


class Refused(ValueError):
    """An input that is not a plain file inside the place it claims to be in."""


def read_file(path: str, limit: int = 64 * 2 ** 20) -> bytes:
    """Read one file of an untrusted checkout. Only a regular file is read: a symbolic link (git checks them
    out as links), a device or a pipe is refused, so a checkout cannot make the registry publish some other
    file of this machine."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_NOCTTY", 0))
    except OSError as e:
        raise Refused("%s cannot be read as a plain file (%s)" % (path, e.strerror or e))
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise Refused("%s is not a regular file" % path)
        if st.st_size > limit:
            raise Refused("%s is larger than %d bytes" % (path, limit))
        chunks, left = [], st.st_size
        while left > 0:
            b = os.read(fd, min(1 << 20, left))
            if not b:
                break
            chunks.append(b); left -= len(b)
        return b"".join(chunks)
    finally:
        os.close(fd)


def checked_dir(repo: str, sub: str) -> str:
    """repo/sub, after making sure it is a real directory inside the checkout and not a link out of it."""
    d = os.path.join(repo, sub)
    if os.path.islink(d) or not (os.path.realpath(d) + os.sep).startswith(os.path.realpath(repo) + os.sep):
        raise Refused("%s is a link or leaves the checkout" % d)
    return d


def san(stem: str) -> str:
    return re.sub(r"[^A-Za-z0-9]", "_", stem)


def statement_module(pid: str) -> str:
    return "OMAStatements.S_" + san(pid)


def reduction_module(rid: str) -> str:
    return "OMAReductions.R_" + san(rid)


def step_of(pid: str, reduction_ids):
    """(reduction id, hypothesis number) when `pid` is a step of a reduction that exists, else None."""
    m = STEP_RE.match(pid)
    if m:
        rid = "%s.R%s" % (m.group(1), m.group(2))
        if rid in reduction_ids:
            return rid, int(m.group(3))
    return None


def root_of(node: str, reduction_ids) -> str:
    """The catalogue problem a proof id or reduction id belongs to."""
    return split(node, reduction_ids)[0]


def depth_of(pid: str, reduction_ids) -> int:
    """How many reductions deep a proof id sits (0 for a proof of the problem itself)."""
    return split(pid, reduction_ids)[1]


def split(node: str, reduction_ids):
    depth = 0
    while True:
        st = step_of(node, reduction_ids)
        if st:
            node = RED_RE.match(st[0]).group(1); depth += 1
            continue
        m = RED_RE.match(node)
        if m and node in reduction_ids:
            node = m.group(1)
            continue
        return node, depth


def _in_root(module: str, roots) -> bool:
    return any(module == r or module.startswith(r + ".") for r in roots)


def module_maps(repo: str) -> dict:
    """Module name -> source path for every statement and reduction module of a checkout."""
    maps = {}
    for sub, namer in (("statements", statement_module), ("reductions", reduction_module)):
        d = checked_dir(repo, sub)
        for fn in sorted(os.listdir(d)) if os.path.isdir(d) else []:
            if fn.endswith(".lean"):
                maps[namer(fn[:-5])] = os.path.join(d, fn)
    return maps


def target_of(pid: str, reduction_ids):
    """(module that declares the registered statement, its fully qualified name)."""
    st = step_of(pid, reduction_ids)
    if st:
        return reduction_module(st[0]), "OMA.R_%s.H%d" % (san(st[0]), st[1])
    return statement_module(pid), "OMA.S_%s.main" % san(pid)


def plan(pid: str, proof_imports, imports_of, modules, reduction_ids, env_roots=ENV_ROOTS) -> dict:
    """Resolve a proof to the statement-side modules it needs, in build order.

    proof_imports   the proof file's own imports
    imports_of(m)   the imports of statement or reduction module m (called once per module)
    modules         the set (or dict) of statement and reduction modules that exist
    Returns {"modules": [...], "target_module", "target", "unsupported": [...]}; `unsupported` lists every
    import that neither the checkout nor the environment provides. An empty list means the entry can be
    verified in that environment.
    """
    root_mod, target = target_of(pid, reduction_ids)
    order, seen, unsupported = [], set(), set()

    def need(imp):
        if _in_root(imp, L2S_ROOTS):
            visit(imp)
        elif not _in_root(imp, env_roots):
            unsupported.add(imp)

    def visit(mod):
        stack = [(mod, None)]
        while stack:
            m, it = stack.pop()
            if it is None:
                if m in seen:
                    continue
                seen.add(m)
                if m not in modules:
                    unsupported.add(m)
                    continue
                it = iter(list(imports_of(m)))
            for imp in it:
                if _in_root(imp, L2S_ROOTS):
                    if imp not in seen:
                        stack.append((m, it)); stack.append((imp, None))
                        break
                elif not _in_root(imp, env_roots):
                    unsupported.add(imp)
            else:
                order.append(m)

    for imp in proof_imports:
        need(imp)
    if root_mod not in seen:
        visit(root_mod)
    return {"modules": order, "target_module": root_mod, "target": target, "unsupported": sorted(unsupported)}


def imports_in(code: str):
    """Imports of a Lean source whose comments are already stripped (the lint's own pattern)."""
    return lintmod.imports(code)


# ---- reduction files -------------------------------------------------------------------------------
_IDB = r"(?![A-Za-z0-9_'!?.])"
_MODS = r"(?:@\[[^\]\n]*\][ \t]*)*(?:(?:private|protected|noncomputable)[ \t]+)*"
_HDEF = re.compile(r"^[ \t]*" + _MODS + r"(?:def|abbrev)[ \t]+H(\d+)" + _IDB, re.M)
_MAIN = re.compile(r"^[ \t]*" + _MODS + r"(?:theorem|lemma)[ \t]+main" + _IDB, re.M)
# Where a hypothesis body ends: at the next declaration (indented or not), or at a command that starts in
# column 0. `open ... in` and `set_option ... in` may start an indented line inside the body itself.
_NEXT = re.compile(r"^(?:[ \t]*(?:def|abbrev|theorem|lemma|example|instance|structure|inductive|class|private|protected|noncomputable|"
                   r"namespace|section|end|variable|universe|mutual|export|alias)" + _IDB +
                   r"|(?:@\[|(?:open|set_option|attribute|local|scoped|omit|include|deriving)" + _IDB + "))", re.M)
_SIG = re.compile(r"(.*?):=", re.S)
_CHAIN = re.compile(r"^: ((?:H\d+ → )*)(.*)$", re.S)
_HREF = re.compile(r"(?<![A-Za-z0-9_'!?.])H\d+" + _IDB)


def parse_reduction(rid: str, text: str) -> dict:
    """Hypotheses of a reduction file.

    Returns {"n", "hyps": {k: text}, "credit", "title", "imports", "problem"}. `n` is the number of
    hypotheses, and it is 0 whenever the file does not have the one shape this parser understands; `problem`
    then says why. A reduction with n == 0 is never reported as closed, so a parsing mistake can make the
    site say less than is true and never more.

    The shape: inside `namespace OMA.R_<name> ... end OMA.R_<name>`, definitions `H1 .. Hn` numbered without
    gaps, and exactly one `theorem main : H1 → H2 → ... → Hn → <rest>` whose <rest> names no hypothesis.
    """
    code = lintmod.strip_comments(text).replace("\r", "")
    credit = re.findall(r"Credit:\s*@([A-Za-z0-9-]+)", text[:1500])
    tm = re.search(r"^#\s+(.+)$", text[:1500], flags=re.M)
    out = {"n": 0, "hyps": {}, "credit": credit[:3], "title": (tm.group(1).strip() if tm else "")[:160],
           "imports": imports_in(code), "problem": ""}
    ns = re.escape("OMA.R_" + san(rid))
    opens = [m.end() for m in re.finditer(r"^[ \t]*namespace[ \t]+%s[ \t]*$" % ns, code, flags=re.M)]
    ends = [m.start() for m in re.finditer(r"^[ \t]*end[ \t]+%s[ \t]*$" % ns, code, flags=re.M)]
    if not opens or len(opens) != len(ends) or any(a > b for a, b in zip(opens, ends)):
        out["problem"] = "no balanced namespace OMA.R_%s" % san(rid); return out
    block = "\n".join(code[a:b] for a, b in zip(opens, ends))
    hyps = {}
    for m in _HDEF.finditer(block):
        k = int(m.group(1))
        if k in hyps:
            out["problem"] = "H%d is defined twice" % k; return out
        nxt = _NEXT.search(block, m.end())
        body = block[m.end():nxt.start() if nxt else len(block)]
        hyps[k] = re.sub(r"\s+", " ", "H%d%s" % (k, body)).strip()
    out["hyps"] = hyps
    mains = [m.end() for m in _MAIN.finditer(block)]
    if len(mains) != 1:
        out["problem"] = "%d declarations named main" % len(mains); return out
    sig = _SIG.match(block, mains[0])
    chain = _CHAIN.match(re.sub(r"\s+", " ", sig.group(1)).strip()) if sig else None
    if not chain:
        out["problem"] = "main is not written as `theorem main : H1 → ... → statement`"; return out
    used = [int(x) for x in re.findall(r"H(\d+)", chain.group(1))]
    n = len(used)
    if not n or used != list(range(1, n + 1)):
        out["problem"] = "main does not take H1 .. Hn in order"; return out
    if sorted(hyps) != used:
        out["problem"] = "main takes H1 .. H%d but the file defines %s" % (n, ", ".join("H%d" % k for k in sorted(hyps)) or "none"); return out
    if _HREF.search(chain.group(2)):
        out["problem"] = "a hypothesis appears after the leading H1 → ... → Hn"; return out
    out["n"] = n
    return out
