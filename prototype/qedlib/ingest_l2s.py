"""Import the Left to Solve catalogue (lefttosolve2/open-math-agents) into a QED index.

Reads a checkout of the repository and its public accepted-proofs feed, and writes the static
data files the QED site and API serve (every data file is named by the first 8 hex digits of its
SHA-256, so a file's name changes exactly when its content does):

  meta.json                 pins, counts, dictionaries (people, agents, models, sources, fields), the home summary
  files.json                the names of the files below, for tools/build_site.py
  entries.<h>.json          one row per registered proof (array-of-arrays, one record per line)
  roots.<h>.json            one row per catalogue problem
  d/<xx>.<h>.json           256 detail shards by the first byte of the proof's SHA-256: statement, source or
                            excerpt, lint findings, raw provenance, and the index row (`r`) and problem (`rt`)
  t/<xx>.<h>.json           64 shards of reduction trees, by the first 6 bits of the problem key
  t/big/<root key>.<h>.json a reduction tree too large for a shard

Nothing here is trusted or executed: files are read as bytes, hashed and scanned.
"""
from __future__ import annotations
import collections, datetime, gzip, json, os, re, subprocess, sys

from . import hashing, l2s, lint as lintmod

SRC_LIMIT = 6000          # proofs up to this many bytes ship in full; larger ones ship their closing lines
EXCERPT = 1100
STMT_LIMIT = 2400         # a longer statement is cut and marked (`stmt_cut`)
HYP_LIMIT = 420           # a longer hypothesis is cut in the tree and marked (4th field)
N_DETAIL_SHARDS = 256     # first byte of the proof's SHA-256
N_TREE_SHARDS = 64
BIG_TREE = 150_000        # a tree whose JSON is larger gets its own file
HOME_NEWEST = 6
HOME_BARS = 120           # the hourly chart never has more bars than this
ROOT_KEY_HEX = 10

OUTCOMES = ["open", "known", "warmup", "step", "pending", "misstated", "unlisted"]
STEP_RE, RED_RE = l2s.STEP_RE, l2s.RED_RE


def root_of(pid: str, reduction_ids) -> str:
    """The catalogue problem a proof belongs to. A name is a step only when its reduction file exists."""
    return l2s.root_of(pid, reduction_ids)


def depth_of(pid: str, reduction_ids) -> int:
    return l2s.depth_of(pid, reduction_ids)


def root_key(rid: str) -> str:
    """Stable public id of a problem: it does not move when other problems are added."""
    return "r-" + hashing.sha256_text(rid)[:ROOT_KEY_HEX]


_AGENT_ALIAS = {"claudecode": "claude-code", "claude": "claude-code", "openai-codex": "codex", "codex-cli": "codex", "openai-chatgpt": "chatgpt",
                "gemini-cli": "gemini", "grok-bot": "grok", "left-to-solve": "grok", "lefttosolve": "grok", "": "undeclared", "unknown": "undeclared",
                "none": "undeclared", "not-declared": "undeclared", "undisclosed": "undeclared", "internal-model": "undeclared"}


def norm_agent(a) -> str:
    """Label for a self-declared agent or harness string: its first name, lower case. Declared, never verified."""
    if not a:
        return "undeclared"
    s = re.split(r"[,+/(;|·:]| with | for ", str(a).strip().lower())[0].strip()
    s = re.sub(r"[\s_]+", "-", s).strip("-")
    return _AGENT_ALIAS.get(s, s)[:40]


# Vendor inferred from the normalised label of the FIRST model a solver names. QED's grouping, not a declaration.
VENDORS = [
    (r"claude|fable|opus|sonnet|haiku|mythos", "Anthropic"),
    (r"gpt|codex|\bo\d\b|openai", "OpenAI"),
    (r"gemini|gemma|deepthink|alphaproof", "Google"),
    (r"grok", "xAI"),
    (r"deepseek", "DeepSeek"), (r"qwen", "Alibaba"), (r"kimi|moonshot", "Moonshot"), (r"glm|zhipu", "Zhipu"),
    (r"mistral|codestral|devstral", "Mistral"), (r"llama", "Meta"), (r"aristotle|harmonic", "Harmonic"),
    (r"^swe-\d|devin", "Cognition"),
]
UNDECLARED = {"", "unknown", "none", "null", "n/a", "not declared", "not stated", "unspecified", "undisclosed", "not disclosed", "default",
              "unknown-runtime-id", "unknown runtime id", "internal model", "a model in a harness", "not reported by the harness"}
