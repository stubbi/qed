"""Static pre-filter for Lean 4 sources (policy/qed-strict-1.json).

The same policy file drives the browser-side lint (site/js/lint.js), so a submitter sees the verdict
the verifier will reach before any compute is spent. Every pattern is built from the templates in the
policy's `matching` section; tests/test_lint_parity.py compares the two implementations.

The lint is advice. The verifier assumes a submission can get past it.
"""
from __future__ import annotations
import json, os, re

POLICY_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "policy", "qed-strict-1.json")


_POLICIES = {}


def load_policy(path: str = POLICY_PATH) -> dict:
    """The policy at `path`. Cached per path and modification time: callers get the same object back."""
    key = (os.path.abspath(path), os.stat(path).st_mtime_ns)
    if key not in _POLICIES:
        with open(path, encoding="utf-8") as f:
            _POLICIES[key] = json.load(f)
    return _POLICIES[key]


# ---- scanner ------------------------------------------------------------------------------------------
# Lean's lexical rules: block comments nest and nothing inside them is special; `--` and strings count
# only in code; a backslash escapes any one character, a newline included (string gaps); '"' and '\"'
# are character literals; an unterminated string leaves the rest of the file as code.
_CODE = re.compile(r"/-|--|'\\?\"'|\"")
_CMT = re.compile(r"/-|-/")
_STR = re.compile(r'"(?:\\.|[^"\\])*"', re.S)


def strip_comments(src: str) -> str:
    """Remove comments and string contents; keep the line structure. Linear: one regex walk."""
    out, pos, n = [], 0, len(src)
    search, cmt, strm = _CODE.search, _CMT.search, _STR.match
    while True:
        m = search(src, pos)
        if not m:
            out.append(src[pos:]); break
        out.append(src[pos:m.start()]); t = m.group(0)
        if t == "/-":
            depth, j = 1, m.end()
            while depth:
                c = cmt(src, j)
                if not c:
                    j = n; break
                depth += 1 if c.group(0) == "/-" else -1; j = c.end()
            out.append("\n" * src.count("\n", m.start(), j)); pos = j
        elif t == "--":
            j = src.find("\n", m.end()); pos = n if j < 0 else j
        elif t == '"':
            s = strm(src, m.start())
            if s:
                out.append('""' + "\n" * src.count("\n", m.start(), s.end())); pos = s.end()
            else:
                out.append('"'); pos = m.end()
        else:
            out.append(t); pos = m.end()
    return "".join(out)


def golf_length(code: str) -> int:
    """Code points that are neither comments nor whitespace: the 'shortest proof' measure.

    str.split() and the policy's `space` class are the same 29 code points (tests/test_lint.py checks it).
    """
    return len("".join(code.split()))


# ---- patterns -----------------------------------------------------------------------------------------
TACTICS = ["simp", "omega", "decide", "norm_num", "linarith", "nlinarith", "ring", "aesop", "grind",
           "positivity", "field_simp", "induction", "rcases", "exact?", "bv_decide", "interval_cases", "fin_cases", "polyrith", "gcongr", "tauto"]


def _words(keys) -> str:
    return "|".join(map(re.escape, sorted(keys, key=lambda k: (-len(k), k))))


def pattern(policy: dict, name: str, words=None) -> str:
    """The regular expression source for one template of the policy's `matching` section."""
    m = policy["matching"]
    p = m[name]
    for cls in ("ident", "word_left", "word_right", "space"):
        p = p.replace("{%s}" % cls, m[cls])
    return p.replace("{words}", _words(words)) if words is not None else p


_COMPILED = {}