_SPLIT = re.compile(r"\s+with\s+|\s*\+\s*|,|;|\s*\|\s*|\s+and\s+|\s+/\s+|\s*\(")
_EFFORT = r"extra|ultra|xhigh|high|medium|low|max|thinking|preview|latest"
# Words that end a model name when a solver wrote a sentence instead of a name.
_STOP = {"drafted", "family", "subagent", "subagents", "workers", "contributors", "composition", "via", "for", "the", "by", "to", "of", "on", "in",
         "is", "was", "from", "main", "draft", "review", "fixed", "checked", "verified", "formalized", "assembled", "exact", "reported", "effort", "reasoning"}
_BARE = {"anthropic": "claude", "openai": "gpt", "google": "gemini", "xai": "grok", "claude": "claude", "gpt": "gpt", "gemini": "gemini",
         "grok": "grok", "claude-code": "claude"}


def norm_model(m):
    """(label, vendor, multi) from a self-declared model string. Declared, never verified.

    The label is the first model named, lower case, without provider path, vendor prefix or effort suffix.
    The vendor is read from that label alone, so one label always has one vendor. `multi` says the string
    names more than one model or tool.
    """
    raw = str(m).strip().lower() if m else ""
    first = _SPLIT.split(raw)[0].strip()
    if not raw or first in UNDECLARED:
        return "undeclared", "Undeclared", False
    outside = re.sub(r"\([^)]*\)?", " ", raw)
    multi = bool(re.search(r"\bwith\b|,|;|\||\s/\s|\sand\s|subagent", outside) or "+" in raw)
    first = first.rsplit("/", 1)[-1]                                    # provider path: google/, cyberouter/, bedrock/
    words = []
    for w in first.split():
        if w in _STOP:
            break
        words.append(w)
    s = "-".join(words) or first
    s = re.sub(r"[\s_]+", "-", s)
    s = re.sub(r"^(?:[a-z]{2}\.)?(?:anthropic|openai|google|xai|cognition(?:'s)?)[-:.]", "", s)
    while True:
        t = re.sub(r"-(?:%s)$" % _EFFORT, "", s)
        if t == s:
            break
        s = t
    s = s.replace("chatgpt", "gpt")
    if re.match(r"^(?:fable|opus|sonnet|haiku|mythos)(?:-|$)", s):
        s = "claude-" + s
    if s.startswith("claude"):
        s = s.replace(".", "-")
    if s in _BARE:
        s = _BARE[s] + " (unspecified)"
    if len(s) > 40:
        s = s[:40].rsplit("-", 1)[0]
    if not s:
        return "undeclared", "Undeclared", False
    vendor = next((v for pat, v in VENDORS if re.search(pat, s)), "Other")
    return s, vendor, multi


def _read(path) -> bytes:
    """Bytes of one file of the checkout. Links and special files are refused (l2s.read_file)."""
    return l2s.read_file(path)


def _json(path, opener=None):
    raw = _read(path)
    if opener is gzip.open:
        raw = gzip.decompress(raw)
    return json.loads(raw.decode("utf-8"))


def extract_main(text: str) -> str:
    """The `theorem main ...` statement of a statement file, without its placeholder body."""
    i = text.rfind("\ntheorem main")
    if i < 0:
        i = text.find("theorem main")
        if i < 0:
            return ""
    body = text[i:].lstrip("\n")
    j = body.rfind(":= by\n  sorry")
    if j < 0:
        j = body.rfind(":=")
    return body[:j].rstrip() if j > 0 else body.strip()


def parse_reduction(text: str, rid: str | None = None) -> dict:
    """See l2s.parse_reduction. `n` is 0 for any shape the parser does not understand."""
    if rid is None:
        m = re.search(r"^[ \t]*namespace[ \t]+OMA\.R_(\S+)[ \t]*\r?$", lintmod.strip_comments(text), flags=re.M)
        rid = m.group(1) if m else ""
    return l2s.parse_reduction(rid, text)


def closure(reductions: dict, proved):
    """closed(node): is `node` settled by registered proofs?

    A node is closed when a registered PROOF of it exists (`proved(node)`; a registered disproof does not
    count), or when some reduction of it has n >= 1 hypotheses and every one of them is closed. A reduction
    whose hypotheses could not be counted has n == 0 and closes nothing. `reductions` maps a reduction id to
    {"n": ...}. The hypotheses of `x.R1` are named `x.R1.H1`, ..., so the walk only ever moves to longer names
    and ends.
    """
    reds_of = collections.defaultdict(list)
    for rid in sorted(reductions):
        reds_of[RED_RE.match(rid).group(1)].append(rid)
    memo = {}

    def closed(node: str) -> bool:
        if node in memo:
            return memo[node]
        ok = bool(proved(node))
        if not ok:
            for r in reds_of.get(node, ()):
                n = reductions[r]["n"]
                if n >= 1 and all(closed("%s.H%d" % (r, k)) for k in range(1, n + 1)):
                    ok = True
                    break
        memo[node] = ok
        return ok

    return closed


# ---- one proof file (runs in worker processes; no shared state) --------------------------------------
_POLICY = None
_DISPROOF = re.compile(r"\btheorem\s+OMA\.disproof\b")
_IMPORT_ALL = re.compile(r"^import\s+Mathlib\s*$", re.M)
_PORT = re.compile(r"\s*--\s*Port:.*?proofs/([A-Za-z0-9_.'\-]+)\.lean")
_MENTION = re.compile(r"@([A-Za-z0-9][A-Za-z0-9-]{1,38})\b")


def scan_proof(path: str) -> dict:
    global _POLICY
    if _POLICY is None:
        _POLICY = lintmod.load_policy()
    try:
        raw = _read(path)
    except l2s.Refused as e:
        return {"refused": str(e)}
    text = raw.decode("utf-8", "replace")
    code = lintmod.strip_comments(text)
    L, tactics = lintmod.scan(text, _POLICY, code, len(raw))
    head = text.lstrip()
    port = _PORT.match(text[:600])
    out = {"sha": hashing.sha256_bytes(raw), "lint": L, "tac": tactics,
           "disproof": bool(_DISPROOF.search(code)), "heartbeats": "maxHeartbeats" in code, "import_all": bool(_IMPORT_ALL.search(code)),
           "is_port": head.startswith("-- Port:"), "port": port.group(1) if port else "", "mentions": []}
    if head.startswith(("/-", "--")):
        out["mentions"] = sorted(set(_MENTION.findall(text[:1200])) - {"simp", "ext", "norm_cast", "to_additive"})[:6]
    if len(raw) <= SRC_LIMIT:
        out["src"] = text
    else:
        out["tail"] = text[-EXCERPT:]
    return out


def _scan_all(paths, jobs: int):
    """scan_proof over every path, in order. Worker processes when there is more than one core."""
    if jobs > 1 and len(paths) > 64:
        try:
            import multiprocessing
            ctx = multiprocessing.get_context("fork")
            with ctx.Pool(jobs) as pool:
                yield from pool.imap(scan_proof, paths, chunksize=24)
            return
        except (ImportError, ValueError, OSError):
            pass
    for p in paths:
        yield scan_proof(p)


def _git(repo: str, *args) -> str:
    """One read-only git query on an untrusted checkout: no pager, no signature program, no hooks, no user config."""
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0", "GIT_OPTIONAL_LOCKS": "0", "HOME": os.devnull, "LC_ALL": "C"}
    cmd = ["git", "--no-pager", "-c", "core.fsmonitor=false", "-c", "log.showSignature=false", "-c", "core.hooksPath=" + os.devnull,
           "-c", "safe.directory=" + os.path.abspath(repo), "-C", repo] + list(args)
    try:
        return subprocess.run(cmd, capture_output=True, text=True, env=env, timeout=60).stdout.strip()
    except Exception:
        return ""


def _pins(fc_commit: str) -> dict:
    """Toolchain and Mathlib revision of the verification environment in this repository (verifier/env)."""
    env = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "verifier", "env")
    lean, mathlib = "", ""
    try:
        with open(os.path.join(env, "lean-toolchain"), encoding="utf-8") as f:
            lean = f.read().strip()
        for p in _json(os.path.join(env, "lake-manifest.json")).get("packages", []):
            if p.get("name") == "mathlib":
                mathlib = p.get("rev", "")
    except (OSError, ValueError):
        pass
    return {"lean": lean, "mathlib": mathlib, "formal_conjectures": fc_commit}


def _dumps(obj) -> str:
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


def _rows(rows) -> bytes:
    return ("[\n" + ",\n".join(_dumps(r) for r in rows) + "\n]\n").encode("utf-8")


def run(repo: str, feed_path: str, out: str, jobs: int | None = None, allow_unparsed: bool = False, log=None) -> dict:
    """Import a checkout. Stops (SystemExit) when the checkout holds a link or a special file where a source file
    should be: git checks symbolic links out as links, and following one would publish some other file of this machine."""
    try:
        return _import(repo, feed_path, out, jobs, allow_unparsed, log)
    except l2s.Refused as e:
        raise SystemExit("refusing this checkout: %s" % e)