def _compiled(policy: dict):
    hit = _COMPILED.get(id(policy))
    c = hit[1] if hit and hit[0] is policy else None
    if c is None:
        m = policy["matching"]
        toks, cmds = policy["forbidden_tokens"], policy["forbidden_commands"]
        c = {
            "tok": re.compile(pattern(policy, "tokens", toks)),
            "cmd": re.compile(pattern(policy, "commands", cmds)),
            "pre": re.compile(pattern(policy, "prefixed", policy["forbidden_prefixed"])),
            "sub": re.compile(pattern(policy, "substrings", policy["forbidden_substrings"])),
            "opt": re.compile(pattern(policy, "option")),
            "imp": re.compile(pattern(policy, "import")),
            "decl": None, "decl_nl": None,
            "tac": re.compile(pattern(policy, "tokens", TACTICS)),
            "words": None,
        }
        # Tokens, commands and the tactic profile share one boundary rule, so the importer can find all
        # three in a single pass. Words are letters and underscores (a tactic may end in ?), and a word cannot
        # start right after a letter, so matches of the three never overlap and one pass finds what three would.
        simple = all(re.fullmatch(r"[A-Za-z_]+", w) for w in list(toks) + list(cmds)) and all(re.fullmatch(r"[A-Za-z_]+\??", w) for w in TACTICS)
        if m["tokens"] == m["commands"] and simple and not (set(toks) & set(cmds)):
            c["words"] = re.compile(pattern(policy, "tokens", list(toks) + list(cmds) + [t for t in TACTICS if t not in toks and t not in cmds]))
        # `(?<![^\n])X` with an X that stays on one line finds the same lines as `\nX` on "\n" + code, and the
        # literal first character lets the regex engine skip ahead: about three times faster on real proofs.
        d = pattern(policy, "declaration")
        if d.startswith("(?<![^\\n])") and "\\n" not in d[len("(?<![^\\n])"):].replace("[^\\]\\n]", ""):
            c["decl_nl"] = re.compile("\\n" + d[len("(?<![^\\n])"):])
        else:
            c["decl"] = re.compile(d)
        if len(_COMPILED) > 8:
            _COMPILED.clear()
        _COMPILED[id(policy)] = (policy, c)
    return c


def _count_decls(c, code: str) -> int:
    if c["decl_nl"] is not None:
        return len(c["decl_nl"].findall("\n" + code))
    return len(c["decl"].findall(code))


def _result(src, policy, c, code, tok_hits, cmd_hits, nbytes=None):
    findings, seen = [], set()

    def line_of(pos: int) -> int:
        return code.count("\n", 0, pos) + 1

    def add(key, rule, why, pos):
        if key not in seen:
            seen.add(key)
            findings.append({"rule": rule, "why": why, "line": line_of(pos)})

    for t, pos in tok_hits:
        add(t, t, policy["forbidden_tokens"][t], pos)
    for kind, table in (("pre", "forbidden_prefixed"), ("sub", "forbidden_substrings")):
        for m in c[kind].finditer(code):
            add(m.group(0), m.group(0), policy[table][m.group(0)], m.start())
    for t, pos in cmd_hits:
        add(t, t, policy["forbidden_commands"][t], pos)
    allow = policy["set_option_allow"]
    for m in c["opt"].finditer(code):
        name = m.group(1)
        if not any(name == a or (a.endswith(".") and name.startswith(a)) for a in allow):
            add(name, "set_option " + name, "option outside the allow-list", m.start())
    lim = policy["limits"]
    if nbytes is None:
        nbytes = len(src.encode("utf-8"))
    if nbytes > lim["proof_bytes"]:
        findings.append({"rule": "size", "why": "file larger than %d bytes" % lim["proof_bytes"], "line": 0})
    return {
        "policy": policy["id"],
        "ok": not findings,
        "findings": findings,
        "imports": c["imp"].findall(code),
        "bytes": nbytes,
        "lines": src.count("\n") + 1,
        "golf": golf_length(code),
        "decls": _count_decls(c, code),
    }


def lint(src: str, policy: dict | None = None, code: str | None = None) -> dict:
    policy = policy or load_policy()
    c = _compiled(policy)
    if code is None:
        code = strip_comments(src)
    tok = [(m.group(0), m.start()) for m in c["tok"].finditer(code)]
    cmd = [(m.group(0), m.start()) for m in c["cmd"].finditer(code)]
    return _result(src, policy, c, code, tok, cmd)


def imports(code: str, policy: dict | None = None) -> list:
    """Module names imported by code whose comments are already stripped."""
    return _compiled(policy or load_policy())["imp"].findall(code)


def tactic_profile(code: str, policy: dict | None = None) -> dict:
    prof = {}
    for t in _compiled(policy or load_policy())["tac"].findall(code):
        prof[t] = prof.get(t, 0) + 1
    return prof


def scan(src: str, policy: dict, code: str | None = None, nbytes: int | None = None):
    """lint() and tactic_profile() in one pass over the code. Same results; used by the importer."""
    c = _compiled(policy)
    if code is None:
        code = strip_comments(src)
    if c["words"] is None:
        return lint(src, policy, code), tactic_profile(code, policy)
    toks, cmds = policy["forbidden_tokens"], policy["forbidden_commands"]
    tok, cmd, prof = [], [], {}
    for m in c["words"].finditer(code):
        w = m.group(0)
        if w in toks:
            tok.append((w, m.start()))
        elif w in cmds:
            cmd.append((w, m.start()))
        if w in _TACSET:
            prof[w] = prof.get(w, 0) + 1
    return _result(src, policy, c, code, tok, cmd, nbytes), prof


_TACSET = frozenset(TACTICS)