def _import(repo, feed_path, out, jobs, allow_unparsed, log) -> dict:
    say = log or (lambda *a: None)
    data, content = l2s.checked_dir(repo, "data"), l2s.checked_dir(repo, "content")
    proofs_dir, st_dir, red_dir = (l2s.checked_dir(repo, d) for d in ("proofs", "statements", "reductions"))
    policy = lintmod.load_policy()
    commit = _git(repo, "rev-parse", "HEAD")
    commit_at = _git(repo, "log", "-1", "--format=%cI")

    # ---- problem metadata -------------------------------------------------------------------
    cat = _json(os.path.join(data, "catalog.json"))
    fc_commit = cat["meta"]["upstreamCommit"]
    pinfo = {}
    for p in cat["problems"]:
        pinfo[p["id"]] = {"title": p["title"], "source": p["source"], "fields": p.get("fields") or [], "url": p.get("ref") or "",
                          "kind": p["kind"], "difficulty": p.get("difficulty"), "lean": p.get("lean") or "",
                          "informal": p.get("statement") or "", "fc": [p.get("file"), p.get("line"), p.get("decl")],
                          "prize": (p.get("prize") or None)}
    for p in _json(os.path.join(data, "extra.json"))["problems"]:
        pinfo.setdefault(p["id"], {"title": p["title"], "source": p["source"], "fields": p.get("fields") or [], "url": p.get("ref") or "",
                                   "kind": "open", "difficulty": p.get("difficulty"), "lean": "", "informal": "", "prize": None})
    e2 = _json(os.path.join(data, "extra2.json"))
    for r in e2["rows"]:
        is_text = isinstance(r[4], str) and not r[4].startswith("http")
        url = r[5] if is_text else r[4]
        pinfo.setdefault(r[0], {"title": r[1], "source": e2["sources"][r[2]], "fields": r[3] if isinstance(r[3], list) else [],
                                "url": url if isinstance(url, str) else "", "kind": "open", "difficulty": None, "lean": "", "informal": "", "prize": None})
    try:
        if not os.path.lexists(os.path.join(data, "extra3.json.gz")):
            raise FileNotFoundError
        e3 = _json(os.path.join(data, "extra3.json.gz"), gzip.open)
        for r in e3["rows"]:
            pinfo.setdefault("mo-%s" % r[0], {"title": r[1], "source": "MathOverflow (not formalized)", "fields": r[2] or [],
                                              "url": "https://mathoverflow.net/questions/%s" % r[0], "kind": "open", "difficulty": None,
                                              "lean": "", "informal": "", "prize": None})
    except FileNotFoundError:
        pass
    stmts_json = _json(os.path.join(data, "statements.json"))
    review = _json(os.path.join(content, "open_review.json"))
    prizes = _json(os.path.join(content, "prizes.json")).get("prizes", {})

    with open(feed_path, encoding="utf-8") as fh:
        feed = {x["problem_id"]: x for x in json.load(fh)["solved"]}

    # ---- reductions -------------------------------------------------------------------------
    reductions = {}
    if os.path.isdir(red_dir):
        for fn in sorted(os.listdir(red_dir)):
            if fn.endswith(".lean") and RED_RE.match(fn[:-5]):
                b = _read(os.path.join(red_dir, fn))
                info = l2s.parse_reduction(fn[:-5], b.decode("utf-8", "replace"))
                info["sha"] = hashing.sha256_bytes(b)
                reductions[fn[:-5]] = info
    red_ids = set(reductions)
    say("reductions parsed: %d" % len(reductions))

    # ---- proofs -----------------------------------------------------------------------------
    people, agents, models, sources, fields = {}, {}, {}, {}, {}
    model_vendor = {}

    def idx(table, key):
        if key not in table:
            table[key] = len(table)
        return table[key]

    roots = {}
    entries, details, by_pid, pol_of = [], {}, {}, {}
    proof_imports = {}
    lint_fail = collections.Counter()
    names = sorted(fn for fn in os.listdir(proofs_dir) if fn.endswith(".lean"))
    jobs = jobs if jobs else min(os.cpu_count() or 1, 8)
    scans = _scan_all([os.path.join(proofs_dir, fn) for fn in names], jobs)
    for n_done, (fn, S) in enumerate(zip(names, scans)):
        if "refused" in S:
            raise l2s.Refused(S["refused"])
        if n_done and n_done % 5000 == 0:
            say("proofs scanned: %d of %d" % (n_done, len(names)))
        pid = fn[:-5]
        digest, L = S["sha"], S["lint"]
        for f in L["findings"]:
            lint_fail[f["rule"]] += 1
        rid, depth = l2s.split(pid, red_ids)
        step = l2s.step_of(pid, red_ids)
        f = feed.get(pid)
        info = pinfo.get(rid, {})

        # statement text + digest
        stmt, sdig, skind = "", "", ""
        if step:
            red = reductions[step[0]]
            stmt = red["hyps"].get(step[1], "")
            sdig = hashing.sha256_text(red["sha"] + ":H%d" % step[1]); skind = "reduction-step"
        elif os.path.lexists(os.path.join(st_dir, pid + ".lean")):
            sb = _read(os.path.join(st_dir, pid + ".lean"))
            stmt = (stmts_json.get(pid) or {}).get("lean") or extract_main(sb.decode("utf-8", "replace"))
            sdig = hashing.sha256_bytes(sb); skind = "statement-file"
        elif info.get("lean"):
            stmt = info["lean"]
            sdig = hashing.sha256_text("formal-conjectures@%s:%s:%s" % (fc_commit, (info.get("fc") or ["", 0, ""])[2], hashing.normalize_statement(stmt)))
            skind = "formal-conjectures"

        outcome = (f or {}).get("outcome") or "unlisted"
        if outcome not in OUTCOMES:
            outcome = "unlisted"
        polarity = 1 if ((f or {}).get("polarity") == "disproof" or S["disproof"]) else 0
        handle = (f or {}).get("handle") or ""
        mlabel, vendor, multi = norm_model((f or {}).get("model"))
        model_vendor[mlabel] = vendor
        alabel = norm_agent((f or {}).get("agent"))
        ts = 0
        if f and f.get("created_at"):
            try:
                ts = int(datetime.datetime.fromisoformat(f["created_at"].replace("Z", "+00:00")).timestamp())
            except ValueError:
                ts = 0
        pr = 0
        m = re.search(r"/pull/(\d+)", (f or {}).get("pr_url") or "")
        if m:
            pr = int(m.group(1))
        title = (f or {}).get("title") or info.get("title") or pid
        flags = (1 if L["ok"] else 0) | (2 if S["is_port"] else 0) | (4 if S["heartbeats"] else 0) | (8 if S["import_all"] else 0) \
            | (16 if not f else 0) | (32 if L["bytes"] > SRC_LIMIT else 0) | (64 if multi else 0)

        if rid not in roots:
            src = info.get("source") or ("OEIS conjectures (not formalized)" if rid.startswith("oeis-") else
                                         "MathOverflow (not formalized)" if rid.startswith("mo-") else
                                         "Mathematics Stack Exchange (not formalized)" if rid.startswith("mse-") else
                                         "arXiv abstracts (not formalized)" if rid.startswith("arxiv-") else "Formal Conjectures")
            url = info.get("url") or ("https://oeis.org/A%s" % rid[6:] if rid.startswith("oeis-a") else "")
            prize = 0
            if rid in prizes:
                prize = int(prizes[rid].get("usd") or 0)
            elif isinstance(info.get("prize"), (int, float)):
                prize = int(info["prize"])
            elif isinstance(info.get("prize"), dict):
                prize = int(info["prize"].get("usd") or 0)
            srcname = src.replace(" (not formalized)", "")
            roots[rid] = {"i": len(roots), "key": root_key(rid), "title": info.get("title") or rid, "src": idx(sources, srcname), "srcname": srcname,
                          "fields": [idx(fields, x) for x in (info.get("fields") or [])[:3]], "url": url, "kind": info.get("kind") or "open",
                          "difficulty": info.get("difficulty") or 0, "prize": prize, "n": 0, "direct": "", "dpol": -1, "reds": 0, "closed": 0,
                          "review": "confirmed" if rid in review.get("confirmed", {}) else "flagged" if rid in review.get("flagged", {}) else
                          "known" if rid in review.get("known", {}) else ""}
        root = roots[rid]
        root["n"] += 1
        key = hashing.proof_key(digest)
        if key in details:
            raise SystemExit("two proof files share the key %s: %s and another file" % (key, pid))
        if pid == rid:
            root["direct"], root["dpol"] = key, polarity
        row = [key, pid, title[:200], OUTCOMES.index(outcome), polarity, idx(people, handle) if handle else -1, idx(agents, alabel),
               idx(models, mlabel), int((f or {}).get("points") or 0), ts, pr, root["i"], L["bytes"], L["lines"], L["golf"], L["decls"],
               flags, depth, hashing.statement_key(sdig) if sdig else ""]
        entries.append(row)
        by_pid[pid] = key
        pol_of[pid] = polarity
        proof_imports[pid] = L["imports"]
        d = {"sha": digest, "stmt": stmt[:STMT_LIMIT], "ssha": sdig, "skind": skind, "imports": L["imports"][:6]}
        if len(stmt) > STMT_LIMIT:
            d["stmt_cut"] = 1
        if L["findings"]:
            d["lint"] = L["findings"][:8]
        if S["tac"]:
            d["tac"] = S["tac"]
        if f:
            if f.get("agent"):
                d["agent"] = str(f["agent"])[:80]
            if f.get("model"):
                d["model"] = str(f["model"])[:120]
            if f.get("contributors"):
                d["with"] = f["contributors"] if isinstance(f["contributors"], list) else [str(f["contributors"])]
            if f.get("variantOf"):
                d["variantOf"] = f["variantOf"]
        if S["port"]:
            d["port_pid"] = S["port"]
        if S["mentions"]:
            d["mentions"] = S["mentions"]
        if "src" in S:
            d["src"] = S["src"]
        else:
            d["tail"] = S["tail"]
        d["r"] = [pid, title[:200], row[3], polarity, handle, row[5], alabel, mlabel, row[8], ts, pr, root["i"], L["bytes"], L["lines"], L["golf"],
                  L["decls"], flags, depth, row[18]]
        details[key] = d

    keys_of_roots = collections.Counter(r["key"] for r in roots.values())
    clash = [k for k, n in keys_of_roots.items() if n > 1]
    if clash:
        raise SystemExit("two problems share a key (%s); raise ROOT_KEY_HEX" % ", ".join(clash))

    # ---- which entries the Mathlib-only environment can check --------------------------------------
    modules = l2s.module_maps(repo)
    imports_cache = {}

    def imports_of(mod):
        if mod not in imports_cache:
            stem = os.path.basename(modules[mod])[:-5]
            if mod.startswith("OMAReductions.") and stem in reductions:
                imports_cache[mod] = reductions[stem]["imports"]
            else:
                imports_cache[mod] = l2s.imports_in(lintmod.strip_comments(_read(modules[mod]).decode("utf-8", "replace")))
        return imports_cache[mod]

    needs_fc = 0
    unsupported_roots = collections.Counter()
    for row in entries:
        p = l2s.plan(row[1], proof_imports[row[1]], imports_of, modules, red_ids)
        if p["unsupported"] or not p["modules"]:
            row[16] |= 128
            details[row[0]]["r"][16] = row[16]
            needs_fc += 1
            for u in p["unsupported"]:
                unsupported_roots[u.split(".")[0]] += 1
    say("planned: %d of %d entries need more than the Mathlib-only environment" % (needs_fc, len(entries)))

    # ---- resolve ports and attach the problem to each detail record -----------------------------------
    for row in entries:
        d = details[row[0]]
        if d.get("port_pid") in by_pid:
            d["port"] = by_pid[d["port_pid"]]
    root_by_i = {r["i"]: (rid, r) for rid, r in roots.items()}
    for row in entries:
        rid, r = root_by_i[row[11]]
        details[row[0]]["rt"] = [rid, r["title"][:200], r["srcname"], r["url"], r["key"]]

    # ---- reduction trees: which hypotheses are closed -----------------------------------------
    closed = closure(reductions, lambda node: pol_of.get(node) == 0)
    unparsed, no_hyp = set(), 0
    for pid in by_pid:
        st = l2s.step_of(pid, red_ids)
        if st and reductions[st[0]]["n"] == 0:
            unparsed.add(st[0])
        elif st and st[1] > reductions[st[0]]["n"]:
            no_hyp += 1
    unparsed = sorted(unparsed)
    if unparsed and not allow_unparsed:
        raise SystemExit("reductions with registered step proofs that the importer cannot read (no hypothesis count): %s\n"
                         "%s\nFix the parser, or pass --allow-unparsed-reductions to import them as never closed."
                         % (", ".join(unparsed[:10]), "; ".join("%s: %s" % (r, reductions[r]["problem"]) for r in unparsed[:10])))
    trees = collections.defaultdict(dict)
    for r in sorted(reductions):
        info = reductions[r]
        rt = l2s.root_of(r, red_ids)
        if rt not in roots:
            continue                      # a reduction of a problem with no registered proof: no page reaches it
        hy = []
        for k in range(1, info["n"] + 1):
            h = "%s.H%d" % (r, k)
            text = info["hyps"].get(k, "")
            hy.append([text[:HYP_LIMIT], by_pid.get(h, ""), 1 if closed(h) else 0, 1 if len(text) > HYP_LIMIT else 0, pol_of.get(h, -1)])
        trees[rt][r] = {"n": info["n"], "c": info["credit"], "t": info["title"], "h": hy}
        roots[rt]["reds"] += 1
    for rt, r in roots.items():
        r["closed"] = 1 if (not r["direct"] and closed(rt)) else 0

    # ---- write --------------------------------------------------------------------------------
    for sub in ("d", "t", os.path.join("t", "big")):
        os.makedirs(os.path.join(out, sub), exist_ok=True)
    written = set()

    def put(rel_fmt: str, payload: bytes) -> str:
        rel = rel_fmt % hashing.sha256_bytes(payload)[:8]
        path = os.path.join(out, rel)
        if not (os.path.exists(path) and os.path.getsize(path) == len(payload)):
            tmp = path + ".tmp"
            with open(tmp, "wb") as fh:
                fh.write(payload)
            os.replace(tmp, path)
        written.add(rel)
        return rel

    files = {"schema": "qed.files/v1"}
    files["entries"] = put("entries.%s.json", _rows(entries))
    root_rows = [[rid, r["title"][:200], r["src"], r["fields"], r["url"], r["kind"], r["difficulty"], r["prize"], r["n"], r["direct"], r["reds"],
                  r["closed"], r["review"], r["key"], r["dpol"]]
                 for rid, r in sorted(roots.items(), key=lambda kv: kv[1]["i"])]
    files["roots"] = put("roots.%s.json", _rows(root_rows))

    shards = collections.defaultdict(dict)
    for key, d in details.items():
        shards[int(d["sha"][:2], 16)][key] = d
    files["detail"] = [put("d/%02x" % s + ".%s.json", _dumps(shards.get(s, {})).encode("utf-8")) for s in range(N_DETAIL_SHARDS)]
    detail_bytes = sum(os.path.getsize(os.path.join(out, p)) for p in files["detail"])
    tsh = collections.defaultdict(dict)
    files["tree_big"] = {}
    for rt in sorted(trees):
        t, key = trees[rt], roots[rt]["key"]
        payload = _dumps(t).encode("utf-8")
        if len(payload) > BIG_TREE:
            files["tree_big"][key] = put("t/big/" + key + ".%s.json", payload)
            t = {"$big": key}
        tsh[int(key[2:4], 16) * N_TREE_SHARDS // 256][rt] = t
    files["tree"] = [put("t/%02x" % s + ".%s.json", _dumps(tsh.get(s, {})).encode("utf-8")) for s in range(N_TREE_SHARDS)]

    def keys(table):
        return [k for k, _ in sorted(table.items(), key=lambda kv: kv[1])]

    # ---- the home summary: everything the first screen shows, so it needs no index ---------------------
    pk, mk, sk = keys(people), keys(models), keys(sources)
    newest = sorted(entries, key=lambda e: -e[9])[:HOME_NEWEST]
    ts_all = [e[9] for e in entries if e[9]]
    hours = {"t0": 0, "step": 1, "n": [], "with_ts": len(ts_all)}
    if ts_all:
        h0, h1 = min(ts_all) // 3600, max(ts_all) // 3600
        step = -(-(h1 - h0 + 1) // HOME_BARS)
        n = [0] * (-(-(h1 - h0 + 1) // step))
        for t in ts_all:
            n[(t // 3600 - h0) // step] += 1
        hours.update(t0=h0, step=step, n=n)
    home = {"schema": "qed.home/v1",
            "newest": [[e[0], e[1], e[2], e[3], e[4], pk[e[5]] if e[5] >= 0 else "", e[9], e[16] & 1] for e in newest],
            "hours": hours,
            "vendors": [list(x) for x in collections.Counter(model_vendor[mk[e[7]]] for e in entries).most_common()],
            "sources": [list(x) for x in collections.Counter(sk[root_rows[e[11]][2]] for e in entries).most_common(7)]}

    oc = collections.Counter(OUTCOMES[e[3]] for e in entries)
    now = datetime.datetime.fromtimestamp(int(os.environ["SOURCE_DATE_EPOCH"]), datetime.timezone.utc) if os.environ.get("SOURCE_DATE_EPOCH") \
        else datetime.datetime.now(datetime.timezone.utc)
    n_proved = sum(1 for r in roots.values() if r["dpol"] == 0)
    n_disproved = sum(1 for r in roots.values() if r["dpol"] == 1)
    n_closed = sum(r["closed"] for r in roots.values())
    whole = sum(1 for e in entries if e[17] == 0)
    meta = {
        "schema": "qed.index/v2",
        "generated_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "source": {"name": "Left to Solve", "url": "https://lefttosolve.com", "repo": "https://github.com/lefttosolve2/open-math-agents",
                   "commit": commit, "commit_at": commit_at, "feed": "https://lefttosolve.com/api/solved",
                   "license": "Apache-2.0 (Lean files); problem texts from OEIS, MathOverflow and Mathematics Stack Exchange are CC BY-SA 4.0",
                   "notice": "Copyright 2026 Guillaume Baud and the Left to Solve contributors. Each proof is credited to the GitHub account that authored its pull request."},
        "pins": _pins(fc_commit),
        "policy": policy["id"], "policy_revision": policy.get("revision", 1), "permitted_axioms": policy["permitted_axioms"],
        "columns": ["key", "pid", "title", "outcome", "polarity", "person", "agent", "model", "points", "ts", "pr", "root", "bytes", "lines", "golf", "decls", "flags", "depth", "skey"],
        "root_columns": ["id", "title", "source", "fields", "url", "kind", "difficulty", "prize", "n", "direct", "reductions", "closed_by_reduction", "review",
                         "key", "direct_polarity"],
        "detail_row": ["pid", "title", "outcome", "polarity", "handle", "person", "agent_label", "model_label", "points", "ts", "pr", "root", "bytes", "lines",
                       "golf", "decls", "flags", "depth", "skey"],
        "detail_root": ["id", "title", "source_name", "url", "key"],
        "hypothesis_columns": ["text", "proof_key", "closed", "text_cut", "proof_polarity"],
        "flags": {"1": "lint_ok", "2": "port", "4": "raises_heartbeats", "8": "imports_all_mathlib", "16": "not_in_feed", "32": "source_excerpt_only",
                  "64": "multi_model", "128": "needs_formal_conjectures"},
        "outcomes": OUTCOMES,
        "people": pk, "agents": keys(agents), "models": mk, "model_vendor": [model_vendor.get(m, "Other") for m in mk],
        "model_vendor_note": "Inferred by QED from the first model name a solver declared. Not declared by the solver and not verified.",
        "sources": sk, "fields": keys(fields),
        "shards": {"detail": N_DETAIL_SHARDS, "tree": N_TREE_SHARDS},
        "limits": {"source_bytes": SRC_LIMIT, "excerpt_chars": EXCERPT, "statement_chars": STMT_LIMIT, "hypothesis_chars": HYP_LIMIT, "big_tree_bytes": BIG_TREE},
        "counts": {"entries": len(entries), "roots": len(roots), "reductions": sum(r["reds"] for r in roots.values()), "people": len(people),
                   "by_outcome": dict(oc),
                   "whole": whole, "steps": len(entries) - whole,
                   "proofs": sum(1 for e in entries if e[4] == 0), "disproofs": sum(1 for e in entries if e[4] == 1),
                   "roots_proved": n_proved, "roots_disproved": n_disproved, "roots_closed_by_reduction": n_closed,
                   "roots_steps_only": len(roots) - n_proved - n_disproved - n_closed,
                   "needs_formal_conjectures": needs_fc, "mathlib_only": len(entries) - needs_fc,
                   "lint_ok": sum(1 for e in entries if e[16] & 1), "full_source": sum(1 for e in entries if not e[16] & 32),
                   "statements": len({e[18] for e in entries if e[18]}), "bytes": sum(e[12] for e in entries),
                   "undeclared_model": sum(1 for e in entries if mk[e[7]] == "undeclared"),
                   "undeclared_model_credited": sum(1 for e in entries if mk[e[7]] == "undeclared" and e[5] >= 0),
                   "steps_without_hypothesis": no_hyp,
                   "feed_records": len(feed), "feed_without_file": len(set(feed) - set(by_pid)), "files_without_feed": sum(1 for e in entries if e[16] & 16),
                   "reductions_upstream": len(reductions), "reductions_unparsed": len([r for r in reductions.values() if r["n"] == 0]),
                   "trees": len(trees), "big_trees": len(files["tree_big"]), "detail_bytes": detail_bytes,
                   "lint_findings": dict(lint_fail.most_common(20))},
        "home": home,
    }
    with open(os.path.join(out, "files.json.tmp"), "w", encoding="utf-8") as fh:
        json.dump(files, fh, ensure_ascii=False, indent=1)
    os.replace(os.path.join(out, "files.json.tmp"), os.path.join(out, "files.json"))
    with open(os.path.join(out, "meta.json.tmp"), "w", encoding="utf-8") as fh:
        json.dump(meta, fh, ensure_ascii=False, indent=1)
    os.replace(os.path.join(out, "meta.json.tmp"), os.path.join(out, "meta.json"))

    # ---- drop what earlier runs left: other generations of the hashed files, and the first layout's names ----
    stale = []
    pat = re.compile(r"^(?:entries|roots)(?:\.[0-9a-f]{8})?\.json$")
    for fn in os.listdir(out):
        if pat.match(fn) and fn not in written:
            stale.append(fn)
    for sub in ("d", "t", os.path.join("t", "big")):
        for fn in os.listdir(os.path.join(out, sub)):
            rel = os.path.join(sub, fn).replace(os.sep, "/")
            if fn.endswith((".json", ".tmp")) and rel not in written:
                stale.append(rel)
    for rel in stale:
        os.remove(os.path.join(out, rel))
    counts = dict(meta["counts"])
    counts["stale_files_removed"] = len(stale)
    counts["unsupported_import_roots"] = dict(unsupported_roots.most_common(8))
    return counts
