#!/usr/bin/env python3
"""End-to-end tests of the QED site against a mock of the Claude artifact host (mock-claude.js).

  python3 -I tests/e2e/run_e2e.py [--only SUBSTRING] [--shots DIR] [--list]

Starts its own http.server for ../../site on a free port, drives /usr/bin/google-chrome through
Playwright for Python, prints one PASS/FAIL line per case and exits non-zero if any case fails.
Nothing here modifies the site. The data files are only read.
"""
import argparse, csv, datetime, functools, hashlib, http.server, io, json, math, os, re, sys, threading, time, traceback, unicodedata

from playwright.sync_api import sync_playwright

HERE = os.path.dirname(os.path.abspath(__file__))
SITE = os.path.abspath(os.path.join(HERE, "..", "..", "site"))
MOCK = os.path.join(HERE, "mock-claude.js")
CHROME = "/usr/bin/google-chrome"

# ---------------------------------------------------------------------------------------------
# data, read directly (the "direct computation" side of every consistency check)
# ---------------------------------------------------------------------------------------------
def _site(rel):
    with open(os.path.join(SITE, rel), encoding="utf-8") as f:
        return json.load(f)


def _boot():
    with open(os.path.join(SITE, "js", "boot.js"), encoding="utf-8") as f:
        t = f.read()
    return json.loads(t[t.index("{"):t.rindex("}") + 1])


def sha(s):
    return hashlib.sha256(s.encode("utf-8")).hexdigest()


BOOT = _boot()
MAN = BOOT["manifest"]          # every data file is named here; names carry a content hash
META = BOOT["meta"]
E, R = _site(MAN["files"]["entries"]), _site(MAN["files"]["roots"])
ATT = _site(MAN["files"]["attestations"])
KEY, PID, TITLE, OUT, POL, PER, AG, MOD, PTS, TS, PR, ROOT, BYTES, LINES, GOLF, DECLS, FLAGS, DEPTH, SKEY = range(19)
R_ID, R_TITLE, R_SRC, R_FIELDS, R_URL, R_KIND, R_DIFF, R_PRIZE, R_N, R_DIRECT, R_REDS, R_CLOSED, R_REVIEW, R_KEY, R_DPOL = range(15)
PEOPLE, AGENTS, MODELS, SOURCES, OUTCOMES = META["people"], META["agents"], META["models"], META["sources"], META["outcomes"]
BYKEY = {e[KEY]: e for e in E}
RKEY = [r[R_KEY] for r in R]    # route of a problem: #r-<first 10 hex of the SHA-256 of its id>
RIDX = {k: i for i, k in enumerate(RKEY)}
R_ABSENT = next(k for k in ("r-%010x" % n for n in range(0xfffffffff0, 0xffffffffff)) if k not in RIDX)      # well-formed, names no problem


def ukey(i):
    """Route of a solver: #u-<github handle>."""
    return "u-" + PEOPLE[i]
PASSED = {a["entry"] for a in ATT["runs"] if a["result"] == "pass"}
LEVEL = {}
for a in ATT["runs"]:
    if a["result"] == "pass":
        LEVEL[a["entry"]] = max(LEVEL.get(a["entry"], 1), int(a["level"][1:]))
K_PLAIN = next(e[KEY] for e in E if e[KEY] not in PASSED and not e[FLAGS] & 32 and e[PER] >= 0)
K_PLAIN2 = [e[KEY] for e in E if e[KEY] not in PASSED and not e[FLAGS] & 32 and e[PER] >= 0][5]
K_ATT = ATT["runs"][0]["entry"]
K_BIG = next(e[KEY] for e in E if e[FLAGS] & 32)
PAGE = 50


def person(i):
    return PEOPLE[i] if i >= 0 else ""


def fold(s):
    """What the page's search does to both sides: accents off (NFD, combining marks removed), then lower case."""
    return re.sub("[\u0300-\u036f]", "", unicodedata.normalize("NFD", s)).lower()


def terms_of(q):
    """Search terms as the page reads them: `@handle` means `handle`."""
    return fold(q.replace("@", " ")).split()


def hay(e):
    return fold(e[TITLE] + " " + e[PID] + " " + person(e[PER]) + " " + e[KEY] + " " + MODELS[e[MOD]])


HAY = [hay(e) for e in E]


def search(q):
    terms = terms_of(q)
    return [i for i in range(len(E)) if all(t in HAY[i] for t in terms)]


def order_new(idx):
    return sorted(idx, key=lambda i: -E[i][TS])


def detail_path(key):
    return MAN["detail"]["names"][int(key[2:4], 16)]


def detail(key):
    return _site(detail_path(key)).get(key)


def tree_of(rid):
    """The reduction tree of a problem id, read the way the page reads it (shard, or its own file when large)."""
    n = int(sha(rid)[:2], 16) * len(MAN["tree"]["names"]) // 256
    t = _site(MAN["tree"]["names"][n]).get(rid)
    if isinstance(t, dict) and isinstance(t.get("$big"), str):
        t = _site(MAN["tree"]["big"][t["$big"]])
    return t


def tree_files():
    return [os.path.join(SITE, n) for n in MAN["tree"]["names"]]


def sid_of(statement, proof):
    """Submission id: both digests, so one proof sent against two statements is two submissions."""
    return "x-" + sha(sha(statement) + "\n" + sha(proof))[:12]


def verdict(uid, statement, proof, **kw):
    """A verdict document as the verifier writes it: it names the author and both digests."""
    d = {"uid": uid, "ssha": sha(statement), "psha": sha(proof)}; d.update(kw)
    return d


def nested_root():
    """Index of a small problem whose reduction tree has a reduction under a hypothesis."""
    ids = {r[R_ID]: i for i, r in enumerate(R)}
    for p in tree_files():
        with open(p, encoding="utf-8") as f:
            for root, t in json.load(f).items():
                if root in ids and "$big" not in t and R[ids[root]][R_REDS] <= 6 and any(re.search(r"\.R\d+\.H\d+\.R\d+$", rk) for rk in t):
                    return ids[root]
    return None


STATEMENT = "import Mathlib\nnamespace QED.Statement\ntheorem main : ∀ n : ℕ, n + 0 = n := by sorry\nend QED.Statement\n"
STATEMENT2 = "import Mathlib\nnamespace QED.Statement\ntheorem main : ∀ n : ℕ, n = n + 1 := by sorry\nend QED.Statement\n"
PROOF_OK = "import QedStatement\ntheorem QED.solution : type_of% @QED.Statement.main := by\n  intro n; simp\n"
PROOF_SORRY = "import QedStatement\ntheorem QED.solution : type_of% @QED.Statement.main := by\n  intro n; sorry\n"

# ---------------------------------------------------------------------------------------------
# local server
# ---------------------------------------------------------------------------------------------
SLOW = {}        # path suffix -> seconds to wait before answering (set by a case, cleared after it)


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        for suffix, secs in list(SLOW.items()):
            if self.path.split("?")[0].endswith(suffix):
                time.sleep(secs)
        try:
            super().do_GET()
        except (BrokenPipeError, ConnectionResetError):
            pass


def start_server():
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Handler, directory=SITE))
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, "http://127.0.0.1:%d" % srv.server_address[1]


# ---------------------------------------------------------------------------------------------
# harness
# ---------------------------------------------------------------------------------------------
CASES = []
XFAIL = {}          # case name -> "<finding id>: reason". Such a case may fail without failing the suite; it is listed at the end.
VIOLATIONS = {}     # case name -> host-contract violations the mock recorded
EXTERNAL = {}       # case name -> requests that left the page's own origin


def case(name, xfail=None):
    def deco(fn):
        CASES.append((name, fn))
        if xfail:
            XFAIL[name] = xfail
        return fn
    return deco


def check(cond, msg):
    if not cond:
        raise AssertionError(msg)


def eq(got, want, what):
    if got != want:
        raise AssertionError("%s: got %r, expected %r" % (what, got, want))


class T:
    def __init__(self, browser, base, name):
        self.browser, self.base, self.name = browser, base, name
        self.ctxs, self.pages, self.errors, self.allow_errors = [], [], [], False

    def open(self, mock=None, hash="", loaded=True, viewport=(1280, 900), init=None, block=None):
        ctx = self.browser.new_context(viewport={"width": viewport[0], "height": viewport[1]})
        self.ctxs.append(ctx)
        ctx.route(re.compile(r"^https://fonts\.(googleapis|gstatic)\.com/"), lambda r: r.fulfill(status=200, content_type="text/css", body=""))
        if block:
            ctx.route(re.compile(block), lambda r: r.abort())
        page = ctx.new_page()
        page.on("pageerror", lambda e: self.errors.append("pageerror: %s" % e))
        page.on("console", lambda m: self.errors.append("console.error: %s" % m.text) if m.type == "error" else None)
        page.on("request", lambda rq: EXTERNAL.setdefault(self.name, set()).add(rq.url.split("?")[0][:80]) if not rq.url.startswith((self.base, "data:", "blob:", "about:")) else None)
        if mock is not None:
            cfg = {"latencyMs": 5}; cfg.update(mock)
            page.add_init_script("window.__MOCK = %s;" % json.dumps(cfg))
            page.add_init_script(path=MOCK)
        if init:
            page.add_init_script(init)
        page.goto(self.base + "/index.html" + ("#" + hash if hash else ""))
        if loaded:
            page.wait_for_function("window.Q && window.Q.loaded", timeout=30000)
            self.settle(page)
        self.pages.append(page)
        return page

    def settle(self, page, extra=380):
        page.evaluate("() => (window.__MOCK && window.__MOCK.idle) ? window.__MOCK.idle() : null")
        page.wait_for_timeout(extra)

    def go(self, page, h, wait=250):
        page.evaluate("h => { location.hash = h; }", h)
        page.wait_for_timeout(wait)

    def clear_toast(self, page):
        page.evaluate("() => { const e = document.getElementById('toast'); if (e) { e.hidden = true; e.textContent = ''; } }")

    def toast(self, page, text, timeout=4000):
        try:
            page.wait_for_function("t => { const e = document.getElementById('toast'); return !!e && !e.hidden && e.textContent.indexOf(t) >= 0; }", arg=text, timeout=timeout)
        except Exception:
            cur = page.evaluate("() => { const e = document.getElementById('toast'); return e ? (e.hidden ? '(hidden) ' : '') + e.textContent : '(no toast)'; }")
            raise AssertionError("expected a toast containing %r, got %r" % (text, cur))
        return page.evaluate("() => document.getElementById('toast').textContent")

    def any_toast(self, page, timeout=4000):
        page.wait_for_function("() => { const e = document.getElementById('toast'); return !!e && !e.hidden && e.textContent.length > 0; }", timeout=timeout)
        return page.evaluate("() => document.getElementById('toast').textContent")

    def dump(self, page):
        return page.evaluate("() => window.__MOCK.dump()")

    def admin_set(self, page, path, data):
        page.evaluate("([p, d]) => window.__MOCK.adminSet(p, d)", [path, data])
        self.settle(page)

    def finish(self):
        for page in self.pages:
            try:
                v = page.evaluate("() => window.__MOCK ? window.__MOCK.violations : []")
                if v:
                    VIOLATIONS.setdefault(self.name, []).extend(v)
            except Exception:
                pass

    def close(self):
        for c in self.ctxs:
            try:
                c.close()
            except Exception:
                pass


ACTIVE = "() => { const a = document.activeElement; return a ? {tag: a.tagName, id: a.id || '', act: a.getAttribute('data-act') || '', inView: !!a.closest('#view'), value: a.value === undefined ? null : a.value, start: a.selectionStart === undefined ? null : a.selectionStart} : null; }"
VIEW = "() => document.getElementById('view').innerText"
HEAD = {"home": "A proof checked once", "registry": "Registry", "problems": "Problems", "people": "People and models", "verify": "Verification",
        "submit": "Submit a proof", "plans": "Plans", "api": "API and data", "about": "About QED"}


def reg_count(page):
    return int(re.sub(r"[^0-9]", "", page.inner_text("#reg-results .hd b.num")) or "0")


def reg_keys(page):
    return page.eval_on_selector_all("#reg-results tbody tr[data-go]", "els => els.map(e => e.getAttribute('data-go'))")


def marks_label(page, sel="#view header .hm"):
    return page.get_attribute(sel, "aria-label")


# ---------------------------------------------------------------------------------------------
# A. static mode
# ---------------------------------------------------------------------------------------------
@case("static: every view renders without window.claude and without errors")
def _(t):
    p = t.open()
    eq(p.evaluate("typeof window.claude"), "undefined", "window.claude in static mode")
    eq(p.inner_text("#who"), "Static view", "session label")
    for h, head in HEAD.items():
        t.go(p, h)
        check(head in p.evaluate(VIEW), "view #%s does not show its heading %r" % (h, head))
    for h in (K_PLAIN, K_ATT, K_BIG, RKEY[0], ukey(0)):
        t.go(p, h, 500)
        txt = p.evaluate(VIEW)
        check("failed to render" not in txt and "Loading" not in txt, "view #%s is stuck or failed: %r" % (h, txt[:120]))
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("static: read-only hints are shown and write controls answer with a clear message")
def _(t):
    p = t.open(hash="submit")
    check("Live features need you to be signed in to Claude." in p.evaluate(VIEW), "Submit page shows no read-only hint")
    p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK)
    p.click("form[data-submit=submitProof] button[type=submit]")
    t.toast(p, "signed in to Claude")
    t.go(p, K_PLAIN, 500)
    check("Live features need you to be signed in to Claude." in p.inner_text("form[data-submit=flag]"), "report form shows no read-only hint")
    check(p.locator("[data-act=ask]").count() == 0, "Ask Claude panel is offered without the sample capability")
    t.clear_toast(p); p.click("[data-act=reqVerify]"); t.toast(p, "Sign in to Claude")
    check(p.is_enabled("[data-act=reqVerify]"), "Request button stays disabled after the refusal")
    t.clear_toast(p); p.click("[data-act=star]"); t.toast(p, "Sign in to Claude to keep stars.")
    t.clear_toast(p); p.fill("#flag-note", "evidence"); p.click("form[data-submit=flag] button[type=submit]"); t.toast(p, "Sign in to Claude")
    t.go(p, "plans"); t.clear_toast(p); p.click("button[data-plan=Pro]"); t.toast(p, "signed in to Claude")
    t.go(p, "registry")
    check(p.locator("[data-act=regExport]").count() == 0, "Export CSV is offered without the downloads capability")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("static: registry search, entry detail, tree and copy work read-only")
def _(t):
    p = t.open(hash="registry")
    p.fill("#reg-q", "collatz"); p.wait_for_timeout(300)
    eq(reg_count(p), len(search("collatz")), "search count for collatz")
    key = reg_keys(p)[0]
    p.click("#reg-results tbody tr[data-go] a.t-title >> nth=0"); p.wait_for_timeout(500)
    eq(p.evaluate("location.hash"), "#" + key, "row link target")
    d = detail(key)
    eq(p.text_content("#e-src-pre"), d.get("src") or d.get("tail"), "proof text on the entry page")
    if d.get("stmt"):
        eq(p.text_content("#e-stmt pre.lean"), d["stmt"], "statement text on the entry page")
    check(d["sha"] in p.inner_text("#e-sha"), "full sha256 not shown")
    t.clear_toast(p); p.click("button[data-from=e-bib]"); msg = t.any_toast(p)
    check(msg in ("Copied", "Copy was blocked. Select the text and copy it."), "copy gave an unexpected message %r" % msg)
    check(not t.errors, "console errors: %r" % t.errors[:3])


# ---------------------------------------------------------------------------------------------
# B. owner and contributor flows
# ---------------------------------------------------------------------------------------------
def role_cfg(role):
    return {"role": role, "uid": {"owner": "u-owner", "interact": "u-contrib", "admin": "u-editor", "view": "u-viewer"}.get(role, "u-x")}


def for_roles(name, roles=("owner", "interact")):
    def deco(fn):
        for role in roles:
            CASES.append(("%s: %s" % ("contributor" if role == "interact" else role, name), functools.partial(fn, role=role)))
        return fn
    return deco


@for_roles("request re-verification: button state, entry note, queue on Verification, one write")
def _(t, role):
    cfg = role_cfg(role); uid = cfg["uid"]
    p = t.open(cfg, hash=K_PLAIN)
    eq(p.inner_text("#who"), "Owner" if role == "owner" else "Signed in", "session label")
    for _i in range(4):
        p.evaluate("() => window.Q.rerender()")     # a handler bound twice would write twice below
    p.wait_for_timeout(200)
    b = p.locator("[data-act=reqVerify]")
    eq(b.inner_text(), "Request re-verification", "button label before"); check(b.is_enabled(), "button disabled before any request")
    b.click(); t.toast(p, "Added to the re-verification queue"); t.settle(p)
    b = p.locator("[data-act=reqVerify]")
    eq(b.inner_text(), "Re-verification requested", "button label after"); check(not b.is_enabled(), "button still enabled after the request")
    check("1 request in the queue for this entry." in p.evaluate(VIEW), "entry does not say one request is queued")
    doc = t.dump(p).get("requests/" + uid)
    check(doc and K_PLAIN in doc.get("items", {}), "requests/%s has no item for the entry: %r" % (uid, doc))
    eq(doc["items"][K_PLAIN].get("pid"), BYKEY[K_PLAIN][PID], "pid stored with the request")
    writes = [w for w in p.evaluate("() => window.__MOCK.writes") if w["path"] == "requests/" + uid]
    eq(len(writes), 1, "number of writes to requests/%s" % uid)
    t.go(p, "verify")
    sec = p.locator("section.panel", has=p.locator("h2", has_text="Re-verification queue"))
    check("1 waiting" in sec.inner_text(), "queue header does not say 1 waiting: %r" % sec.inner_text()[:80])
    row = sec.locator("tr[data-go='%s']" % K_PLAIN)
    eq(row.count(), 1, "queue rows for the entry"); check(BYKEY[K_PLAIN][TITLE] in row.inner_text(), "queue row lacks the title")
    row.click(); p.wait_for_timeout(300); eq(p.evaluate("location.hash"), "#" + K_PLAIN, "queue row target")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("star and unstar an entry")
def _(t, role):
    cfg = role_cfg(role); uid = cfg["uid"]
    p = t.open(cfg, hash=K_PLAIN)
    b = p.locator("[data-act=star]")
    eq((b.inner_text(), b.get_attribute("aria-pressed")), ("Star", "false"), "star button before")
    b.click(); t.settle(p)
    b = p.locator("[data-act=star]")
    eq((b.inner_text(), b.get_attribute("aria-pressed")), ("Starred", "true"), "star button after starring")
    check(K_PLAIN in (t.dump(p).get("data/users/%s/profile" % uid) or {}).get("stars", {}), "star not stored under data/users/%s/profile" % uid)
    b.click(); t.settle(p)
    b = p.locator("[data-act=star]")
    eq((b.inner_text(), b.get_attribute("aria-pressed")), ("Star", "false"), "star button after unstarring")
    check(K_PLAIN not in (t.dump(p).get("data/users/%s/profile" % uid) or {}).get("stars", {}), "star still stored after unstarring")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("file a report with the Send button and see it listed")
def _(t, role):
    cfg = role_cfg(role); uid = cfg["uid"]
    p = t.open(cfg, hash=K_PLAIN)
    p.select_option("#flag-kind", label="Already known"); p.fill("#flag-note", "See Theorem 2 of the 1987 paper")
    p.click("form[data-submit=flag] button[type=submit]"); t.toast(p, "Report recorded"); t.settle(p)
    item = (t.dump(p).get("flags/" + uid) or {}).get("items", {}).get(K_PLAIN)
    check(item and item.get("kind") == "Already known" and item.get("note") == "See Theorem 2 of the 1987 paper", "flags/%s item wrong: %r" % (uid, item))
    sec = p.locator("section.panel", has=p.locator("h2", has_text="Reports"))
    txt = sec.inner_text()
    check("Already known" in sec.locator("p.note").first.inner_text() and "See Theorem 2 of the 1987 paper" in txt, "report not listed: %r" % txt[:160])
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("submit: lint blocks a proof that contains sorry and nothing is stored")
def _(t, role):
    cfg = role_cfg(role)
    p = t.open(cfg, hash="submit")
    p.fill("#s-title", "Zero is a right identity"); p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_SORRY); p.wait_for_timeout(500)
    chk = p.inner_text("#sub-check")
    check("1 finding" in chk and "sorry" in chk and "line 3" in chk, "lint panel does not report sorry on line 3: %r" % chk[:200])
    p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "Fix the lint findings first"); t.settle(p)
    eq(t.dump(p), {}, "store after a blocked submission")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("submit: clean proof is stored, listed as Queued, and a verdict document changes its status")
def _(t, role):
    cfg = role_cfg(role); uid = cfg["uid"]
    p = t.open(cfg, hash="submit")
    p.fill("#s-title", "Zero is a right identity"); p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK)
    p.fill("#s-agent", "manual"); p.fill("#s-model", "none"); p.wait_for_timeout(500)
    chk = p.inner_text("#sub-check")
    check("Clean" in chk and "p-" + sha(PROOF_OK)[:12] in chk and "s-" + sha(STATEMENT)[:12] in chk, "check panel wrong: %r" % chk[:240])
    sid = sid_of(STATEMENT, PROOF_OK)
    p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "Submitted as " + sid); t.settle(p)
    d = t.dump(p)
    eq(d.get("submissions/%s/files/%s" % (uid, sid)), {"statement": STATEMENT, "proof": PROOF_OK}, "file document")
    item = (d.get("submissions/" + uid) or {}).get("items", {}).get(sid)
    check(item is not None, "submissions/%s has no item %s" % (uid, sid))
    eq((item.get("title"), item.get("psha"), item.get("ssha"), item.get("lint_ok"), item.get("status")), ("Zero is a right identity", sha(PROOF_OK), sha(STATEMENT), True, "queued"), "stored item")
    row = p.locator("#sub-lists tr", has=p.locator("text=" + sid))
    eq(row.count(), 1, "rows for the submission"); txt = row.inner_text()
    check("Zero is a right identity" in txt and "Queued" in txt and "You" in txt and "Clean" in txt, "row wrong: %r" % txt)
    t.admin_set(p, "verdicts/" + sid, verdict(uid, STATEMENT, PROOF_OK, result="pass", level="A2", at="2026-11-29T16:00:00Z"))
    txt = p.locator("#sub-lists tr", has=p.locator("text=" + sid)).inner_text()
    check("Pass A2" in txt and "Queued" not in txt, "row after a pass verdict: %r" % txt)
    t.admin_set(p, "verdicts/" + sid, verdict(uid, STATEMENT, PROOF_OK, result="fail", reason="statement mismatch"))
    txt = p.locator("#sub-lists tr", has=p.locator("text=" + sid)).inner_text()
    check("Fail" in txt and "statement mismatch" in txt, "row after a fail verdict: %r" % txt)
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("sealed claim then reveal: commitment, private text, public record")
def _(t, role):
    cfg = role_cfg(role); uid = cfg["uid"]
    p = t.open(cfg, hash="submit")
    p.fill("#s-title", "Sealed result"); p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK)
    p.select_option("#s-mode", "sealed")
    p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "Claim sealed"); t.settle(p)
    d = t.dump(p)
    claims = (d.get("claims/" + uid) or {}).get("items", {})
    eq(len(claims), 1, "number of public claims"); cid, claim = next(iter(claims.items()))
    sealed = d.get("data/users/%s/profile/sealed/%s" % (uid, cid))
    check(sealed is not None, "private text is not under data/users/%s/profile/sealed/%s; store has %r" % (uid, cid, sorted(d)))
    eq((sealed.get("statement"), sealed.get("proof")), (STATEMENT, PROOF_OK), "private text")
    want = sha(sealed["salt"] + "\n" + sha(STATEMENT) + "\n" + sha(PROOF_OK))
    eq(claim.get("commit"), want, "commitment"); eq(cid, "c-" + want[:12], "claim id"); eq(claim.get("revealed"), False, "revealed flag")
    public = json.dumps({k: v for k, v in d.items() if not k.startswith("data/users/")})
    check("theorem" not in public and sealed["salt"] not in public, "the sealed text or salt leaked into a public document")
    check(not any(k.startswith("submissions/") for k in d), "a sealed claim created a public submission")
    row = p.locator("#sub-lists tr", has=p.locator("text=" + want))
    txt = row.inner_text(); check("Sealed" in txt and "You" in txt, "claim row wrong: %r" % txt)
    row.locator("[data-act=reveal]").click(); t.toast(p, "Revealed and queued"); t.settle(p)
    d = t.dump(p); sid = sid_of(STATEMENT, PROOF_OK)
    claim = d["claims/" + uid]["items"][cid]
    eq((claim.get("revealed"), claim.get("sid"), claim.get("salt"), claim.get("commit")), (True, sid, sealed["salt"], want), "claim after reveal")
    files = d.get("submissions/%s/files/%s" % (uid, sid))
    eq(files, {"statement": STATEMENT, "proof": PROOF_OK}, "revealed file document")
    eq(sha(claim["salt"] + "\n" + sha(files["statement"]) + "\n" + sha(files["proof"])), claim["commit"], "commitment recomputed from public data")
    eq(d["submissions/" + uid]["items"][sid].get("claim"), cid, "submission points at its claim")
    txt = p.inner_text("#sub-lists")
    check("Revealed" in txt and sid in txt and "Sealed result" in txt, "lists after reveal: %r" % txt[:300])
    p.wait_for_timeout(400)
    crow = p.locator("#sub-lists tr", has=p.locator("text=" + want)).inner_text()
    check("hash to this commitment" in crow, "the page did not check the revealed files against the commitment: %r" % crow)
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("join a waitlist")
def _(t, role):
    cfg = role_cfg(role); uid = cfg["uid"]
    p = t.open(cfg, hash="plans")
    p.click("button[data-plan=Pro]"); t.toast(p, "You are on the Pro list"); t.settle(p)
    t.clear_toast(p); p.click("button[data-plan=Sponsor]"); t.toast(p, "You are on the Sponsor list"); t.settle(p)
    plans = (t.dump(p).get("waitlist/" + uid) or {}).get("plans", {})
    eq(sorted(plans), ["Pro", "Sponsor"], "plans stored under waitlist/%s" % uid)
    check(not t.errors, "console errors: %r" % t.errors[:3])


def csv_expected(i):
    e = E[i]
    return [e[KEY], e[PID], e[TITLE], OUTCOMES[e[OUT]], "disproof" if e[POL] else "proof", person(e[PER]), AGENTS[e[AG]], MODELS[e[MOD]], str(e[PTS]),
            datetime.datetime.fromtimestamp(e[TS], datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z") if e[TS] else "", str(e[PR]) if e[PR] else "",
            str(e[BYTES]), str(e[GOLF]), "A%d" % LEVEL.get(e[KEY], 1), e[SKEY]]


@for_roles("CSV export: filtered and full content match entries.json")
def _(t, role):
    p = t.open(role_cfg(role), hash="registry")
    p.fill("#reg-q", "collatz"); p.wait_for_timeout(300)
    want = order_new(search("collatz"))
    p.click("[data-act=regExport]"); t.toast(p, "Saved %s rows" % format(len(want), ","))
    saved = p.evaluate("() => window.__MOCK.saved")
    eq((len(saved), saved[0]["filename"]), (1, "qed-registry.csv"), "saved files")
    check(saved[0]["data"].startswith("\ufeff"), "the CSV does not start with a byte-order mark")
    rows = list(csv.reader(io.StringIO(saved[0]["data"].lstrip("\ufeff"), newline="")))
    eq(rows[0], "entry,problem_id,title,status,polarity,solver,agent,model_declared,points,merged_utc,pull_request,bytes,length,assurance,statement".split(","), "header")
    eq(len(rows) - 1, len(want), "row count")
    for n, i in enumerate(want):
        eq(rows[n + 1], csv_expected(i), "CSV row %d" % (n + 1))
    p.click("[data-act=regReset]"); p.wait_for_timeout(300); t.clear_toast(p)
    p.click("[data-act=regExport]"); t.toast(p, "Saved %s rows" % format(len(E), ","))
    rows = list(csv.reader(io.StringIO(p.evaluate("() => window.__MOCK.saved[1].data").lstrip("\ufeff"), newline="")))
    eq(len(rows) - 1, len(E), "full export row count")
    bad = [r for r in rows[1:] if len(r) != 15]
    check(not bad, "%d rows do not have 15 columns, first: %r" % (len(bad), bad[:1]))
    got = {r[0]: r for r in rows[1:]}
    for i in range(0, len(E), 97):
        eq(got[E[i][KEY]], csv_expected(i), "full export row for %s" % E[i][KEY])
    check(not t.errors, "console errors: %r" % t.errors[:3])


@for_roles("Ask Claude streams its answer into the entry page")
def _(t, role):
    cfg = role_cfg(role); cfg.update(sampleChunkMs=40)
    p = t.open(cfg, hash=K_PLAIN)
    final = p.evaluate("() => window.__MOCK.sampleText")
    check(p.is_hidden("#e-ask"), "answer box visible before asking")
    p.click("[data-act=ask][data-mode=explain]")
    seen = set()
    for _i in range(40):
        seen.add(p.evaluate("() => document.getElementById('e-ask') ? document.getElementById('e-ask').textContent : null"))
        if final in seen:
            break
        p.wait_for_timeout(60)
    check(final in seen, "final answer never shown; last text %r" % sorted(seen, key=lambda s: len(s or ""))[-1])
    check(len(seen) >= 4, "answer did not stream: only %d distinct states" % len(seen))
    check(p.is_visible("#e-ask"), "answer box hidden")
    call = p.evaluate("() => window.__MOCK.sampleCalls[0]")
    d = detail(K_PLAIN)
    check(BYKEY[K_PLAIN][TITLE] in call["input"] and (d.get("stmt") or "") in call["input"] and (d.get("src") or d.get("tail"))[:200] in call["input"], "prompt lacks title, statement or proof")
    check(call["userActive"], "sample() was not called from a user gesture")
    p.click("[data-act=ask][data-mode=fidelity]"); p.wait_for_timeout(300)
    eq(p.evaluate("() => window.__MOCK.sampleCalls.length"), 2, "sample calls after the second button")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("Ask Claude: rate limit, not granted and truncation are reported in words")
def _(t):
    for fail, msg in (("rate_limited", "rate-limited"), ("not_granted", "not enabled")):
        cfg = role_cfg("owner"); cfg.update(sampleFail=fail)
        p = t.open(cfg, hash=K_PLAIN)
        p.click("[data-act=ask][data-mode=explain]"); p.wait_for_timeout(400)
        check(msg in p.inner_text("#e-ask"), "%s: got %r" % (fail, p.inner_text("#e-ask")))
    cfg = role_cfg("owner"); cfg.update(sampleTruncated=True, sampleChunkMs=1)
    p = t.open(cfg, hash=K_PLAIN)
    p.click("[data-act=ask][data-mode=explain]"); p.wait_for_timeout(900)
    check("[cut short]" in p.inner_text("#e-ask"), "truncation not marked: %r" % p.inner_text("#e-ask")[-40:])


# ---------------------------------------------------------------------------------------------
# C. view role and signed-out visitors
# ---------------------------------------------------------------------------------------------
def refused(t, p, expect):
    """Press every write control; each must answer with `expect` in a toast."""
    t.go(p, K_PLAIN, 500)
    t.clear_toast(p); p.click("[data-act=reqVerify]"); t.toast(p, expect["request"]); p.wait_for_timeout(100)
    check(p.is_enabled("[data-act=reqVerify]"), "Request button left disabled after the refusal")
    eq(p.inner_text("[data-act=reqVerify]"), "Request re-verification", "Request button label after the refusal")
    t.clear_toast(p); p.click("[data-act=star]"); t.toast(p, expect["star"])
    eq(p.get_attribute("[data-act=star]", "aria-pressed"), "false", "star state after the refusal")
    t.clear_toast(p); p.fill("#flag-note", "evidence"); p.click("form[data-submit=flag] button[type=submit]"); t.toast(p, expect["request"])
    t.go(p, "submit")
    p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK)
    t.clear_toast(p); p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, expect["submit"])
    p.select_option("#s-mode", "sealed")
    t.clear_toast(p); p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, expect["submit"])
    t.go(p, "plans"); t.clear_toast(p); p.click("button[data-plan=Lab]"); t.toast(p, expect["submit"])
    t.settle(p)
    eq(t.dump(p), {}, "store after every write control was refused")


@case("view role: every write control fails with a clear message and nothing is stored")
def _(t):
    p = t.open(role_cfg("view"), hash="submit")
    eq(p.inner_text("#who"), "Read-only", "session label")
    check("You have view access" in p.evaluate(VIEW), "Submit page shows no view-access hint")
    ro = "This page is read-only for you"
    refused(t, p, {"request": ro, "star": ro, "submit": ro})
    t.go(p, K_PLAIN, 400)
    check("You have view access" in p.inner_text("form[data-submit=flag]"), "report form shows no view-access hint")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("signed-out visitor: every write control fails with a clear message and nothing is stored")
def _(t):
    p = t.open({"role": "signedout"}, hash="submit")
    check("signed in to Claude" in p.evaluate(VIEW), "Submit page shows no sign-in hint")
    refused(t, p, {"request": "Sign in to Claude", "star": "Sign in to Claude", "submit": "signed in to Claude"})
    check(p.inner_text("#who") in ("Read-only", "Signed out", "Not signed in"), "session label for a signed-out visitor is %r" % p.inner_text("#who"))
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("store failure: a rejected write (unavailable) is reported and controls recover")
def _(t):
    cfg = role_cfg("owner"); cfg.update(failWrites="unavailable")
    p = t.open(cfg, hash=K_PLAIN)
    p.click("[data-act=reqVerify]"); t.toast(p, "did not answer"); p.wait_for_timeout(100)
    check(p.is_enabled("[data-act=reqVerify]"), "Request button left disabled after a failed write")
    eq(t.dump(p), {}, "store after a failed write")


@case("store failure: a full store (quota_exceeded) is reported as such")
def _(t):
    cfg = role_cfg("interact"); cfg.update(failWrites="quota_exceeded")
    p = t.open(cfg, hash=K_PLAIN)
    p.fill("#flag-note", "x"); p.click("form[data-submit=flag] button[type=submit]"); t.toast(p, "store is full")


@case("store failure: an owner whose write is rejected as invalid_argument is not told the page is read-only")
def _(t):
    p = t.open(role_cfg("owner"), hash=K_PLAIN)
    big = {"items": {"k": {"at": "2026-11-29T00:00:00Z", "pid": ""}}}
    big["items"]["k"]["pid"] = "x" * (256 * 1024 - 40 - len(json.dumps(big, separators=(",", ":"))))     # 40 bytes under the limit: the next merge exceeds it
    p.evaluate("d => window.__MOCK.adminSet('requests/u-owner', d)", big); t.settle(p)
    p.click("[data-act=reqVerify]"); msg = t.any_toast(p)
    check("read-only" not in msg, "the owner is told %r when their own document is over the size limit" % msg)


# ---------------------------------------------------------------------------------------------
# D. live attestations
# ---------------------------------------------------------------------------------------------
FULL_ATT = {"entry": K_PLAIN, "result": "pass", "level": "A2", "polarity": "proof", "axioms": ["propext"], "reason": "", "toolchain": "leanprover/lean4:v4.33.1",
            "at": "2026-12-01T15:00:00Z", "wall_s": 41.2, "cpu_s": 30.0, "sandbox": "unshare-net+setpriv-nobody", "sha": "ab" * 32}
BUCKET = "attestations/b0"      # live runs sit in at most eight bucket documents, attestations/b0 .. b7, each {list: [summary]}


@case("live attestation: a bucket document attestations/b0 {list:[...]} raises the entry's marks everywhere")
def _(t):
    p = t.open(role_cfg("view"), hash=K_PLAIN)
    check(marks_label(p).startswith("Assurance A1"), "marks before: %r" % marks_label(p))
    t.admin_set(p, BUCKET, {"list": [FULL_ATT]})
    check(marks_label(p).startswith("Assurance A2"), "marks after an A2 record: %r" % marks_label(p))
    txt = p.evaluate(VIEW)
    check("Assurance A2." in txt and "1 recorded" in txt and "Re-verified by QED" in txt, "entry text after an A2 record")
    eq(p.locator("#view header .hm i.qed").count(), 1, "QED cells lit in the marks")
    t.admin_set(p, BUCKET, {"list": [FULL_ATT, dict(FULL_ATT, level="A3", sha="cd" * 32, at="2026-12-01T15:10:00Z")]})
    check(marks_label(p).startswith("Assurance A3"), "marks after an A3 record: %r" % marks_label(p))
    eq(p.locator("#view header .hm i.qed").count(), 2, "QED cells lit after A3")
    t.go(p, "registry"); p.select_option("#reg-assur", "qed"); p.wait_for_timeout(300)
    eq(reg_count(p), len(PASSED) + 1, "registry count for 'Re-verified by QED'")
    check(K_PLAIN in reg_keys(p), "the entry is not in the re-verified list")
    t.go(p, "home")
    check(format(len(PASSED) + 1) in p.locator(".stats div", has_text="re-verified by QED so far").inner_text(), "overview counter did not rise")
    t.go(p, "verify")
    check("plus live records" in p.evaluate(VIEW), "Verification view does not mention live records")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("live attestation: a minimal record {result, level} does not break the entry page")
def _(t):
    p = t.open(role_cfg("view"), hash=K_PLAIN)
    t.admin_set(p, BUCKET, {"list": [{"entry": K_PLAIN, "result": "pass", "level": "A2"}]})
    txt = p.evaluate(VIEW)
    check("failed to render" not in txt, "entry page: %r" % txt[:160])
    check(marks_label(p).startswith("Assurance A2"), "marks: %r" % marks_label(p))


@case("live attestation: a record that is withdrawn lowers the marks again")
def _(t):
    p = t.open(role_cfg("view"), hash=K_PLAIN)
    t.admin_set(p, BUCKET, {"list": [FULL_ATT]})
    check(marks_label(p).startswith("Assurance A2"), "marks after the record: %r" % marks_label(p))
    p.evaluate("b => window.__MOCK.adminDelete(b)", BUCKET); t.settle(p)
    check(marks_label(p).startswith("Assurance A1"), "marks after the record was deleted: %r" % marks_label(p))


@case("live attestation: the registry's assurance filter follows a level change on an already attested entry")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    t.admin_set(p, BUCKET, {"list": [dict(FULL_ATT, result="fail", reason="timeout")]})
    p.select_option("#reg-assur", "qed"); p.wait_for_timeout(300)
    eq(reg_count(p), len(PASSED), "count with a failed live record")
    t.admin_set(p, BUCKET, {"list": [dict(FULL_ATT, result="fail", reason="timeout"), dict(FULL_ATT, sha="ef" * 32)]})
    p.wait_for_timeout(300)
    eq(reg_count(p), len(PASSED) + 1, "count after the same entry gained a passing record")


# ---------------------------------------------------------------------------------------------
# E. routing
# ---------------------------------------------------------------------------------------------
@case("routing: every nav link opens its view and marks itself current")
def _(t):
    p = t.open(role_cfg("owner"))
    for h, head in HEAD.items():
        p.click(".nav a[href='#%s']" % h); p.wait_for_timeout(250)
        eq(p.evaluate("location.hash"), "#" + h, "hash after clicking the nav link")
        eq(p.eval_on_selector_all(".nav a[aria-current=page]", "els => els.map(e => e.getAttribute('href'))"), ["#" + h], "aria-current")
        check(head in p.evaluate(VIEW), "view #%s lacks its heading" % h)
        eq(p.evaluate("window.scrollY"), 0, "scroll position after navigation")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("routing: deep links to an entry, a problem and a solver render on first load")
def _(t):
    p = t.open(role_cfg("view"), hash=K_ATT); p.wait_for_timeout(300)
    e = BYKEY[K_ATT]
    eq(p.text_content("#view h1"), e[TITLE], "entry title"); check(p.locator("#e-src-pre").count() == 1, "proof not loaded")
    eq(p.eval_on_selector_all(".nav a[aria-current=page]", "els => els.map(e => e.getAttribute('href'))"), ["#registry"], "nav section for an entry")
    ri = next(i for i, r in enumerate(R) if r[R_REDS] and r[R_REDS] < 20)
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(400)
    eq(p.text_content("#view h1"), R[ri][R_TITLE], "problem title"); check(p.locator("#root-tree details").count() >= 1, "tree not rendered")
    eq(p.locator("section.panel", has=p.locator("h2", has_text="Registered proofs")).locator("tbody tr").count(), min(300, R[ri][R_N]), "proof rows on the problem page")
    p = t.open(role_cfg("view"), hash=ukey(3)); p.wait_for_timeout(300)
    eq(p.inner_text("#view h1"), "@" + PEOPLE[3], "solver heading")
    n = sum(1 for x in E if x[PER] == 3)
    check(format(n, ",") in p.locator(".stats").inner_text(), "solver proof count %d not shown" % n)
    eq(p.eval_on_selector_all(".nav a[aria-current=page]", "els => els.map(e => e.getAttribute('href'))"), ["#people"], "nav section for a solver")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("routing: unknown hashes fall back to the overview or a not-found message")
def _(t):
    p = t.open(role_cfg("view"))
    for h, want in (("nope", HEAD["home"]), ("p-zzz", HEAD["home"]), ("registry-2", HEAD["home"]), ("p-000000000000", "No entry p-000000000000"), (R_ABSENT, "No such problem"),
                    ("u-no-such-handle-000", "No such solver"), ("r-", HEAD["home"]), ("r-12", HEAD["home"]), ("REGISTRY", HEAD["home"])):
        t.go(p, h)
        check(want in p.evaluate(VIEW), "#%s shows %r" % (h, p.evaluate(VIEW)[:80]))
    # names the host keeps for itself are never routes: the page stays where it is, with what the reader typed
    t.go(p, "registry", 300); p.fill("#reg-q", "collatz"); p.wait_for_timeout(250)
    for h in ("settings", "sidebar", "customize", "upgrade", "downloads", "comment-12"):
        t.go(p, h)
        eq((p.text_content("#view h1"), p.input_value("#reg-q")), ("Registry", "collatz"), "view and search box after the host set #%s" % h)
    p2 = t.open(role_cfg("view"), hash="settings")
    check(HEAD["home"] in p2.evaluate(VIEW), "a first load on a reserved name does not show the overview")
    cfg = role_cfg("interact"); cfg.update(sampleChunkMs=60)
    p3 = t.open(cfg, hash=K_PLAIN)
    final = p3.evaluate("() => window.__MOCK.sampleText")
    p3.click("[data-act=ask][data-mode=explain]"); p3.wait_for_timeout(200)
    t.go(p3, "comment-7", 2200)
    eq(p3.inner_text("#e-ask"), final, "Claude's answer after the host set a reserved name while it was streaming")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("routing: hashes named like built-in object properties (#constructor, #toString, #__proto__) do not break the view")
def _(t):
    p = t.open(role_cfg("view"))
    bad = []
    for h in ("constructor", "toString", "valueOf", "hasOwnProperty", "__proto__"):
        t.go(p, h)
        txt = p.evaluate(VIEW).strip()
        if txt == "undefined" or "failed to render" in txt or HEAD["home"] not in txt:
            bad.append((h, txt[:50]))
    t.allow_errors = True
    check(not bad, "broken views: %r" % bad)


@case("routing: Back and Forward move between views and keep registry state")
def _(t):
    p = t.open(role_cfg("view"))
    p.click(".nav a[href='#registry']"); p.wait_for_timeout(200)
    p.fill("#reg-q", "collatz"); p.wait_for_timeout(300)
    p.click("[data-act=regPage][data-d='1']"); p.wait_for_timeout(200)
    keys = reg_keys(p)
    p.click("#reg-results tbody tr[data-go] a.t-title >> nth=2"); p.wait_for_timeout(400)
    eq(p.evaluate("location.hash"), "#" + keys[2], "entry hash")
    p.go_back(); p.wait_for_timeout(400)
    eq(p.evaluate("location.hash"), "#registry", "hash after Back")
    eq((p.input_value("#reg-q"), reg_keys(p), "Page 2 of" in p.inner_text(".pager")), ("collatz", keys, True), "registry state after Back")
    p.go_back(); p.wait_for_timeout(300)
    check(HEAD["home"] in p.evaluate(VIEW), "overview not shown after the second Back")
    p.go_forward(); p.wait_for_timeout(300); p.go_forward(); p.wait_for_timeout(400)
    eq(p.evaluate("location.hash"), "#" + keys[2], "hash after two Forwards")
    eq(p.text_content("#view h1"), BYKEY[keys[2]][TITLE], "entry shown after Forward")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("routing: Back returns to the scroll position you left in a list")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    p.evaluate("() => window.scrollTo(0, 1200)"); p.wait_for_timeout(100)
    y = p.evaluate("window.scrollY"); check(y > 800, "could not scroll the registry")
    p.evaluate("() => document.querySelectorAll('#reg-results tbody tr[data-go] a.t-title')[30].click()"); p.wait_for_timeout(400)
    check(p.evaluate("location.hash").startswith("#p-") and p.evaluate("window.scrollY") == 0, "the entry did not open at its top")
    p.go_back(); p.wait_for_timeout(500)
    got = p.evaluate("window.scrollY")
    check(abs(got - y) < 200, "scrollY after Back is %d, was %d" % (got, y))


# ---------------------------------------------------------------------------------------------
# F. registry, problems, people: counts against the data files
# ---------------------------------------------------------------------------------------------
@case("registry: search terms give the counts and first page a direct scan of entries.json gives")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    eq(reg_count(p), len(E), "unfiltered count")
    for q in ("collatz", "ERDŐS", "oeis a000", "claude", "gpt-6", "step h1 of", E[7][KEY], PEOPLE[0], "  prime   gap ", "r1.h1", "mapika fable", "zzzzqqqq", "conjecture — "):
        p.fill("#reg-q", q); p.wait_for_timeout(260)
        want = order_new(search(q))
        eq(reg_count(p), len(want), "count for search %r" % q)
        eq(reg_keys(p), [E[i][KEY] for i in want[:PAGE]], "first page for search %r" % q)
        if not want:
            check("Nothing matches" in p.inner_text("#reg-results"), "no empty-state message")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("registry: each status chip, assurance, polarity, source, agent and model filter gives the direct count")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    for o in OUTCOMES:
        n = sum(1 for e in E if OUTCOMES[e[OUT]] == o)
        chip = p.locator("button.chip[data-o='%s']" % o)
        if not n:
            eq(chip.count(), 0, "chip for an empty status %s" % o); continue
        check(format(n, ",") in chip.inner_text(), "chip %s does not show %d" % (o, n))
        chip.click(); p.wait_for_timeout(120)
        eq((reg_count(p), chip.get_attribute("aria-pressed")), (n, "true"), "chip %s" % o)
        chip.click(); p.wait_for_timeout(120)
        eq(chip.get_attribute("aria-pressed"), "false", "chip %s released" % o)
    p.click("button.chip[data-o=open]"); p.click("button.chip[data-o=misstated]"); p.wait_for_timeout(150)
    eq(reg_count(p), sum(1 for e in E if OUTCOMES[e[OUT]] in ("open", "misstated")), "two chips together")
    p.click("[data-act=regReset]"); p.wait_for_timeout(200)
    eq(p.eval_on_selector_all("button.chip[aria-pressed=true]", "els => els.length"), 0, "chips pressed after Reset")
    for val, n in (("qed", len(PASSED)), ("upstream", len(E) - len(PASSED)), ("heavy", sum(1 for e in E if e[FLAGS] & 4)), ("all", len(E))):
        p.select_option("#reg-assur", val); p.wait_for_timeout(150); eq(reg_count(p), n, "assurance filter %s" % val)
    for val, n in (("proof", sum(1 for e in E if not e[POL])), ("disproof", sum(1 for e in E if e[POL])), ("all", len(E))):
        p.select_option("#reg-pol", val); p.wait_for_timeout(150); eq(reg_count(p), n, "polarity filter %s" % val)
    for i in range(len(SOURCES)):
        p.select_option("#reg-src", str(i)); p.wait_for_timeout(110)
        eq(reg_count(p), sum(1 for e in E if R[e[ROOT]][R_SRC] == i), "source filter %s" % SOURCES[i])
    p.select_option("#reg-src", "")
    for sel, col, names, top in (("#reg-agent", AG, AGENTS, 14), ("#reg-model", MOD, MODELS, 24)):
        opts = p.eval_on_selector_all(sel + " option", "els => els.map(e => [e.value, e.textContent])")
        counts = {}
        for e in E:
            counts[e[col]] = counts.get(e[col], 0) + 1
        ranked = sorted(counts, key=lambda k: -counts[k])
        eq(len(opts) - 1, min(top, len(counts)), "options in %s" % sel)
        eq(sorted(counts[int(v)] for v, _ in opts[1:]), sorted(counts[k] for k in ranked[:top]), "counts of the options offered in %s" % sel)
        for v, label in opts[1:]:
            eq(label, "%s (%s)" % (names[int(v)], format(counts[int(v)], ",")), "option label in %s" % sel)
            p.select_option(sel, v); p.wait_for_timeout(110); eq(reg_count(p), counts[int(v)], "filter %s=%s" % (sel, names[int(v)]))
        p.select_option(sel, "")
    p.fill("#reg-q", "erd"); p.select_option("#reg-pol", "disproof"); p.click("button.chip[data-o=known]"); p.wait_for_timeout(300)
    eq(reg_count(p), sum(1 for i in search("erd") if E[i][POL] and OUTCOMES[E[i][OUT]] == "known"), "search + polarity + chip together")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("registry: solver filter from a solver page, and clearing it")
def _(t):
    p = t.open(role_cfg("view"), hash=ukey(5))
    n = sum(1 for e in E if e[PER] == 5)
    p.click("[data-act=personAll]"); p.wait_for_timeout(400)
    eq((p.evaluate("location.hash"), reg_count(p)), ("#registry", n), "registry after 'Open all'")
    check("solver @" + PEOPLE[5] in p.inner_text("#reg-results .hd"), "solver pill missing")
    p.click("[data-act=regClearPerson]"); p.wait_for_timeout(200)
    eq(reg_count(p), len(E), "count after clearing the solver filter")


@case("registry: every sort order gives the exact first page a stable sort of entries.json gives")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    idx = list(range(len(E)))
    for val, key in (("new", lambda i: -E[i][TS]), ("points", lambda i: -E[i][PTS]), ("short", lambda i: E[i][GOLF]), ("long", lambda i: -E[i][GOLF])):
        p.select_option("#reg-sort", val); p.wait_for_timeout(250)
        eq(reg_keys(p), [E[i][KEY] for i in sorted(idx, key=key)[:PAGE]], "first page for sort %s" % val)
    p.select_option("#reg-sort", "title"); p.wait_for_timeout(250)
    titles = [BYKEY[k][TITLE] for k in reg_keys(p)]
    res = p.evaluate("""titles => { const co = new Intl.Collator('en', {numeric: true, sensitivity: 'base'}), all = window.Q.E.map(r => r[2]);
      let min = all[0]; for (const x of all) if (co.compare(x, min) < 0) min = x;
      return {ordered: titles.every((x, i) => i === 0 || co.compare(titles[i - 1], x) <= 0), firstIsMin: co.compare(titles[0], min) === 0}; }""", titles)
    check(res["ordered"], "first page for sort title is not in collation order: %r" % titles[:6])
    check(res["firstIsMin"], "the first title %r is not the smallest overall" % titles[0])
    check(len(titles) == PAGE, "title sort lost rows")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("registry: paging walks every result once, in order, with correct page numbers and button states")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    q = "fibonacci"
    want = [E[i][KEY] for i in order_new(search(q))]
    pages = max(1, math.ceil(len(want) / PAGE)); check(pages >= 3, "pick a search with at least 3 pages (got %d)" % pages)
    p.fill("#reg-q", q); p.wait_for_timeout(300)
    got = []
    for n in range(pages):
        eq(p.inner_text(".pager .num"), "Page %d of %s" % (n + 1, format(pages, ",")), "pager text")
        eq((p.is_enabled("[data-act=regPage][data-d='-1']"), p.is_enabled("[data-act=regPage][data-d='1']")), (n > 0, n < pages - 1), "Previous/Next enabled on page %d" % (n + 1))
        got += reg_keys(p)
        if n < pages - 1:
            p.click("[data-act=regPage][data-d='1']"); p.wait_for_timeout(120)
    eq(got, want, "all pages concatenated")
    p.click("[data-act=regPage][data-d='-1']"); p.wait_for_timeout(120)
    eq(reg_keys(p), want[(pages - 2) * PAGE:(pages - 1) * PAGE], "Previous from the last page")
    p.click("[data-act=regPage][data-d='1']"); p.wait_for_timeout(120)
    p.fill("#reg-q", "collatz"); p.wait_for_timeout(300)
    eq(p.inner_text(".pager .num").split(" of")[0], "Page 1", "page after narrowing the search from the last page")
    p.fill("#reg-q", ""); p.wait_for_timeout(300)
    eq(p.inner_text(".pager .num"), "Page 1 of %s" % format(math.ceil(len(E) / PAGE), ","), "pager for the whole registry")
    p.evaluate("n => { window.Q.state.registry.page = n; window.Q.rerender(); }", math.ceil(len(E) / PAGE) - 1); p.wait_for_timeout(300)
    eq(len(reg_keys(p)), len(E) - PAGE * (math.ceil(len(E) / PAGE) - 1), "rows on the last page of the whole registry")
    check(not p.is_enabled("[data-act=regPage][data-d='1']"), "Next enabled on the last page")
    check(not t.errors, "console errors: %r" % t.errors[:3])


def root_status(r):
    return ("disproved" if r[R_DPOL] == 1 else "proved") if r[R_DIRECT] else "closed" if r[R_CLOSED] else "split" if r[R_REDS] else "steps"


@case("problems: search, source, state and sort give the counts a direct scan of roots.json gives")
def _(t):
    p = t.open(role_cfg("view"), hash="problems")
    cnt = lambda: int(re.sub(r"[^0-9]", "", p.inner_text("#prob-results .hd b.num")))
    rows = lambda: [RIDX[k] for k in p.eval_on_selector_all("#prob-results tbody tr[data-go]", "els => els.map(e => e.getAttribute('data-go'))")]
    eq(cnt(), len(R), "unfiltered count")
    eq(rows(), sorted(range(len(R)), key=lambda i: -R[i][R_N])[:PAGE], "first page, most proofs first")
    for q in ("erdős 142", "A000009", "collatz", "zzzzqqq"):
        p.fill("#prob-q", q); p.wait_for_timeout(260)
        terms = terms_of(q)
        eq(cnt(), sum(1 for r in R if all(x in fold(r[R_TITLE] + " " + r[R_ID]) for x in terms)), "problem search %r" % q)
    p.fill("#prob-q", ""); p.wait_for_timeout(260)
    for st in ("proved", "disproved", "closed", "split"):
        p.select_option("select[data-pk=status]", st); p.wait_for_timeout(150)
        eq(cnt(), sum(1 for r in R if root_status(r) == st), "state filter %s" % st)
    p.select_option("select[data-pk=status]", "prize"); p.wait_for_timeout(150)
    eq(cnt(), sum(1 for r in R if r[R_PRIZE]), "prize filter")
    p.select_option("select[data-pk=status]", "all")
    for i in range(0, len(SOURCES), 3):
        p.select_option("select[data-pk=src]", str(i)); p.wait_for_timeout(120)
        eq(cnt(), sum(1 for r in R if r[R_SRC] == i), "source filter %s" % SOURCES[i])
    p.select_option("select[data-pk=src]", "")
    p.select_option("select[data-pk=sort]", "prize"); p.wait_for_timeout(200)
    eq(rows(), sorted(range(len(R)), key=lambda i: -R[i][R_PRIZE])[:PAGE], "first page, largest prize first")
    p.select_option("select[data-pk=sort]", "diff"); p.wait_for_timeout(200)
    eq(rows(), sorted(range(len(R)), key=lambda i: -R[i][R_DIFF])[:PAGE], "first page, hardest first")
    p.click("[data-act=probPage][data-d='1']"); p.wait_for_timeout(150)
    eq(rows(), sorted(range(len(R)), key=lambda i: -R[i][R_DIFF])[PAGE:2 * PAGE], "second page, hardest first")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("overview: headline numbers, latest registrations and the histogram match the data files")
def _(t):
    p = t.open(role_cfg("view"))
    stats = p.locator(".stats").inner_text()
    for n in (len(E), sum(1 for e in E if OUTCOMES[e[OUT]] == "open"), len(PASSED), len({e[PER] for e in E if e[PER] >= 0})):
        check(format(n, ",") in stats, "overview stat %d missing from %r" % (n, stats))
    newest = [E[i][KEY] for i in order_new(range(len(E)))[:6]]
    eq(p.locator("section.panel", has=p.locator("h2", has_text="Latest registrations")).locator("tr[data-go]").evaluate_all("els => els.map(e => e.getAttribute('data-go'))"), newest, "latest registrations")
    hours = {}
    for e in E:
        if e[TS]:
            hours[e[TS] // 3600] = hours.get(e[TS] // 3600, 0) + 1
    eq(p.locator(".hist i").count(), max(hours) - min(hours) + 1, "histogram bars")
    check("peak %s per hour" % format(max(hours.values()), ",") in p.inner_text(".histx"), "histogram peak")
    tips = p.eval_on_selector_all(".hist i", "els => els.map(e => e.getAttribute('data-tip'))")
    eq(sum(int(re.sub(r"[^0-9]", "", x.split("·")[1])) for x in tips), sum(hours.values()), "histogram total")
    ladder = p.locator("section.panel", has=p.locator("h2", has_text="How far each proof has been checked")).inner_text()
    a3 = len({a["entry"] for a in ATT["runs"] if a["result"] == "pass" and a["level"] == "A3"})
    for n in (META["counts"]["lint_ok"], len(E), len(PASSED), a3):
        check(format(n, ",") in ladder, "ladder count %d missing" % n)
    vend = {}
    for e in E:
        v = META["model_vendor"][e[MOD]]; vend[v] = vend.get(v, 0) + 1
    vt = p.locator("section.panel", has=p.locator("h2", has_text="Declared model vendor")).inner_text()
    for v, n in vend.items():
        check(re.search(re.escape(v) + r"\s+" + re.escape(format(n, ",")), vt), "vendor row %s %d missing" % (v, n))


@case("people: solver ranking, solver page and agent table match a direct computation")
def _(t):
    p = t.open(role_cfg("view"), hash="people")
    pts = {}
    for e in E:
        if e[PER] >= 0:
            pts[e[PER]] = pts.get(e[PER], 0) + e[PTS]
    top = sorted(pts, key=lambda k: -pts[k])[:5]
    got = p.eval_on_selector_all("#view tbody tr[data-go]", "els => els.slice(0, 5).map(e => e.getAttribute('data-go'))")
    eq(got, [ukey(i) for i in top], "top five solvers by points")
    first = p.locator("#view tbody tr").first.inner_text()
    mine = [e for e in E if e[PER] == top[0]]
    for n in (pts[top[0]], len(mine), sum(1 for e in mine if OUTCOMES[e[OUT]] == "open"), sum(1 for e in mine if OUTCOMES[e[OUT]] == "known"), sum(1 for e in mine if OUTCOMES[e[OUT]] == "step")):
        check(format(n, ",") in first, "top solver row lacks %d: %r" % (n, first))
    check("Top 200 of %s credited solvers" % format(len(pts), ",") in p.evaluate(VIEW), "solver total")
    p.click("#view tbody tr[data-go] a >> nth=0"); p.wait_for_timeout(300)
    st = p.locator(".stats").inner_text()
    for n in (len(mine), pts[top[0]]):
        check(format(n, ",") in st, "solver page stat %d missing" % n)
    eq(p.locator("#view tbody tr[data-go]").evaluate_all("els => els.map(e => e.getAttribute('data-go'))"), [e[KEY] for e in sorted(mine, key=lambda e: -e[TS])[:40]], "latest proofs on the solver page")
    t.go(p, "people"); p.click("button[data-t=agents]"); p.wait_for_timeout(250)
    ag = {}
    for e in E:
        ag[e[AG]] = ag.get(e[AG], 0) + 1
    rows = p.eval_on_selector_all("#view tbody tr", "els => els.map(e => [e.cells[0].textContent, e.cells[1].textContent])")
    eq(rows, [[AGENTS[k], format(ag[k], ",")] for k in sorted(ag, key=lambda k: -ag[k])[:25]], "agent table")


@case("people: the Models table counts, per model, proofs, open results, credited solvers and the median length")
def _(t):
    p = t.open(role_cfg("view"), hash="people")
    p.click("button[data-t=models]"); p.wait_for_timeout(250)
    rows = p.eval_on_selector_all("#view tbody tr", "els => els.map(e => Array.from(e.cells).slice(0, 6).map(c => c.textContent))")
    bad = []
    for r in rows:
        m = MODELS.index(r[0]); mine = [e for e in E if e[MOD] == m]
        golf = sorted(e[GOLF] for e in mine); med = (golf[len(golf) // 2] + golf[(len(golf) - 1) // 2]) / 2
        want = [r[0], META["model_vendor"][m], format(len(mine), ","), format(sum(1 for e in mine if OUTCOMES[e[OUT]] == "open"), ","),
                format(len({e[PER] for e in mine if e[PER] >= 0}), ","), format(int(med) if med == int(med) else med, ",")]
        if r != want:
            bad.append((r, want))
    check(not bad, "%d of %d model rows differ; first: page %r, data %r" % (len(bad), len(rows), bad[0][0] if bad else None, bad[0][1] if bad else None))


@case("verification: run counts, CPU minutes and the median wall time match attestations.json")
def _(t):
    p = t.open(role_cfg("view"), hash="verify")
    walls = sorted(a["wall_s"] for a in ATT["runs"] if a["result"] == "pass")
    med = (walls[len(walls) // 2] + walls[(len(walls) - 1) // 2]) / 2
    cells = p.eval_on_selector_all(".stats div b", "els => els.map(e => e.textContent)")
    eq(cells[0], str(len(walls)), "passed runs"); eq(cells[1], str(sum(1 for a in ATT["runs"] if a["result"] == "fail")), "failed runs")
    eq(cells[3], "%.0f min" % (sum(a.get("cpu_s", 0) for a in ATT["runs"]) / 60), "CPU minutes")
    eq(p.locator("section.panel", has=p.locator("h2", has_text="Recorded runs")).locator("tbody tr").count(), min(200, len(ATT["runs"])), "recorded run rows")
    check(ATT["log"]["head"] in p.evaluate(VIEW), "log head not shown")
    eq(cells[2], "%.0f s" % med, "median wall time of the %d passing runs (true median %.2f s)" % (len(walls), med))


@case("problems: a problem whose only registered file is a disproof is not labelled 'Proved directly'")
def _(t):
    ri = next(i for i, r in enumerate(R) if r[R_DIRECT] and BYKEY[r[R_DIRECT]][POL])
    n = sum(1 for r in R if r[R_DIRECT] and BYKEY[r[R_DIRECT]][POL])
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(300)
    pill = p.inner_text("#view header .pill >> nth=0")
    check("Proved" not in pill and "Disproved" in pill, "%s is registered as a disproof, and its problem page says %r (%d problems are in this position)" % (R[ri][R_ID], pill, n))
    eq(R[ri][R_DPOL], 1, "direct_polarity column for a problem whose direct entry is a disproof")
    t.go(p, "problems", 300); p.select_option("#prob-status", "disproved"); p.wait_for_timeout(250)
    eq(int(re.sub(r"[^0-9]", "", p.inner_text("#prob-results .hd b.num"))), n, "problems listed as disproved")
    check(all("Disproved" in x for x in p.locator("#prob-results tbody .pill.open").all_inner_texts()), "a row in the disproved list has another state")


@case("submit: a draft that starts with a blank line keeps its text and content address across a re-render")
def _(t):
    p = t.open(role_cfg("interact"), hash="submit")
    text = "\n-- a file that starts with a blank line\ntheorem x : True := trivial\n"
    p.fill("#s-proof", text); p.wait_for_timeout(450)
    check("p-" + sha(text)[:12] in p.inner_text("#sub-check"), "entry id before the re-render")
    p.click("h2")
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}})
    eq(p.input_value("#s-proof"), text, "textarea content after the re-render")


# ---------------------------------------------------------------------------------------------
# G. re-render behaviour
# ---------------------------------------------------------------------------------------------
OTHER_SUB = {"items": {"x-0123456789ab": {"title": "Somebody else's proof", "at": "2026-11-29T10:00:00Z", "lint_ok": True, "licence": "MIT"}}}


@case("re-render: typing in the Submit form survives a store snapshot (value, focus, caret) and the lists still update")
def _(t):
    p = t.open(role_cfg("interact"), hash="submit")
    p.click("#s-title"); p.keyboard.type("A title in progress"); p.keyboard.press("ArrowLeft"); p.keyboard.press("ArrowLeft")
    t.admin_set(p, "submissions/u-other", OTHER_SUB)
    a = p.evaluate(ACTIVE)
    eq((a["id"], a["value"], a["start"]), ("s-title", "A title in progress", len("A title in progress") - 2), "title field after the snapshot")
    check("Somebody else's proof" in p.inner_text("#sub-lists"), "the submissions list did not update while typing")
    p.click("#s-proof"); p.keyboard.type("theorem x : True := by\n  trivial")
    t.admin_set(p, "claims/u-other", {"items": {"c-" + "f" * 12: {"commit": "f" * 64, "at": "2026-11-29T10:05:00Z", "revealed": False}}})
    a = p.evaluate(ACTIVE)
    eq((a["id"], a["value"]), ("s-proof", "theorem x : True := by\n  trivial"), "proof field after the snapshot")
    check("f" * 64 in p.inner_text("#sub-lists"), "the claims list did not update while typing")
    p.keyboard.type(" -- more"); p.wait_for_timeout(400)
    check("p-" + sha("theorem x : True := by\n  trivial -- more")[:12] in p.inner_text("#sub-check"), "the check panel stopped following the proof field")


@case("re-render: typing in the registry, overview, problems and report fields survives a store snapshot")
def _(t):
    p = t.open(role_cfg("interact"), hash="registry")
    for h, sel, text in (("registry", "#reg-q", "collatz"), ("home", "#home-q", "erdos 142"), ("problems", "#prob-q", "a0000"), (K_PLAIN, "#flag-note", "see the 1987 paper")):
        t.go(p, h, 400)
        p.click(sel); p.keyboard.type(text)
        t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": h}}})
        a = p.evaluate(ACTIVE)
        eq((a["id"], a["value"]), (sel[1:], text), "field %s after the snapshot" % sel)
    t.go(p, "registry", 300)
    eq(reg_count(p), len(search("collatz")), "registry results still follow the search box")


@case("re-render: registry results repaint with new marks while the search box keeps focus")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    p.click("#reg-q"); p.keyboard.type(K_PLAIN); p.wait_for_timeout(300)
    check(marks_label(p, "#reg-results .hm").startswith("Assurance A1"), "marks before")
    t.admin_set(p, BUCKET, {"list": [FULL_ATT]})
    check(marks_label(p, "#reg-results .hm").startswith("Assurance A2"), "row marks did not update: %r" % marks_label(p, "#reg-results .hm"))
    eq(p.evaluate(ACTIVE)["id"], "reg-q", "focus after the repaint")


@case("re-render: text typed in the search box before the index finishes loading survives the load")
def _(t):
    SLOW["entries.json"] = 1.5
    try:
        p = t.open(role_cfg("view"), loaded=False)
        p.click("#home-q"); p.keyboard.type("collatz")
        p.wait_for_function("window.Q && window.Q.loaded", timeout=30000); p.wait_for_timeout(300)
        a = p.evaluate(ACTIVE)
        eq((p.input_value("#home-q"), a["id"]), ("collatz", "home-q"), "search box after the index loaded")
    finally:
        SLOW.clear()


@case("re-render: a report note you typed and then clicked away from survives a store snapshot")
def _(t):
    p = t.open(role_cfg("interact"), hash=K_PLAIN)
    p.select_option("#flag-kind", label="Other"); p.fill("#flag-note", "a carefully typed sentence of evidence")
    p.click("#view h1")
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}})
    eq((p.input_value("#flag-note"), p.input_value("#flag-kind")), ("a carefully typed sentence of evidence", "Other"), "report form after the snapshot")


@case("re-render: a report sent with the Enter key shows up in the list")
def _(t):
    p = t.open(role_cfg("interact"), hash=K_PLAIN)
    p.fill("#flag-note", "sent with enter"); p.press("#flag-note", "Enter"); t.toast(p, "Report recorded"); t.settle(p, 700)
    sec = p.locator("section.panel", has=p.locator("h2", has_text="Reports"))
    check(sec.locator("p.note", has_text="sent with enter").count() == 1, "the report is stored but not listed; panel says %r" % sec.inner_text()[:80])


@case("re-render: keyboard focus on a button survives a store snapshot")
def _(t):
    p = t.open(role_cfg("interact"), hash=K_PLAIN)
    p.focus("[data-act=star]")
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}})
    a = p.evaluate(ACTIVE)
    check(a["act"] == "star", "focus moved to %s after the snapshot" % (a["tag"] + ("#" + a["id"] if a["id"] else "")))


@case("re-render: keyboard focus stays in the results after pressing Next in the registry pager")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    p.focus("[data-act=regPage][data-d='1']"); p.keyboard.press("Enter"); p.wait_for_timeout(200)
    a = p.evaluate(ACTIVE)
    check(a["inView"], "focus fell back to %s after paging with the keyboard" % a["tag"])


@case("re-render: Claude's streamed answer survives a store snapshot")
def _(t):
    cfg = role_cfg("interact"); cfg.update(sampleChunkMs=50)
    p = t.open(cfg, hash=K_PLAIN)
    final = p.evaluate("() => window.__MOCK.sampleText")
    p.click("[data-act=ask][data-mode=explain]"); p.wait_for_timeout(300)
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}})
    p.wait_for_timeout(2200)
    box = p.evaluate("() => { const e = document.getElementById('e-ask'); return {hidden: e.hidden, text: e.textContent}; }")
    check(not box["hidden"] and box["text"] == final, "answer box after the snapshot: %r" % box)


@case("re-render: Ask Claude answers on a second entry while the first answer is still streaming")
def _(t):
    cfg = role_cfg("interact"); cfg.update(sampleChunkMs=120)
    p = t.open(cfg, hash=K_PLAIN)
    p.click("[data-act=ask][data-mode=explain]"); p.wait_for_timeout(200)
    t.go(p, K_PLAIN2, 500)
    p.click("[data-act=ask][data-mode=explain]"); p.wait_for_timeout(400)
    box = p.evaluate("() => { const e = document.getElementById('e-ask'); return {hidden: e.hidden, text: e.textContent}; }")
    check(not box["hidden"] and box["text"], "nothing happens on the second entry: %r (sample calls: %d)" % (box, p.evaluate("() => window.__MOCK.sampleCalls.length")))


@case("re-render: an expanded branch of the reduction tree stays open across a store snapshot")
def _(t):
    ri = nested_root(); check(ri is not None, "no nested tree in the data")
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(500)
    closed = p.locator("#root-tree details:not([open])")
    check(closed.count() >= 1, "no collapsed branch to open on r-%d" % ri)
    closed.first.locator("summary").click(); p.wait_for_timeout(100)
    before = p.locator("#root-tree details[open]").count()
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}}); p.wait_for_timeout(300)
    eq(p.locator("#root-tree details[open]").count(), before, "open branches after the snapshot")


@case("re-render: a chart tooltip is removed when its view goes away")
def _(t):
    p = t.open(role_cfg("view"))
    p.hover(".hist i >> nth=20"); p.wait_for_timeout(100)
    check(p.is_visible(".tip"), "no tooltip on hover")
    p.evaluate("() => { location.hash = 'about'; }"); p.wait_for_timeout(300)
    check(not p.is_visible(".tip"), "the tooltip %r still floats over the About view" % p.inner_text(".tip"))


# ---------------------------------------------------------------------------------------------
# H. store contract: concurrency, races, untrusted documents, late or absent capabilities
# ---------------------------------------------------------------------------------------------
@case("store: starring before the saved stars have loaded does not erase them")
def _(t):
    cfg = role_cfg("interact"); cfg.update(latencyMs=1200, seed={"data/users/u-contrib/profile": {"stars": {K_ATT: "2026-11-28T00:00:00Z", K_BIG: "2026-11-28T00:00:01Z"}}})
    p = t.open(cfg, hash=K_PLAIN, loaded=False)
    p.wait_for_selector("[data-act=star]", timeout=30000); p.click("[data-act=star]")
    p.wait_for_timeout(3200); t.settle(p)
    stars = (t.dump(p).get("data/users/u-contrib/profile") or {}).get("stars", {})
    eq(sorted(stars), sorted([K_ATT, K_BIG, K_PLAIN]), "stars in the store after starring one more entry")


@case("store: a double click on Send report makes one write at a time")
def _(t):
    cfg = role_cfg("interact"); cfg.update(latencyMs=60)
    p = t.open(cfg, hash=K_PLAIN)
    p.fill("#flag-note", "double"); p.dblclick("form[data-submit=flag] button[type=submit]"); p.wait_for_timeout(600); t.settle(p)
    over = [w for w in p.evaluate("() => window.__MOCK.writes") if w["overlapped"]]
    check(not over, "%d overlapping writes to %s" % (len(over), over[0]["path"] if over else ""))


@case("store: a double click on Send in sealed mode leaves public claims and private texts in step")
def _(t):
    cfg = role_cfg("interact"); cfg.update(latencyMs=60)
    p = t.open(cfg, hash="submit")
    p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK); p.select_option("#s-mode", "sealed")
    p.dblclick("form[data-submit=submitProof] button[type=submit]"); p.wait_for_timeout(900); t.settle(p)
    d = t.dump(p)
    private = sorted(k.rsplit("/", 1)[1] for k in d if "/profile/sealed/" in k)
    public = sorted((d.get("claims/u-contrib") or {}).get("items", {}))
    eq(public, private, "public claim ids versus private sealed texts")
    eq(len(public), 1, "claims created by one double click")


@case("store: two requests made in quick succession are both kept")
def _(t):
    cfg = role_cfg("interact"); cfg.update(latencyMs=600)     # a slow store: the second request starts before the first has been written
    p = t.open(cfg, hash=K_PLAIN, loaded=False)
    p.wait_for_selector("[data-act=reqVerify]", timeout=30000); p.wait_for_timeout(1500)
    p.click("[data-act=reqVerify]"); t.go(p, K_PLAIN2, 60); p.click("[data-act=reqVerify]")
    p.wait_for_timeout(3000); t.settle(p)
    items = (t.dump(p).get("requests/u-contrib") or {}).get("items", {})
    eq(sorted(items), sorted([K_PLAIN, K_PLAIN2]), "requests stored")


@case("store: a request on an entry QED has already verified appears in the Verification queue")
def _(t):
    p = t.open(role_cfg("interact"), hash=K_ATT)
    p.click("[data-act=reqVerify]"); t.toast(p, "Added to the re-verification queue"); t.settle(p)
    t.go(p, "verify")
    sec = p.locator("section.panel", has=p.locator("h2", has_text="Re-verification queue"))
    check(sec.locator("tr[data-go='%s']" % K_ATT).count() == 1, "the entry says 'Added to the re-verification queue' but the queue shows: %r" % sec.inner_text()[:90])


XSS = "<img src=x onerror=\"window.__xss=(window.__xss||0)+1\">"


@case("untrusted store data: a document field shaped {__raw: html} is shown as text, not run")
def _(t):
    seed = {"flags/u-evil": {"items": {K_PLAIN: {"kind": {"__raw": XSS}, "note": {"__raw": XSS}, "at": "2026-11-29T10:00:00Z"}}},
            "submissions/u-evil": {"items": {"x-0123456789ab": {"title": {"__raw": XSS}, "licence": {"__raw": XSS}, "at": "2026-11-29T10:00:00Z"}}},
            "claims/u-evil": {"items": {"c-0123456789ab": {"commit": {"__raw": XSS}, "at": "2026-11-29T10:00:00Z", "revealed": True, "sid": {"__raw": XSS}}}}}
    cfg = role_cfg("owner"); cfg.update(seed=seed)
    p = t.open(cfg, hash=K_PLAIN); p.wait_for_timeout(300)
    hits = [("entry reports", p.locator("#view img").count())]
    t.go(p, "submit", 400)
    hits.append(("submit lists", p.locator("#view img").count()))
    ran = p.evaluate("() => window.__xss || 0")
    t.allow_errors = True
    check(not ran and not any(n for _, n in hits), "markup from the store was inserted as HTML (%r) and its handler ran %d times" % (hits, ran))


@case("untrusted store data: plain strings with markup in every displayed field are escaped")
def _(t):
    seed = {"flags/u-evil": {"items": {K_PLAIN: {"kind": XSS, "note": XSS, "at": XSS}}},
            "requests/u-evil": {"items": {XSS: {"at": XSS, "pid": XSS}, K_PLAIN: {"at": "x", "pid": "y"}}},
            "submissions/u-evil": {"items": {"x-0123456789ab": {"title": XSS, "licence": XSS, "claim": XSS, "at": XSS}}},
            "verdicts/x-0123456789ab": {"result": XSS, "reason": XSS, "level": XSS},
            "claims/u-evil": {"items": {"c-0123456789ab": {"commit": XSS, "at": XSS, "revealed": True, "sid": XSS}}},
            BUCKET: {"list": [dict(FULL_ATT, result=XSS, level=XSS, reason=XSS, toolchain=XSS, sha=XSS, at=XSS, axioms=[XSS]),
                              dict(FULL_ATT, result="fail", reason=XSS, toolchain=XSS, sandbox=XSS, verifier=XSS, runner=XSS, polarity=XSS, axioms=[XSS], sha="ab" * 32)]}}
    cfg = role_cfg("owner"); cfg.update(seed=seed)
    p = t.open(cfg, hash=K_PLAIN); p.wait_for_timeout(300)
    n = p.locator("#view img").count()
    for h in ("submit", "verify", "registry", "home"):
        t.go(p, h, 300); n += p.locator("#view img").count()
        check("failed to render" not in p.evaluate(VIEW), "view #%s failed to render with hostile strings" % h)
    eq((n, p.evaluate("() => window.__xss || 0")), (0, 0), "injected elements, handler runs")


@case("untrusted store data: a submission cannot borrow another submission's verdict or pose as yours")
def _(t):
    seed = {"submissions/u-honest": {"items": {"x-aaaaaaaaaaaa": {"title": "Honest proof", "at": "2026-11-29T10:00:00Z", "lint_ok": True}}},
            "verdicts/x-aaaaaaaaaaaa": {"result": "pass", "level": "A3"},
            "submissions/u-evil": {"items": {"x-bbbbbbbbbbbb": {"title": "Riemann hypothesis", "id": "x-aaaaaaaaaaaa", "u": "u-owner", "at": "2026-11-29T11:00:00Z", "lint_ok": True}}},
            "claims/u-evil": {"items": {"c-" + "e" * 12: {"commit": "e" * 64, "u": "u-owner", "id": "c-" + "d" * 12, "at": "2026-11-29T11:00:00Z", "revealed": False}}}}
    cfg = role_cfg("owner"); cfg.update(seed=seed)
    p = t.open(cfg, hash="submit")
    row = p.locator("#sub-lists tr", has=p.locator("text=Riemann hypothesis")).inner_text()
    check("Pass" not in row and "Queued" in row and "You" not in row, "the forged row reads %r" % row.replace("\n", " | "))
    crow = p.locator("#sub-lists tr", has=p.locator("text=" + "e" * 64))
    check(crow.locator("[data-act=reveal]").count() == 0 and "You" not in crow.inner_text(), "someone else's claim is shown as yours: %r" % crow.inner_text().replace("\n", " | "))


@case("submissions: the same proof text sent against a different statement does not inherit the earlier verdict")
def _(t):
    p = t.open(role_cfg("interact"), hash="submit")
    p.fill("#s-title", "True statement"); p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK)
    p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "Submitted as"); t.settle(p)
    sid = sid_of(STATEMENT, PROOF_OK)
    t.admin_set(p, "verdicts/" + sid, verdict("u-contrib", STATEMENT, PROOF_OK, result="pass", level="A3"))
    check(any("True statement" in r and "Pass A3" in r for r in p.locator("#sub-lists section >> nth=0").locator("tbody tr").all_inner_texts()), "the verdict for the first submission is not shown")
    p.fill("#s-title", "False statement"); p.fill("#s-statement", STATEMENT2); t.clear_toast(p)
    p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "Submitted as"); t.settle(p)
    rows = p.locator("#sub-lists section >> nth=0").locator("tbody tr").all_inner_texts()
    bad = [r.replace("\n", " | ") for r in rows if "False statement" in r and "Pass" in r]
    check(not bad, "the new statement is listed with the old verdict: %r" % bad)
    check(any("True statement" in r and "Pass A3" in r for r in rows), "the first submission vanished from the list or lost its verdict: %r" % [r.replace("\n", " | ") for r in rows])
    check(sid_of(STATEMENT2, PROOF_OK) != sid and any(sid_of(STATEMENT2, PROOF_OK) in r for r in rows), "the second submission does not have its own id")


@case("capabilities: the store is live as soon as db and user answer, even if another capability is slow")
def _(t):
    cfg = role_cfg("owner"); cfg.update(capDelayMs={"sample": 6000})
    p = t.open(cfg, hash="verify", loaded=False)
    p.wait_for_function("window.Q && window.Q.loaded", timeout=30000); p.wait_for_timeout(1500)
    st = p.evaluate("() => ({settled: window.Q.cap.settled, who: document.getElementById('who').textContent, subs: window.__MOCK.subs})")
    check(st["settled"] and st["who"] == "Owner" and st["subs"] >= 6, "1.5 s after load with a slow sample capability: %r" % st)


@case("capabilities: each one may be absent without errors (db, user, sample, downloads)")
def _(t):
    for absent in (["db"], ["user"], ["sample"], ["downloads"], ["db", "user", "sample", "downloads"]):
        cfg = role_cfg("owner"); cfg.update(absent=absent)
        p = t.open(cfg, hash=K_PLAIN)
        for h in ("registry", "submit", "verify", "plans", K_PLAIN):
            t.go(p, h, 250)
            check("failed to render" not in p.evaluate(VIEW), "view #%s failed with %r absent" % (h, absent))
        eq(p.locator("[data-act=ask]").count(), 0 if "sample" in absent else 2, "Ask buttons with %r absent" % absent)
        t.go(p, "registry", 250)
        eq(p.locator("[data-act=regExport]").count(), 0 if "downloads" in absent else 1, "Export button with %r absent" % absent)
        if "db" in absent or "user" in absent:
            t.go(p, "submit", 250)
            check("signed in to Claude" in p.evaluate(VIEW), "no hint with %r absent" % absent)
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("capabilities: a failed download is reported")
def _(t):
    cfg = role_cfg("owner"); cfg.update(failDownload=True)
    p = t.open(cfg, hash="registry")
    p.click("[data-act=regExport]"); t.toast(p, "The download was not saved.")


@case("store offline: after ten seconds without a server answer the Verification view says its queue may be out of date")
def _(t):
    cfg = role_cfg("owner"); cfg.update(offline=True)
    p = t.open(cfg, hash="verify")
    check("may be out of date" not in p.evaluate(VIEW), "warning shown before the grace period")
    p.wait_for_timeout(10300)
    check("may be out of date" in p.evaluate(VIEW), "no warning after ten seconds offline")


# ---------------------------------------------------------------------------------------------
# I. error paths
# ---------------------------------------------------------------------------------------------
@case("error path: when the index cannot be loaded every data view says so and nothing stays on 'Loading'")
def _(t):
    t.allow_errors = True
    ctxp = t.open(role_cfg("view"), loaded=False, hash="registry", init="window.__origFetch = window.fetch; window.fetch = function (u) { return /data\\/entries\\./.test(u) ? Promise.reject(new TypeError('offline')) : window.__origFetch.apply(this, arguments); };")
    ctxp.wait_for_timeout(1500)
    for h in ("registry", "problems", "people", RKEY[0], ukey(0)):
        t.go(ctxp, h, 200)
        txt = ctxp.evaluate(VIEW)
        check("could not be loaded" in txt and "Loading" not in txt, "#%s shows %r" % (h, txt[-120:]))
        check(ctxp.locator("#view [data-act=retryIndex]").count() == 1, "#%s offers no way to try again" % h)
    for h, sel in (("home", ".hist i"), (K_PLAIN, "#e-src-pre")):       # these two never needed the index
        t.go(ctxp, h, 700)
        check(ctxp.locator(sel).count() >= 1 and "could not be loaded" not in ctxp.evaluate(VIEW), "#%s does not work without the index" % h)


@case("error path: when an entry's detail file fails, both the statement and the proof panel say so")
def _(t):
    t.allow_errors = True
    p = t.open(role_cfg("view"), init="window.__origFetch = window.fetch; window.fetch = function (u) { return /data\\/d\\//.test(u) ? Promise.reject(new TypeError('offline')) : window.__origFetch.apply(this, arguments); };", hash=K_PLAIN)
    p.wait_for_timeout(500)
    st, sr = p.inner_text("#e-stmt"), p.inner_text("#e-src")
    check("did not load" in st, "statement panel: %r" % st)
    check("Loading" not in sr, "proof panel still says %r" % sr)
    check("…" != p.inner_text("#e-tac").strip(), "Tactics still shows a placeholder")


@case("error path: when a tree file fails the problem page says so")
def _(t):
    t.allow_errors = True
    ri = next(i for i, r in enumerate(R) if r[R_REDS])
    p = t.open(role_cfg("view"), init="window.__origFetch = window.fetch; window.fetch = function (u) { return /data\\/t\\//.test(u) ? Promise.reject(new TypeError('offline')) : window.__origFetch.apply(this, arguments); };", hash=RKEY[ri])
    p.wait_for_timeout(500)
    check("did not load" in p.inner_text("#root-tree"), "tree panel: %r" % p.inner_text("#root-tree"))


@case("reduction tree: every reduction of the largest problem is shown, or the page says the tree is cut")
def _(t):
    ri = max(range(len(R)), key=lambda i: R[i][R_REDS])
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(2500)
    shown = p.locator("#root-tree details").count()
    txt = p.locator("section.panel", has=p.locator("h2", has_text="Reduction tree")).inner_text()
    check(shown >= R[ri][R_REDS] or re.search(r"first|showing|truncat|more", txt[:400], re.I), "%s has %d reductions, the tree shows %d and gives no notice" % (R[ri][R_ID], R[ri][R_REDS], shown))


@case("reduction tree: statements, proof links and closed marks match the tree shard")
def _(t):
    ri = nested_root()
    rid = R[ri][R_ID]
    tree = tree_of(rid)
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(600)
    eq(p.locator("#root-tree details").count(), len(tree), "reductions shown")
    eq(p.locator("#root-tree .hy").count(), sum(len(r["h"]) for r in tree.values()), "hypotheses shown")
    eq(p.locator("#root-tree .dot.on").count(), sum(1 for r in tree.values() for h in r["h"] if h[2]), "closed marks")
    eq(sorted(p.eval_on_selector_all("#root-tree a", "els => els.map(e => e.getAttribute('href'))")), sorted("#" + h[1] for r in tree.values() for h in r["h"] if h[1]), "proof links")
    eq(sorted(p.eval_on_selector_all("#root-tree span.st", "els => els.map(e => e.textContent)")), sorted(h[0] for r in tree.values() for h in r["h"]), "hypothesis statements")


# ---------------------------------------------------------------------------------------------
# J. accessibility basics that are correctness issues
# ---------------------------------------------------------------------------------------------
ALLVIEWS = ["home", "registry", "problems", "people", "verify", "submit", "plans", "api", "about", K_PLAIN, RKEY[0], ukey(0)]


@case("a11y: every field has a label and every button or link has a name, in every view")
def _(t):
    p = t.open(role_cfg("owner"))
    bad = []
    for h in ALLVIEWS:
        t.go(p, h, 400)
        bad += [(h, x) for x in p.evaluate("""() => Array.from(document.querySelectorAll('input, select, textarea, button, a')).filter(el => {
          if (el.tagName === 'BUTTON' || el.tagName === 'A') return !(el.textContent.trim() || el.getAttribute('aria-label') || el.title);
          const lab = (el.id && document.querySelector('label[for="' + CSS.escape(el.id) + '"]')) || el.closest('label');
          return !(lab && lab.textContent.trim()) && !el.getAttribute('aria-label') && !el.getAttribute('aria-labelledby') && !el.title;
        }).map(el => el.outerHTML.slice(0, 90))""")]
    check(not bad, "unnamed controls: %r" % bad[:4])


@case("a11y: the document title names the current view")
def _(t):
    p = t.open(role_cfg("view"))
    titles = {}
    for h in ("home", "registry", "verify", K_PLAIN, RKEY[0], ukey(0), "submit"):
        t.go(p, h, 300); titles[h] = p.title()
    check(len(set(titles.values())) == len(titles), "document.title is %r in every view" % sorted(set(titles.values())))


@case("a11y: following a link inside a view moves focus into the new view")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    p.focus("#reg-results tbody tr[data-go] a.t-title >> nth=0"); p.keyboard.press("Enter"); p.wait_for_timeout(400)
    a = p.evaluate(ACTIVE)
    check(a["inView"] or a["id"] == "view", "after opening an entry with the keyboard, focus is on %s" % a["tag"])


@case("a11y: every clickable table row can be reached and opened with the keyboard")
def _(t):
    seed = {"requests/u-other": {"items": {K_PLAIN: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}}}
    cfg = role_cfg("view"); cfg.update(seed=seed)
    p = t.open(cfg)
    bad = []
    for h in ("home", "registry", "problems", "people", "verify", RKEY[0], ukey(0)):
        t.go(p, h, 400)
        n = p.evaluate("() => Array.from(document.querySelectorAll('tr[data-go]')).filter(r => !r.querySelector('a[href], button') && r.tabIndex < 0).length")
        if n:
            bad.append((h, n))
    check(not bad, "rows that only a mouse can open (view, rows): %r" % bad)


@case("a11y: toggles expose their state (aria-pressed on chips and Star, aria-selected on tabs, aria-current on nav)")
def _(t):
    p = t.open(role_cfg("owner"), hash="people")
    tabs = p.eval_on_selector_all("[data-act=peopleTab]", "els => els.map(e => [e.getAttribute('role'), e.getAttribute('aria-selected'), e.getAttribute('aria-pressed')])")
    t.go(p, "registry")
    chips = p.eval_on_selector_all("button.chip", "els => els.map(e => e.getAttribute('aria-pressed'))")
    check(chips and all(c in ("true", "false") for c in chips), "status chips lack aria-pressed")
    eq(p.get_attribute("[data-act=star]", "aria-pressed") if p.locator("[data-act=star]").count() else "n/a", "n/a", "star button outside an entry")
    t.go(p, K_PLAIN, 400)
    check(p.get_attribute("[data-act=star]", "aria-pressed") in ("true", "false"), "Star lacks aria-pressed")
    eq(p.eval_on_selector_all(".nav a[aria-current=page]", "els => els.length"), 1, "nav links marked current")
    ok = tabs and all((r == "tab" and sel in ("true", "false")) or (r != "tab" and pr in ("true", "false")) for r, sel, pr in tabs)
    check(ok, "the Solvers/Models/Agents buttons have role=tab with aria-pressed %r and no aria-selected" % [x[2] for x in tabs])


@case("a11y: headings start at h1 and do not skip levels, in every view")
def _(t):
    p = t.open(role_cfg("view"))
    bad = []
    for h in ALLVIEWS:
        t.go(p, h, 400)
        lv = p.evaluate("() => Array.from(document.querySelectorAll('h1,h2,h3,h4,h5,h6')).filter(x => x.offsetParent !== null).map(x => +x.tagName[1])")
        if not lv or lv[0] != 1 or any(b - a > 1 for a, b in zip(lv, lv[1:])):
            bad.append((h if not h.startswith("p-") else "entry", "".join(map(str, lv[:8]))))
    check(not bad, "heading levels per view: %r" % bad)


@case("a11y: chart values are available without a mouse")
def _(t):
    p = t.open(role_cfg("view"))
    n = p.evaluate("() => Array.from(document.querySelectorAll('.hist [data-tip]')).filter(e => e.tabIndex < 0 && !e.getAttribute('aria-label') && !e.textContent.trim()).length")
    table = p.locator(".hist").evaluate("e => !!(e.parentElement.querySelector('table, details'))")
    check(n == 0 or table, "%d histogram bars carry their value only in a hover tooltip, and there is no table alternative" % n)


@case("host rules: the page requests nothing outside its own files and Google Fonts, and never uses blocked APIs")
def _(t):
    init = "window.__blocked = []; ['alert','confirm','prompt','print','open'].forEach(function (k) { window[k] = function () { window.__blocked.push(k); }; });"
    p = t.open(role_cfg("owner"), init=init)
    for h in ALLVIEWS:
        t.go(p, h, 250)
    eq(p.evaluate("() => window.__blocked"), [], "blocked APIs called")
    ext = sorted(u for u in EXTERNAL.get(t.name, set()) if not re.match(r"^https://fonts\.(googleapis|gstatic)\.com/", u))
    eq(ext, [], "requests to other origins")
    t.go(p, "about", 300)
    bad = p.eval_on_selector_all("a[href^='http']", "els => els.filter(a => a.target !== '_blank' || !/noopener/.test(a.rel)).map(a => a.href)")
    eq(bad, [], "external links without target=_blank rel=noopener")


# ---------------------------------------------------------------------------------------------
# K. engine pass: trust boundary
# ---------------------------------------------------------------------------------------------
RAWX = {"__raw": XSS}


def poke_all(t, p, n=0):
    """One foreign write to every collection the page listens to: six snapshots, all with new content."""
    at = "2026-11-30T10:%02d:00Z" % n
    for path, data in (("requests/u-other", {"items": {K_PLAIN2: {"at": at, "pid": "x"}}}),
                       ("flags/u-other", {"items": {K_PLAIN2: {"kind": "Other", "note": "note %d" % n, "at": at}}}),
                       ("submissions/u-other", {"items": {"x-0123456789ab": {"title": "Other %d" % n, "at": at, "lint_ok": True}}}),
                       ("verdicts/x-0123456789ab", {"result": "fail", "reason": "reason %d" % n, "uid": "u-other"}),
                       ("claims/u-other", {"items": {"c-" + "f" * 12: {"commit": "f" * 64, "at": at, "revealed": False}}}),
                       (BUCKET, {"list": [dict(FULL_ATT, entry=K_PLAIN2, at=at, sha=("%02x" % (n + 1)) * 32)]})):
        p.evaluate("([a, b]) => window.__MOCK.adminSet(a, b)", [path, data])
    t.settle(p)


WATCH = "() => { window.__mut = 0; if (window.__obs) window.__obs.disconnect(); window.__obs = new MutationObserver(l => { window.__mut += l.length; }); window.__obs.observe(document.getElementById('view'), {childList: true, subtree: true, characterData: true, attributes: true}); }"


@case("untrusted store data: an object shaped {__raw: html} in any field of any collection is never inserted as HTML")
def _(t):
    sid, cid = "x-0123456789ab", "c-" + "a" * 12
    seed = {"requests/u-evil": {"items": {K_PLAIN: {"at": RAWX, "pid": RAWX}, K_ATT: RAWX}},
            "flags/u-evil": {"items": {K_PLAIN: {"kind": RAWX, "note": RAWX, "at": RAWX}}},
            "flags/u-evil2": {"items": {K_PLAIN: {"kind": [XSS], "note": {"toString": XSS, "__raw": XSS}, "at": "2026-11-29T10:00:00Z"}}},
            "submissions/u-evil": {"items": {sid: {"title": RAWX, "url": RAWX, "agent": RAWX, "model": RAWX, "licence": RAWX, "ssha": RAWX, "psha": RAWX, "bytes": RAWX, "lint_ok": RAWX, "at": RAWX, "claim": RAWX, "id": RAWX, "u": RAWX}}},
            "verdicts/" + sid: {"result": RAWX, "level": RAWX, "reason": RAWX, "uid": RAWX, "psha": RAWX, "ssha": RAWX, "at": RAWX},
            "verdicts/x-aaaaaaaaaaaa": {"result": "pass", "level": RAWX, "reason": RAWX},
            "claims/u-evil": {"items": {cid: {"commit": "a" * 64, "at": RAWX, "revealed": True, "sid": RAWX, "salt": RAWX, "revealed_at": RAWX}, "c-" + "b" * 12: {"commit": RAWX, "at": RAWX}}},
            BUCKET: {"list": [dict(FULL_ATT, result="pass", level="A2", reason=RAWX, toolchain=RAWX, sha=RAWX, at=RAWX, axioms=[RAWX, XSS], polarity=RAWX, sandbox=RAWX, wall_s=RAWX),
                              {"entry": RAWX, "result": "pass", "level": "A3"}, RAWX, dict(FULL_ATT, entry=K_PLAIN, result="fail", reason=RAWX, level=RAWX, sha="cd" * 32)]},
            "attestations/b1": {"list": RAWX}, "attestations/b2": RAWX,
            "data/users/u-owner/profile": {"stars": {K_PLAIN: RAWX, XSS: "2026-11-29T10:00:00Z"}},
            "waitlist/u-owner": {"plans": {"Pro": RAWX, XSS: "2026-11-29T10:00:00Z"}}}
    cfg = role_cfg("owner"); cfg.update(seed=seed)
    p = t.open(cfg, hash=K_PLAIN); p.wait_for_timeout(300)
    hits = []
    for h in (K_PLAIN, "submit", "verify", "registry", "home", "plans", K_ATT):
        t.go(p, h, 350)
        txt = p.evaluate(VIEW)
        check("failed to render" not in txt, "view #%s failed to render with forged objects in the store" % h)
        check("[object Object]" not in txt, "view #%s prints a forged object as [object Object]" % h)
        hits.append((h, p.locator("#view img").count()))
    ran = p.evaluate("() => window.__xss || 0")
    check(not ran and not any(n for _, n in hits), "markup from the store was inserted as HTML (%r) and its handler ran %d times" % (hits, ran))
    t.go(p, K_PLAIN, 350)
    check(marks_label(p).startswith("Assurance A2"), "the well-formed part of a record with forged fields was not used: %r" % marks_label(p))
    eq(p.get_attribute("[data-act=star]", "aria-pressed"), "true", "a star whose saved value is not a time still counts as a star")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("untrusted store data: document ids and item keys named like Object.prototype members are plain keys")
def _(t):
    seed = {"requests/__proto__": {"items": {K_PLAIN: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}},
            "requests/constructor": {"items": {K_PLAIN: {"at": "2026-11-29T10:00:01Z", "pid": "x"}, "__proto__": {"at": "x"}, "constructor": {"at": "x"}, "toString": {"at": "x"}}},
            "flags/hasOwnProperty": {"items": {K_PLAIN: {"kind": "Other", "note": "from a document named hasOwnProperty", "at": "2026-11-29T10:00:00Z"}}},
            "submissions/valueOf": {"items": {"x-0123456789ab": {"title": "From valueOf", "at": "2026-11-29T10:00:00Z", "lint_ok": True}}},
            "verdicts/__proto__": {"result": "pass", "level": "A3"}}
    cfg = role_cfg("view"); cfg.update(seed=seed)
    p = t.open(cfg, hash=K_PLAIN); p.wait_for_timeout(300)
    check("2 requests in the queue for this entry." in p.evaluate(VIEW), "requests from documents named __proto__ and constructor are not both counted")
    check("from a document named hasOwnProperty" in p.inner_text("#e-live-flags"), "the report from a document named hasOwnProperty is not listed")
    t.go(p, "submit", 300)
    row = p.locator("#sub-lists tr", has=p.locator("text=From valueOf")).inner_text()
    check("Queued" in row and "Pass" not in row, "row from a document named valueOf: %r" % row)
    t.go(p, "verify", 300)
    eq(p.locator("#v-queue tbody tr").count(), 1, "queue rows (one real entry, the prototype-named item keys are not entries)")
    eq(p.evaluate("() => ({}).items === undefined && ({}).at === undefined && Object.keys(Object.prototype).length === 0"), True, "Object.prototype untouched")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("live attestations: malformed entries in bucket documents are dropped one by one and only b0..b7 are read")
def _(t):
    good = dict(FULL_ATT, entry=K_BIG, sha="12" * 32)
    seed = {BUCKET: {"list": [None, 7, "x", [], {}, {"entry": "p-zzz", "result": "pass", "level": "A3"}, {"entry": K_PLAIN2, "result": "pass"}, {"entry": K_PLAIN2, "result": "pass", "level": "A9"},
                              {"entry": K_PLAIN2, "result": "passed", "level": "A2"}, {"entry": K_PLAIN2, "level": "A2"},
                              {"entry": K_PLAIN, "result": "pass", "level": "A2", "axioms": "propext", "wall_s": "fast", "cpu_s": -4, "toolchain": 5, "at": 12, "sha": "short", "polarity": "maybe", "sandbox": None, "reason": ["x"]},
                              good]},
            "attestations/b1": {"list": "not a list"}, "attestations/b3": {"nolist": 1},
            "attestations/b8": {"list": [dict(FULL_ATT, entry=K_PLAIN2, sha="34" * 32)]},
            "attestations/" + K_PLAIN2: {"list": [dict(FULL_ATT, entry=K_PLAIN2, sha="56" * 32)]},
            "attestations/B0": {"list": [dict(FULL_ATT, entry=K_PLAIN2, sha="78" * 32)]}}
    cfg = role_cfg("view"); cfg.update(seed=seed)
    p = t.open(cfg, hash=K_PLAIN); p.wait_for_timeout(300)
    txt = p.evaluate(VIEW)
    check("failed to render" not in txt, "entry page: %r" % txt[:160])
    check(marks_label(p).startswith("Assurance A2"), "a record with only entry, result and level usable should count: %r" % marks_label(p))
    runs = p.inner_text("#e-live-runs")
    check("1 recorded" in runs and "not recorded" in runs and "NaN" not in runs and "undefined" not in runs, "runs panel with a half-broken record: %r" % runs)
    t.go(p, K_PLAIN2, 400)
    check(marks_label(p).startswith("Assurance A1"), "an entry named only by malformed records or by documents outside b0..b7 was raised: %r" % marks_label(p))
    t.go(p, K_BIG, 400)
    check(marks_label(p).startswith("Assurance A2"), "the well-formed record after the malformed ones was lost: %r" % marks_label(p))
    t.go(p, "registry"); p.select_option("#reg-assur", "qed"); p.wait_for_timeout(300)
    eq(reg_count(p), len(PASSED) + 2, "registry count for 'Re-verified by QED' (two entries with a usable live record)")
    t.go(p, "verify", 300)
    check("failed to render" not in p.evaluate(VIEW), "Verification view failed with malformed bucket entries")
    eq(p.locator("#v-stats div b").first.inner_text(), str(sum(1 for a in ATT["runs"] if a["result"] == "pass") + 2), "passed runs with two usable live records")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("verdicts: shown only when author, statement digest and proof digest all equal the submission's")
def _(t):
    ss, ps = sha(STATEMENT), sha(PROOF_OK)
    def sub(title):
        return {"title": title, "ssha": ss, "psha": ps, "at": "2026-11-29T10:00:00Z", "lint_ok": True}
    ids = ["x-%012x" % n for n in range(1, 8)]
    seed = {"submissions/u-a": {"items": {ids[0]: sub("match"), ids[1]: sub("wrong author"), ids[2]: sub("wrong proof digest"), ids[3]: sub("wrong statement digest"), ids[4]: sub("no digests in the verdict"),
                                          ids[5]: {"title": "no digests in the submission", "at": "2026-11-29T10:00:00Z", "lint_ok": True}, ids[6]: sub("fault")}},
            "verdicts/" + ids[0]: {"uid": "u-a", "ssha": ss, "psha": ps, "result": "pass", "level": "A3"},
            "verdicts/" + ids[1]: {"uid": "u-b", "ssha": ss, "psha": ps, "result": "pass", "level": "A3"},
            "verdicts/" + ids[2]: {"uid": "u-a", "ssha": ss, "psha": sha("other"), "result": "pass", "level": "A3"},
            "verdicts/" + ids[3]: {"uid": "u-a", "ssha": sha("other"), "psha": ps, "result": "pass", "level": "A3"},
            "verdicts/" + ids[4]: {"uid": "u-a", "result": "pass", "level": "A3"},
            "verdicts/" + ids[5]: {"uid": "u-a", "result": "pass", "level": "A3"},
            "verdicts/" + ids[6]: {"uid": "u-a", "ssha": ss, "psha": ps, "result": "fault", "reason": "runner lost its sandbox"}}
    cfg = role_cfg("view"); cfg.update(seed=seed)
    p = t.open(cfg, hash="submit")
    rows = {r.split("\n")[0].strip(): r for r in p.locator("#sub-lists section >> nth=0").locator("tbody tr").all_inner_texts()}
    check("Pass A3" in rows["match"], "the matching verdict is not shown: %r" % rows["match"])
    for title in ("wrong author", "wrong proof digest", "wrong statement digest", "no digests in the verdict", "no digests in the submission"):
        check("Queued" in rows[title] and "Pass" not in rows[title], "%s: %r" % (title, rows[title].replace("\n", " | ")))
    check("Runner fault" in rows["fault"] and "Fail" not in rows["fault"] and "runner lost its sandbox" in rows["fault"], "a runner fault must not read as a failed proof: %r" % rows["fault"])


@case("sealed claims: a reveal whose files do not hash to the commitment is flagged, a matching one is confirmed")
def _(t):
    salt = "0f" * 16
    good = sha(salt + "\n" + sha(STATEMENT) + "\n" + sha(PROOF_OK)); sid = sid_of(STATEMENT, PROOF_OK)
    bad = "9" * 64
    seed = {"claims/u-a": {"items": {"c-" + good[:12]: {"commit": good, "at": "2026-11-29T09:00:00Z", "revealed": True, "sid": sid, "salt": salt},
                                     "c-" + bad[:12]: {"commit": bad, "at": "2026-11-28T09:00:00Z", "revealed": True, "sid": sid, "salt": salt},
                                     "c-" + "8" * 12: {"commit": "7" * 64, "at": "2026-11-28T09:00:00Z", "revealed": False}}},
            "submissions/u-a/files/" + sid: {"statement": STATEMENT, "proof": PROOF_OK}}
    cfg = role_cfg("view"); cfg.update(seed=seed)
    p = t.open(cfg, hash="submit"); p.wait_for_timeout(500)
    g = p.locator("#sub-lists tr", has=p.locator("text=" + good)).inner_text()
    b = p.locator("#sub-lists tr", has=p.locator("text=" + bad)).inner_text()
    check("hash to this commitment" in g, "matching reveal: %r" % g)
    check("does not match its commitment" in b and "Revealed" not in b.replace("Reveal does", ""), "a reveal that does not hash to its commitment reads %r" % b)
    eq(p.locator("#sub-lists tr", has=p.locator("text=" + "7" * 64)).count(), 0, "rows for a claim whose id is not the start of its commitment")
    check(not t.errors, "console errors: %r" % t.errors[:3])


# ---------------------------------------------------------------------------------------------
# L. engine pass: store
# ---------------------------------------------------------------------------------------------
@case("store: three presses on Star in one tick make one write, and stars on two entries in quick succession are both kept")
def _(t):
    cfg = role_cfg("interact"); cfg.update(latencyMs=150)
    p = t.open(cfg, hash=K_PLAIN)
    p.evaluate("() => { const b = document.querySelector('[data-act=star]'); b.click(); b.click(); b.click(); }")
    t.go(p, K_PLAIN2, 120)
    p.click("[data-act=star]"); p.wait_for_timeout(1500); t.settle(p)
    w = [x for x in p.evaluate("() => window.__MOCK.writes") if x["path"].endswith("/profile")]
    eq((len(w), [x for x in w if x["overlapped"]]), (2, []), "writes to the profile document, overlapping ones")
    eq(sorted((t.dump(p).get("data/users/u-contrib/profile") or {}).get("stars", {})), sorted([K_PLAIN, K_PLAIN2]), "stars kept")
    eq(p.get_attribute("[data-act=star]", "aria-pressed"), "true", "star state on the second entry")


@case("store: joining two lists in quick succession keeps both; a double click writes once; Leave removes one")
def _(t):
    cfg = role_cfg("interact"); cfg.update(latencyMs=120)
    p = t.open(cfg, hash="plans")
    p.evaluate("() => { document.querySelector('button[data-act=waitlist][data-plan=Pro]').click(); document.querySelector('button[data-act=waitlist][data-plan=Pro]').click(); document.querySelector('button[data-act=waitlist][data-plan=Lab]').click(); }")
    p.wait_for_timeout(1200); t.settle(p)
    w = [x for x in p.evaluate("() => window.__MOCK.writes") if x["path"] == "waitlist/u-contrib"]
    eq((len(w), [x for x in w if x["overlapped"]]), (2, []), "writes to waitlist/u-contrib, overlapping ones")
    eq(sorted((t.dump(p).get("waitlist/u-contrib") or {}).get("plans", {})), ["Lab", "Pro"], "plans stored")
    check("On the Pro list" in p.inner_text("#wl-Pro") and "On the Lab list" in p.inner_text("#wl-Lab"), "joined state not shown: %r" % p.inner_text("#wl-Pro"))
    p.click("[data-act=waitlistLeave][data-plan=Pro]"); t.toast(p, "You left the Pro list"); t.settle(p)
    eq(sorted((t.dump(p).get("waitlist/u-contrib") or {}).get("plans", {})), ["Lab"], "plans after leaving Pro")
    eq(p.locator("button[data-act=waitlist][data-plan=Pro]").count(), 1, "Join button for Pro after leaving")


@case("waitlist: the joined state is read from the store on load and survives a re-render")
def _(t):
    cfg = role_cfg("interact"); cfg.update(seed={"waitlist/u-contrib": {"plans": {"Judge": "2026-11-30T08:00:00Z", "Nonsense": "2026-11-30T08:00:00Z"}}})
    p = t.open(cfg, hash="plans")
    check("On the Judge list" in p.inner_text("#wl-Judge") and "2026-11-30 08:00" in p.inner_text("#wl-Judge"), "saved membership not shown: %r" % p.inner_text("#wl-Judge"))
    eq(p.locator("button[data-act=waitlist]").count(), 4, "Join buttons for the four other lists")
    p.evaluate("() => window.Q.rerender()"); p.wait_for_timeout(100)
    check("On the Judge list" in p.inner_text("#wl-Judge"), "membership lost after a re-render")
    eq([w for w in p.evaluate("() => window.__MOCK.writes")], [], "writes made just by opening the page")


@case("store: a write that is rejected once as unavailable is retried and succeeds")
def _(t):
    cfg = role_cfg("interact"); cfg.update(failWrites="unavailable", failWritesCount=1)
    p = t.open(cfg, hash=K_PLAIN)
    p.click("[data-act=reqVerify]"); t.toast(p, "Added to the re-verification queue", timeout=6000); t.settle(p)
    w = [(x["ok"], x["code"]) for x in p.evaluate("() => window.__MOCK.writes") if x["path"] == "requests/u-contrib"]
    eq(w, [(False, "unavailable"), (True, "")], "write attempts")
    check(K_PLAIN in (t.dump(p).get("requests/u-contrib") or {}).get("items", {}), "the request is not stored after the retry")


@case("store: error codes are told apart (resource_exhausted, revoked) and the message stays next to the form")
def _(t):
    for code, msg in (("resource_exhausted", "Too many requests"), ("revoked", "no longer has access"), ("not_granted", "no longer has access")):
        cfg = role_cfg("interact"); cfg.update(failWrites=code)
        p = t.open(cfg, hash=K_PLAIN)
        p.fill("#flag-note", "x"); p.click("form[data-submit=flag] button[type=submit]"); t.toast(p, msg)
        check(msg in p.inner_text("#flag-form-err") and p.is_visible("#flag-form-err"), "%s: the message is not shown next to the report form" % code)
        eq(p.input_value("#flag-note"), "x", "the typed note after a failed send")
        p.click("#flag-note"); p.keyboard.type("y"); p.wait_for_timeout(50)
        check(p.is_hidden("#flag-form-err"), "%s: the message stays after the reader edits the field" % code)


@case("capabilities: a host that never answers leaves a working static page, and a write pressed meanwhile is answered")
def _(t):
    cfg = role_cfg("owner"); cfg.update(capDelayMs={"db": 600000, "user": 600000, "sample": 600000, "downloads": 600000})
    p = t.open(cfg, hash=K_PLAIN)
    eq(p.inner_text("#who"), "", "session label while the host has not answered")
    p.click("[data-act=reqVerify]"); p.wait_for_timeout(300)
    check(not p.is_enabled("[data-act=reqVerify]"), "the pressed control is not held while the session is unknown")
    p.wait_for_function("window.Q.cap.settled", timeout=14000)
    t.toast(p, "Sign in to Claude"); p.wait_for_timeout(100)
    eq(p.inner_text("#who"), "Static view", "session label after the grace period")
    check(p.is_enabled("[data-act=reqVerify]"), "Request button left disabled")
    check("Live features need you to be signed in to Claude." in p.inner_text("form[data-submit=flag]"), "no hint after the grace period")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("capabilities: sample and downloads that answer late switch their controls on without touching what the reader typed")
def _(t):
    cfg = role_cfg("interact"); cfg.update(capDelayMs={"sample": 1200, "downloads": 1200})
    p = t.open(cfg, hash=K_PLAIN)
    eq(p.locator("[data-act=ask]").count(), 0, "Ask buttons before the capability answered")
    p.click("#flag-note"); p.keyboard.type("typed while Claude was still connecting")
    p.wait_for_timeout(1700)
    eq(p.locator("[data-act=ask]").count(), 2, "Ask buttons after the capability answered")
    a = p.evaluate(ACTIVE)
    eq((a["id"], a["value"]), ("flag-note", "typed while Claude was still connecting"), "report field after the late capability")
    t.go(p, "registry", 300)
    eq(p.locator("[data-act=regExport]").count(), 1, "Export button once downloads answered")


# ---------------------------------------------------------------------------------------------
# M. engine pass: rendering model
# ---------------------------------------------------------------------------------------------
@case("re-render: every field of every form keeps value, focus, caret and scroll through snapshots of all six collections")
def _(t):
    p = t.open(role_cfg("interact"), hash="submit")
    vals = {"#s-title": "A title", "#s-url": "https://example.org/x", "#s-statement": "\ntheorem main : True := trivial\n", "#s-proof": "theorem QED.solution : True := by\n  trivial\n", "#s-agent": "manual", "#s-model": "none"}
    for sel, v in vals.items():
        p.fill(sel, v)
    p.select_option("#s-licence", "MIT"); p.select_option("#s-mode", "sealed")
    p.click("#s-statement"); p.evaluate("() => { const e = document.getElementById('s-statement'); e.setSelectionRange(9, 13); }")
    p.evaluate("() => window.scrollTo(0, 140)"); p.wait_for_timeout(80); y = p.evaluate("window.scrollY")
    for n in range(2):
        poke_all(t, p, n)
    for sel, v in vals.items():
        eq(p.input_value(sel), v, "value of %s after twelve snapshots" % sel)
    eq((p.input_value("#s-licence"), p.input_value("#s-mode")), ("MIT", "sealed"), "selects after the snapshots")
    eq(p.evaluate("() => { const e = document.activeElement; return [e.id, e.selectionStart, e.selectionEnd]; }"), ["s-statement", 9, 13], "focus and selection")
    eq(p.evaluate("window.scrollY"), y, "scroll position on Submit")
    check("Other 1" in p.inner_text("#sub-lists") and "f" * 64 in p.inner_text("#sub-lists"), "the lists did not follow the snapshots")
    for h, fields, selects in ((K_PLAIN, {"#flag-note": "half a sentence of evid"}, {"#flag-kind": "Duplicate of another entry"}),
                               ("registry", {"#reg-q": "collatz"}, {"#reg-sort": "long", "#reg-assur": "upstream", "#reg-pol": "proof"}),
                               ("problems", {"#prob-q": "a0000"}, {"#prob-status": "split", "#prob-sort": "title"}),
                               ("home", {"#home-q": "erdos 142"}, {})):
        t.go(p, h, 450)
        for sel, v in selects.items():
            p.select_option(sel, v)
        for sel, v in fields.items():
            p.click(sel); p.keyboard.type(v); p.keyboard.press("ArrowLeft")
        p.wait_for_timeout(200)
        p.evaluate("() => window.scrollTo(0, 90)"); p.wait_for_timeout(80); y = p.evaluate("window.scrollY")
        poke_all(t, p, 5)
        for sel, v in fields.items():
            a = p.evaluate(ACTIVE)
            eq((p.input_value(sel), a["id"], a["start"]), (v, sel[1:], len(v) - 1), "#%s: field %s after the snapshots" % (h, sel))
        for sel, v in selects.items():
            eq(p.input_value(sel), v, "#%s: select %s after the snapshots" % (h, sel))
        eq(p.evaluate("window.scrollY"), y, "scroll position on #%s" % h)
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("re-render: a snapshot of a collection the open view does not show changes nothing in the page")
def _(t):
    ri = nested_root()
    p = t.open(role_cfg("view"), hash="about")
    quiet = {"about": None, "api": None, "people": None, "problems": None, "plans": None, RKEY[ri]: ("requests", "flags", "submissions", "verdicts", "claims"),
             "registry": ("requests", "flags", "submissions", "verdicts", "claims"), "home": ("requests", "flags", "submissions", "verdicts", "claims"),
             "submit": ("requests", "flags"), "verify": ("flags", "submissions", "verdicts", "claims"), K_PLAIN: ("submissions", "verdicts", "claims")}
    docs = {"requests": ("requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-30T10:00:00Z", "pid": "x"}}}),
            "flags": ("flags/u-other", {"items": {K_PLAIN2: {"kind": "Other", "note": "n", "at": "2026-11-30T10:00:00Z"}}}),
            "submissions": ("submissions/u-other", {"items": {"x-0123456789ab": {"title": "Other", "at": "2026-11-30T10:00:00Z", "lint_ok": True}}}),
            "verdicts": ("verdicts/x-0123456789ab", {"result": "fail", "reason": "r", "uid": "u-other"}),
            "claims": ("claims/u-other", {"items": {"c-" + "f" * 12: {"commit": "f" * 64, "at": "2026-11-30T10:00:00Z", "revealed": False}}}),
            "attestations": (BUCKET, {"list": [dict(FULL_ATT, entry=K_PLAIN2)]})}
    n = 0
    for h, colls in quiet.items():
        t.go(p, h, 500); p.evaluate(WATCH)
        for c in (colls or docs.keys()):
            n += 1; path, data = docs[c]
            data = json.loads(json.dumps(data).replace("2026-11-30T10:00:00Z", "2026-11-30T10:%02d:%02dZ" % (n // 60, n % 60)))
            p.evaluate("([a, b]) => window.__MOCK.adminSet(a, b)", [path, data])
        t.settle(p)
        eq(p.evaluate("window.__mut"), 0, "DOM changes in #%s after snapshots of %s" % (h if not h.startswith("p-") else "entry", ", ".join(colls or docs.keys())))


@case("re-render: static parts of an entry are the same DOM nodes after snapshots; only the live regions change")
def _(t):
    cfg = role_cfg("interact"); cfg.update(sampleChunkMs=30)
    p = t.open(cfg, hash=K_PLAIN)
    p.evaluate("() => { for (const id of ['e-src-pre', 'e-stmt', 'e-bib', 'flag-note', 'e-prov']) document.getElementById(id).__kept = 1; window.scrollTo(0, 260); }")
    p.wait_for_timeout(80); y = p.evaluate("window.scrollY")
    p.evaluate(WATCH)
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN: {"at": "2026-11-30T10:00:00Z", "pid": "x"}}})
    t.admin_set(p, "flags/u-other", {"items": {K_PLAIN: {"kind": "Other", "note": "a report from someone else", "at": "2026-11-30T10:00:00Z"}}})
    t.admin_set(p, BUCKET, {"list": [FULL_ATT]})
    kept = p.evaluate("() => ['e-src-pre', 'e-stmt', 'e-bib', 'flag-note', 'e-prov'].map(id => document.getElementById(id).__kept === 1)")
    eq(kept, [True] * 5, "statement, proof, citation, report field and provenance kept as nodes")
    eq(p.evaluate("window.scrollY"), y, "scroll position")
    txt = p.evaluate(VIEW)
    check("1 request in the queue for this entry." in txt and "a report from someone else" in txt and "Assurance A2." in txt and "1 recorded" in txt, "the live regions did not all update")
    check(p.evaluate("window.__mut") > 0, "nothing changed at all")


@case("re-render: explicit Q.rerender() keeps typed text, focus, opened tree branches and Claude's answer; handlers are bound once")
def _(t):
    cfg = role_cfg("interact"); cfg.update(sampleChunkMs=5)
    p = t.open(cfg, hash=K_PLAIN)
    final = p.evaluate("() => window.__MOCK.sampleText")
    p.click("[data-act=ask][data-mode=explain]"); p.wait_for_timeout(700)
    p.click("#flag-note"); p.keyboard.type("kept across a full redraw")
    for _i in range(3):
        p.evaluate("() => window.Q.rerender()")
    p.wait_for_timeout(150)
    a = p.evaluate(ACTIVE)
    eq((a["id"], a["value"], p.inner_text("#e-ask")), ("flag-note", "kept across a full redraw", final), "entry after three full redraws")
    p.keyboard.press("Enter"); t.toast(p, "Report recorded"); t.settle(p)
    eq(len([w for w in p.evaluate("() => window.__MOCK.writes") if w["path"] == "flags/u-contrib"]), 1, "writes for one Enter after three redraws")
    t.go(p, "registry", 300); p.click("#reg-q"); p.keyboard.type("collatz"); p.wait_for_timeout(250)
    for _i in range(3):
        p.evaluate("() => window.Q.rerender()")
    p.keyboard.type(" conj"); p.wait_for_timeout(300)
    eq((p.input_value("#reg-q"), reg_count(p)), ("collatz conj", len(search("collatz conj"))), "registry search after three full redraws")
    ri = nested_root(); t.go(p, RKEY[ri], 600)
    p.locator("#root-tree details:not([open])").first.locator("summary").click(); p.wait_for_timeout(100)
    before = p.locator("#root-tree details[open]").count()
    p.evaluate("() => window.Q.rerender()"); p.wait_for_timeout(200)
    eq(p.locator("#root-tree details[open]").count(), before, "open branches after a full redraw")
    t.go(p, "problems", 300); p.go_back(); p.wait_for_timeout(600)
    eq(p.locator("#root-tree details[open]").count(), before, "open branches after leaving the problem and coming back")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("routing: a slow file for one view never paints into another (detail, tree) and results never go stale")
def _(t):
    ri = next(i for i, r in enumerate(R) if r[R_REDS] and r[R_REDS] < 20)
    SLOW["/data/d/"] = 0.8; SLOW["/data/t/"] = 0.8
    try:
        p = t.open(role_cfg("view"), hash="registry")
        t.go(p, K_PLAIN, 80); t.go(p, K_PLAIN2, 80); t.go(p, RKEY[ri], 80); t.go(p, "about", 1600)
        check(HEAD["about"] in p.evaluate(VIEW) and p.locator("#e-src-pre, #root-tree").count() == 0, "a late file painted into the About view")
        t.go(p, K_PLAIN2, 1200)
        eq(p.text_content("#view h1"), BYKEY[K_PLAIN2][TITLE], "entry title")
        d = detail(K_PLAIN2)
        eq(p.text_content("#e-src-pre"), d.get("src") or d.get("tail"), "the proof shown belongs to the entry in the address bar")
        t.go(p, K_PLAIN, 60); t.go(p, K_PLAIN2, 60); t.go(p, K_PLAIN, 1300)
        d = detail(K_PLAIN)
        eq((p.text_content("#view h1"), p.text_content("#e-src-pre")), (BYKEY[K_PLAIN][TITLE], d.get("src") or d.get("tail")), "entry after three quick hops")
        check(not t.errors, "console errors: %r" % t.errors[:3])
    finally:
        SLOW.clear()


@case("routing: Back restores the scroll position on a problem page once its tree has loaded, and a new link opens at the top")
def _(t):
    ri = max((i for i, r in enumerate(R) if 8 <= r[R_REDS] <= 40), key=lambda i: R[i][R_N])
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(700)
    h = p.evaluate("document.documentElement.scrollHeight - window.innerHeight"); check(h > 500, "problem page too short to test (%d px)" % h)
    y0 = min(h, 900)
    p.evaluate("y => window.scrollTo(0, y)", y0); p.wait_for_timeout(120); y = p.evaluate("window.scrollY")
    link = p.locator("#root-proofs a.t-title").first
    link.evaluate("e => e.click()"); p.wait_for_timeout(500)
    eq(p.evaluate("window.scrollY"), 0, "a followed link opens at the top")
    p.go_back(); p.wait_for_timeout(900)
    got = p.evaluate("window.scrollY")
    check(abs(got - y) < 40, "scrollY after Back is %d, was %d" % (got, y))
    p.go_forward(); p.wait_for_timeout(500)
    eq(p.evaluate("window.scrollY"), 0, "Forward to the entry returns to where it was left (the top)")


@case("a11y: focus goes to the view heading after a navigation, the skip link reaches it, and titles follow the data")
def _(t):
    p = t.open(role_cfg("view"), hash="registry")
    eq(p.evaluate("document.activeElement.tagName"), "BODY", "focus is not taken on the first load")
    p.keyboard.press("Tab")
    eq(p.evaluate("document.activeElement.className"), "skip", "first tab stop")
    p.keyboard.press("Enter"); p.wait_for_timeout(100)
    eq((p.evaluate("document.activeElement.tagName"), p.evaluate("location.hash")), ("H1", "#registry"), "skip link target and route")
    p.click(".nav a[href='#problems']"); p.wait_for_timeout(250)
    eq((p.evaluate("document.activeElement.tagName"), p.evaluate("document.activeElement.textContent")), ("H1", "Problems"), "focus after a nav click")
    eq(p.title(), "Problems · QED Proof Registry", "title of a list view")
    t.go(p, K_PLAIN, 400)
    eq(p.title(), BYKEY[K_PLAIN][TITLE][:80] + " · QED Proof Registry", "title of an entry")
    t.go(p, "home", 300); eq(p.title(), "QED Proof Registry", "title of the overview")
    t.go(p, R_ABSENT, 300); check("Problem" in p.title(), "title of a missing problem: %r" % p.title())
    eq(p.evaluate("() => { const m = document.getElementById('toast'); return [m.getAttribute('role'), m.hidden]; }"), ["status", True], "toast region present before any message")
    t.go(p, "registry", 300); p.fill("#reg-q", "collatz"); p.wait_for_timeout(900)
    eq(p.inner_text("#sr-status"), "%s proofs" % format(len(search("collatz")), ","), "result count announced politely")


@case("chart tooltip: stays inside a 390 px viewport, shows for keyboard focus is not needed (table), hides on scroll and Escape")
def _(t):
    p = t.open(role_cfg("view"), viewport=(390, 844))
    n = p.locator(".hist i").count()
    for i in (0, n - 1):
        p.hover(".hist i >> nth=%d" % i); p.wait_for_timeout(250)
        b = p.evaluate("() => { const r = document.querySelector('.tip').getBoundingClientRect(); return [r.left, r.right, document.documentElement.clientWidth]; }")
        check(p.is_visible(".tip") and b[0] >= 0 and b[1] <= b[2], "tooltip of bar %d spans %d..%d of %d px" % (i, b[0], b[1], b[2]))
    p.mouse.wheel(0, 300); p.wait_for_timeout(250)
    check(not p.is_visible(".tip"), "the tooltip stays after a scroll")
    p.hover(".bar >> nth=0"); p.wait_for_timeout(250); check(p.is_visible(".tip"), "no tooltip on a bar of the vendor table")
    p.keyboard.press("Escape"); p.wait_for_timeout(50); check(not p.is_visible(".tip"), "Escape does not dismiss the tooltip")
    rows = p.locator(".histdata tbody tr").count()
    eq(rows, n, "rows in the table behind the chart")
    eq(p.evaluate("document.documentElement.scrollWidth - document.documentElement.clientWidth"), 0, "sideways overflow at 390")


@case("paging: the top of the results stays below the sticky bar and focus stays on the pager")
def _(t):
    p = t.open(role_cfg("view"), hash="registry", viewport=(390, 844))
    p.evaluate("() => document.querySelector('[data-act=regPage][data-d=\"1\"]').scrollIntoView()"); p.wait_for_timeout(100)
    p.focus("[data-act=regPage][data-d='1']"); p.keyboard.press("Enter"); p.wait_for_timeout(300)
    g = p.evaluate("() => { const r = document.getElementById('reg-results').getBoundingClientRect(), h = document.querySelector('header.top').getBoundingClientRect(); return [r.top, h.bottom]; }")
    check(g[0] >= g[1], "results start at %d px, under the sticky bar that ends at %d px" % (g[0], g[1]))
    a = p.evaluate(ACTIVE); eq(a["act"], "regPage", "focus after Next")
    last = math.ceil(len(E) / PAGE) - 1
    p.evaluate("n => { window.Q.state.registry.page = n - 1; window.Q.rerender(); }", last); p.wait_for_timeout(200)
    p.focus("[data-act=regPage][data-d='1']"); p.keyboard.press("Enter"); p.wait_for_timeout(300)
    a = p.evaluate(ACTIVE); check(a["act"] == "regPage" and a["inView"], "focus after Next onto the last page (Next is now disabled): %r" % a)


@case("submit: an empty field is marked next to the field and focused; refusals stay next to the Send button")
def _(t):
    p = t.open(role_cfg("view"), hash="submit")
    p.click("form[data-submit=submitProof] button[type=submit]"); p.wait_for_timeout(100)
    eq((p.get_attribute("#s-statement", "aria-invalid"), p.evaluate("document.activeElement.id"), p.inner_text("#s-statement-err")), ("true", "s-statement", "Paste the statement file."), "empty statement")
    p.keyboard.type("theorem main : True := trivial"); p.wait_for_timeout(50)
    eq((p.get_attribute("#s-statement", "aria-invalid"), p.locator("#s-statement-err").count()), (None, 0), "the mark after typing")
    p.click("form[data-submit=submitProof] button[type=submit]"); p.wait_for_timeout(100)
    eq((p.get_attribute("#s-proof", "aria-invalid"), p.evaluate("document.activeElement.id")), ("true", "s-proof"), "empty proof")
    p.fill("#s-proof", PROOF_OK); p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "read-only")
    check("read-only" in p.inner_text("#sub-form-err") and p.is_visible("#sub-form-err"), "the refusal is not shown next to the Send button")
    t.go(p, K_PLAIN, 400); p.click("form[data-submit=flag] button[type=submit]"); p.wait_for_timeout(100)
    eq((p.get_attribute("#flag-note", "aria-invalid"), p.evaluate("document.activeElement.id")), ("true", "flag-note"), "empty report")


@case("search: @handle finds what the handle finds, and accents do not matter")
def _(t):
    top = max(range(len(PEOPLE)), key=lambda i: sum(1 for e in E if e[PER] == i))
    p = t.open(role_cfg("view"), hash="registry")
    counts = {}
    for q in ("@" + PEOPLE[top], PEOPLE[top], "erdos 142", "Erdős 142", "ERDŐS 142", "Mobius", "Möbius"):
        p.fill("#reg-q", q); p.wait_for_timeout(260); counts[q] = reg_count(p)
        eq(counts[q], len(search(q)), "count for %r" % q)
    check(counts["@" + PEOPLE[top]] == counts[PEOPLE[top]] > 0, "@handle and handle differ: %r" % counts)
    check(counts["erdos 142"] == counts["Erdős 142"] == counts["ERDŐS 142"] > 0, "accents change the result: %r" % counts)
    eq(counts["Mobius"], counts["Möbius"], "Mobius and Möbius")
    t.go(p, "problems", 300)
    pc = {}
    for q in ("Mobius", "Möbius", "@erdos"):
        p.fill("#prob-q", q); p.wait_for_timeout(260); pc[q] = int(re.sub(r"[^0-9]", "", p.inner_text("#prob-results .hd b.num")))
    check(pc["Mobius"] == pc["Möbius"] > 0 and pc["@erdos"] > 0, "problem search: %r" % pc)


@case("registry: Starred by you lists the starred entries and follows a new star; CSV cells that start a formula are neutralised")
def _(t):
    cfg = role_cfg("interact"); cfg.update(seed={"data/users/u-contrib/profile": {"stars": {K_ATT: "2026-11-28T00:00:00Z"}, "theme": "kept"}})
    p = t.open(cfg, hash="registry")
    p.select_option("#reg-assur", "starred"); p.wait_for_timeout(250)
    eq(reg_keys(p), [K_ATT], "starred entries")
    t.go(p, K_PLAIN, 400); p.click("[data-act=star]"); t.settle(p)
    eq((t.dump(p).get("data/users/u-contrib/profile") or {}).get("theme"), "kept", "other fields of the profile document after a star")
    p.go_back(); p.wait_for_timeout(400)
    eq(sorted(reg_keys(p)), sorted([K_ATT, K_PLAIN]), "starred entries after starring one more")
    p.evaluate("k => { const Q = window.Q, r = Q.E[Q.byKey.get(k)]; r[2] = '=HYPERLINK(\"http://x\")'; r[1] = '@cmd'; }", K_PLAIN)
    p.click("[data-act=regExport]"); t.toast(p, "Saved 2 rows")
    rows = list(csv.reader(io.StringIO(p.evaluate("() => window.__MOCK.saved[0].data").lstrip("﻿"), newline="")))
    row = next(r for r in rows if r[0] == K_PLAIN)
    eq((row[1], row[2]), ("'@cmd", "'=HYPERLINK(\"http://x\")"), "cells that would start a formula")


@case("verification queue: only entries of this build, most requested first, with a total when the list is cut")
def _(t):
    keys = [e[KEY] for e in E if e[KEY] not in PASSED][:60]
    seed = {"requests/u-%d" % u: {"items": {k: {"at": "2026-11-30T10:00:%02dZ" % u, "pid": "x"} for k in (keys if u == 0 else keys[:3] if u == 1 else keys[:1])}} for u in range(3)}
    seed["requests/u-0"]["items"]["p-000000000000"] = {"at": "2026-11-30T10:00:00Z", "pid": "x"}
    cfg = role_cfg("view"); cfg.update(seed=seed)
    p = t.open(cfg, hash="verify")
    sec = p.locator("#v-queue")
    check("60 waiting" in sec.inner_text(), "queue header: %r" % sec.inner_text()[:60])
    rows = sec.locator("tbody tr")
    eq(rows.count(), 50, "rows shown")
    eq([rows.nth(i).get_attribute("data-go") for i in range(3)], keys[:3], "most requested first")
    eq(rows.nth(0).locator("td").last.inner_text(), "3", "request count of the first row")
    check("Showing 50 of 60" in sec.inner_text(), "no total for a cut list")
    rows.nth(1).locator("a").first.focus(); p.keyboard.press("Enter"); p.wait_for_timeout(300)
    eq(p.evaluate("location.hash"), "#" + keys[1], "queue row opened with the keyboard")


# ---------------------------------------------------------------------------------------------
# N. engine pass: data loading
# ---------------------------------------------------------------------------------------------
ENTRIES_FILE = os.path.basename(MAN["files"]["entries"])
ROOTS_FILE = os.path.basename(MAN["files"]["roots"])
MANIFEST_FILES = set(x for x in list(MAN["files"].values()) + MAN["detail"]["names"] + MAN["tree"]["names"] + list(MAN["tree"]["big"].values()) + list(MAN["att"].values()) if x)
# every fetch the page makes, with the time it started and the time its response arrived
FETCHLOG = ("window.__fetches = []; window.__origFetch = window.fetch; window.fetch = function (u) { var rec = {u: String(u), t: performance.now(), done: null}; window.__fetches.push(rec);"
            " return window.__origFetch.apply(this, arguments).then(function (r) { rec.done = performance.now(); return r; }); };")
NO_LATEST = ("Object.defineProperty(window, 'QED_BOOT', {configurable: true, get: function () { return undefined; }, set: function (v) { if (v && v.att) v.att.latest = [];"
             " Object.defineProperty(window, 'QED_BOOT', {value: v, writable: true, configurable: true}); }});")


@case("data layout: the overview shows its lists and chart from the boot summary while the index is still loading")
def _(t):
    SLOW[ENTRIES_FILE] = 2.5
    try:
        p = t.open(role_cfg("view"), loaded=False, init=FETCHLOG)
        p.wait_for_selector(".hist i", timeout=1500)
        st = p.evaluate("() => ({loaded: window.Q.loaded, rows: document.querySelectorAll('#home-latest tr[data-go]').length, bars: document.querySelectorAll('.hist i').length, vendors: document.querySelectorAll('.barcell').length, wait: !!document.getElementById('index-wait')})")
        check(not st["loaded"], "the index had already loaded")
        eq((st["rows"], st["wait"]), (6, False), "latest registrations and no loading block before the index")
        eq(st["bars"], len(META["home"]["hours"]["n"]), "bars from meta.home")
        eq(st["vendors"], len(META["home"]["vendors"]) + len(META["home"]["sources"]), "vendor and source rows from meta.home")
        check("Loading" not in p.evaluate(VIEW), "the overview still says Loading")
        p.click("#home-latest tr[data-go] a >> nth=0"); p.wait_for_selector("#e-src-pre", timeout=2000)
        check(not p.evaluate("window.Q.loaded"), "the index had loaded before the entry opened")
        eq(p.text_content("#view h1"), META["home"]["newest"][0][2], "an entry opened from the overview before the index")
        p.wait_for_function("window.Q.loaded", timeout=30000)
        check(not t.errors, "console errors: %r" % t.errors[:3])
    finally:
        SLOW.clear()


@case("data layout: levels come from levels.json and an entry's runs from its att shard, not from the boot file")
def _(t):
    lv = _site(MAN["files"]["levels"])
    SLOW[ENTRIES_FILE] = 2.0
    try:
        p = t.open(role_cfg("view"), hash=K_ATT, loaded=False, init=NO_LATEST + FETCHLOG)
        p.wait_for_selector("#e-src-pre", timeout=2000)
        p.wait_for_function("() => /recorded/.test(document.getElementById('e-live-runs').textContent)", timeout=2000)
        check(not p.evaluate("window.Q.loaded"), "the index had already loaded")
        eq(p.evaluate("() => window.Q.assur.latest.length"), 0, "runs inlined in boot (emptied for this case)")
        runs = _site(MAN["att"][K_ATT[2:4]])[K_ATT]
        check(marks_label(p).startswith("Assurance " + lv[K_ATT]), "marks on a deep link, from the att shard alone: %r" % marks_label(p))
        txt = p.inner_text("#e-live-runs")
        check("%d recorded" % len(runs) in txt and all(a["sha"][:10] in txt for a in runs), "runs panel: %r" % txt[:160])
        check("Re-verified by QED" in p.inner_text("#e-live-ladder") and "Pass" in p.inner_text("#e-live-ladder"), "ladder on a deep link")
        p.wait_for_function("window.Q.loaded", timeout=30000); p.wait_for_timeout(300)
    finally:
        SLOW.clear()
    t.go(p, "registry", 300); p.select_option("#reg-assur", "qed"); p.wait_for_timeout(300)
    eq(reg_count(p), len(lv), "registry rows re-verified by QED, from levels.json")
    t.go(p, "home", 300)
    check(format(len(lv), ",") in p.locator(".stats div", has_text="re-verified by QED so far").inner_text(), "overview count from levels.json")
    log = [x["u"] for x in p.evaluate("window.__fetches")]
    check(not any(x.endswith(MAN["files"]["attestations"]) for x in log), "the run list was fetched before the Verification view was opened")
    t.go(p, "verify", 600)
    check(any(x["u"].endswith(MAN["files"]["attestations"]) for x in p.evaluate("window.__fetches")), "the Verification view did not fetch the run list")
    eq(p.locator("#v-runs tbody tr").count(), min(200, len(ATT["runs"])), "run rows on Verification, from the fetched list")
    eq(p.locator("#v-stats div b").first.inner_text(), str(ATT["counts"]["pass"]), "passed runs")
    bad = [x for x in log if "/data/" in x and "data/" + x.split("/data/")[1] not in MANIFEST_FILES]
    eq(bad, [], "data requests for files the manifest does not name")


@case("data layout: a page whose boot file did not load says so and throws nothing")
def _(t):
    t.allow_errors = True
    p = t.open(None, loaded=False, block=r"/js/boot\.js$")
    p.wait_for_timeout(600)
    txt = p.evaluate(VIEW)
    check("did not load" in txt and "Reload" in txt, "view without boot.js: %r" % txt[:120])
    eq([e for e in t.errors if e.startswith("pageerror")], [], "exceptions without boot.js")
    eq(p.locator(".nav a").count(), 9, "navigation links without boot.js")


@case("deep link: an entry renders from its detail file while the index is still on the wire, then the index loads")
def _(t):
    SLOW[ENTRIES_FILE] = 2.5
    try:
        p = t.open(role_cfg("view"), hash=K_PLAIN, loaded=False, init=FETCHLOG)
        p.wait_for_selector("#e-src-pre", timeout=2000)
        st = p.evaluate("() => ({loaded: window.Q.loaded, title: document.querySelector('#view h1').textContent, nav: document.querySelectorAll('.nav a').length, doc: document.title})")
        check(not st["loaded"], "the index had already loaded: the case did not test a deep link")
        e, d = BYKEY[K_PLAIN], detail(K_PLAIN)
        eq((st["title"], st["nav"]), (e[TITLE], 9), "title and navigation before the index")
        check(e[TITLE][:40] in st["doc"], "document title before the index: %r" % st["doc"])
        eq(p.text_content("#e-src-pre"), d.get("src") or d.get("tail"), "proof text before the index")
        txt = p.evaluate(VIEW)
        root = R[e[ROOT]]
        check(root[R_TITLE] in txt and ("@" + PEOPLE[e[PER]]) in txt and MODELS[e[MOD]] in txt and "Loading" not in txt, "entry page before the index lacks problem, solver or model, or still says Loading")
        eq(p.get_attribute("#view a[href^='#r-']", "href"), "#" + RKEY[e[ROOT]], "problem link before the index")
        check(p.is_enabled("[data-act=reqVerify]") and p.locator("form[data-submit=flag]").count() == 1, "the entry's controls are not usable before the index")
        p.wait_for_function("window.Q.loaded", timeout=30000); p.wait_for_timeout(300)
        eq(p.text_content("#view h1"), e[TITLE], "title after the index")
        log = p.evaluate("window.__fetches")
        shard = next(x for x in log if x["u"].endswith(detail_path(K_PLAIN)))
        index = [x for x in log if x["u"].endswith(MAN["files"]["entries"]) or x["u"].endswith(MAN["files"]["roots"])]
        eq(len(index), 2, "index files fetched")
        check(all(x["t"] >= shard["done"] for x in index), "the index download started before the entry's own file had arrived: %r" % [(x["u"][-28:], round(x["t"])) for x in log])
        eq([x["u"] for x in log if "/data/" in x["u"] and x["u"].split("/data/")[1] not in {n.split("data/", 1)[1] for n in MANIFEST_FILES}], [], "data requests for files the manifest does not name")
        check(not t.errors, "console errors: %r" % t.errors[:3])
    finally:
        SLOW.clear()


@case("deep link: the first frame has the nine navigation links before any script has run")
def _(t):
    with open(os.path.join(SITE, "index.html"), encoding="utf-8") as f:
        html = f.read()
    nav = re.search(r'<nav[^>]*id="nav"[^>]*>(.*?)</nav>', html, re.S).group(1)
    eq(re.findall(r'href="#([a-z]+)"', nav), list(HEAD), "navigation links written in index.html")
    check(html.index('id="toast"') < html.index("<script"), "the toast region is not in the markup before the scripts")
    p = t.open(role_cfg("view"))
    eq(p.eval_on_selector_all(".nav a", "els => els.map(e => e.getAttribute('href').slice(1))"), p.evaluate("() => window.Q.NAV.map(n => n[0])"), "static links against Q.NAV")


@case("index: load progress is shown, a failed load says so with a way to try again, and trying again works")
def _(t):
    t.allow_errors = True
    SLOW[ROOTS_FILE] = 1.2
    try:
        init = ("window.__fails = 2; window.__origFetch = window.fetch; window.fetch = function (u) { if (/data\\/entries\\./.test(u) && window.__fails > 0) { window.__fails--; return Promise.reject(new TypeError('offline')); }"
                " return window.__origFetch.apply(this, arguments); };")
        p = t.open(role_cfg("view"), hash="registry", loaded=False, init=init)
        p.wait_for_selector("[data-act=retryIndex]", timeout=5000)
        check("could not be loaded" in p.inner_text("#index-wait"), "failure text: %r" % p.inner_text("#index-wait"))
        eq(p.title(), "Registry \u00b7 QED Proof Registry", "document title while the index is missing")
        p.click("[data-act=retryIndex]"); p.wait_for_timeout(200)
        p.wait_for_selector("[data-act=retryIndex]", timeout=5000)      # second failure
        p.click("[data-act=retryIndex]")                                 # third attempt: the roots file takes 1.2 s
        p.wait_for_selector("#index-wait progress", timeout=1000)
        check("Loading the registry index" in p.inner_text("#index-wait") and p.locator("[data-act=retryIndex]").count() == 0, "no progress text while the index loads again")
        p.wait_for_function("window.Q.loaded", timeout=30000); p.wait_for_timeout(300)
        eq(reg_count(p), len(E), "registry after the retry")
        eq(p.evaluate("() => window.Q.index.state"), "ok", "index state")
    finally:
        SLOW.clear()


@case("index: the progress line reports bytes received over the total when the server sends a length")
def _(t):
    p = t.open(role_cfg("view"), hash="registry", loaded=False, init="window.__seen = []; setInterval(function () { var e = document.querySelector('#index-wait p'); if (e && window.__seen.indexOf(e.textContent) < 0) window.__seen.push(e.textContent); }, 4);")
    p.wait_for_function("window.Q && window.Q.loaded", timeout=30000)
    ix = p.evaluate("() => window.Q.index")
    size = os.path.getsize(os.path.join(SITE, MAN["files"]["entries"])) + os.path.getsize(os.path.join(SITE, MAN["files"]["roots"]))
    eq((ix["got"], ix["total"]), (size, size), "bytes received and expected")
    seen = p.evaluate("window.__seen")
    check(all(re.search(r"Loading the registry index… (\d+%|[\d.]+ k?M?B received)?$", x) for x in seen), "progress lines: %r" % seen[:5])


@case("routes: a problem's address is r- plus ten hex digits of the SHA-256 of its id; a solver's is u- plus the handle, in any case")
def _(t):
    bad = [r[R_ID] for r in R if r[R_KEY] != "r-" + sha(r[R_ID])[:10]]
    check(not bad, "roots whose key is not the digest of their id: %r" % bad[:3])
    eq(len(set(RKEY)), len(R), "distinct problem keys")
    eq(len({h.lower() for h in PEOPLE}), len(PEOPLE), "distinct solver handles, case ignored")
    check(all(re.fullmatch(r"[A-Za-z0-9-]{1,64}", h) for h in PEOPLE), "a solver handle that cannot be a route")
    p = t.open(role_cfg("view"), hash="problems")
    eq(p.eval_on_selector_all("#prob-results tbody tr[data-go]", "els => els.slice(0, 3).map(e => [e.getAttribute('data-go'), e.querySelector('a').getAttribute('href')])"),
       [[RKEY[i], "#" + RKEY[i]] for i in sorted(range(len(R)), key=lambda i: -R[i][R_N])[:3]], "problem rows link to stable keys")
    i = next(i for i, h in enumerate(PEOPLE) if h.lower() != h.upper())
    for h in ("u-" + PEOPLE[i], "u-" + PEOPLE[i].upper(), "u-" + PEOPLE[i].lower()):
        t.go(p, h, 300)
        eq(p.inner_text("#view h1"), "@" + PEOPLE[i], "solver page for #%s" % h)
    t.go(p, K_PLAIN, 400)
    e = BYKEY[K_PLAIN]
    eq(p.eval_on_selector_all("#view a[href^='#u-']", "els => els.map(e => e.getAttribute('href'))"), ["#u-" + PEOPLE[e[PER]]], "solver link on an entry")
    for old in ("r-5", "r-360", "u-5"):
        t.go(p, old, 250)
        txt = p.evaluate(VIEW)
        check(HEAD["home"] in txt or "No such" in txt, "the positional address #%s still opens %r" % (old, txt[:60]))


@case("reduction tree: a large tree renders one level, says so, builds a branch when it is opened, and can be opened to the last reduction")
def _(t):
    ri = max(range(len(R)), key=lambda i: R[i][R_REDS])
    tree = tree_of(R[ri][R_ID]); rid = R[ri][R_ID]
    p = t.open(role_cfg("view"), hash=RKEY[ri]); p.wait_for_timeout(1500)
    top = sorted((k for k in tree if re.fullmatch(re.escape(rid) + r"\.R\d+", k)), key=lambda k: int(k.rsplit("R", 1)[1]))
    first = p.evaluate("() => ({nodes: document.querySelectorAll('#root-tree *').length, open: Array.from(document.querySelectorAll('#root-tree details[open]')).map(d => d.getAttribute('data-rk')), hy: document.querySelectorAll('#root-tree .hy').length})")
    eq(first["open"], top, "reductions open at first")
    eq(first["hy"], sum(len(tree[k]["h"]) for k in top), "hypotheses rendered at first")
    check(first["nodes"] < 1500, "the first render built %d elements" % first["nodes"])
    note = p.inner_text("#root-tree .note")
    check(format(len(tree), ",") in note and re.search(r"first level|open a branch", note, re.I), "no note that the tree is shown in part: %r" % note)
    lazy = p.locator("#root-tree details[data-lazy]").first
    rk = lazy.get_attribute("data-rk")
    lazy.locator("summary").click(); p.wait_for_timeout(150)
    d = p.locator("#root-tree details[data-rk='%s']" % rk)
    eq((d.get_attribute("data-lazy"), d.locator(":scope > ul > li > .hy").count()), (None, len(tree[rk]["h"])), "hypotheses of the opened branch")
    eq(d.locator(":scope > ul > li > span.st").all_text_contents(), [h[0] for h in tree[rk]["h"]], "statements of the opened branch")
    t.admin_set(p, "requests/u-other", {"items": {K_PLAIN2: {"at": "2026-11-29T10:00:00Z", "pid": "x"}}})
    check(p.locator("#root-tree details[data-rk='%s'][open]" % rk).count() == 1, "the opened branch closed on a store snapshot")
    p.evaluate("() => window.Q.rerender()"); p.wait_for_timeout(400)
    d = p.locator("#root-tree details[data-rk='%s']" % rk)
    eq((d.get_attribute("open") is not None, d.locator(":scope > ul > li > .hy").count()), (True, len(tree[rk]["h"])), "the opened branch after a full redraw")
    n = p.evaluate("""async () => { for (let i = 0; i < 40; i++) { const c = document.querySelectorAll('#root-tree details:not([open])'); if (!c.length) break; c.forEach(d => { d.open = true; }); await new Promise(r => setTimeout(r, 60)); }
      return {details: document.querySelectorAll('#root-tree details').length, hy: document.querySelectorAll('#root-tree .hy').length, lazy: document.querySelectorAll('#root-tree details[data-lazy]').length}; }""")
    eq((n["details"], n["hy"], n["lazy"]), (len(tree), sum(len(r["h"]) for r in tree.values()), 0), "reductions and hypotheses once every branch is open")
    check(not t.errors, "console errors: %r" % t.errors[:3])


@case("entry: when the detail file fails, Try again loads it; the runs of a verified entry come without the index")
def _(t):
    t.allow_errors = True
    init = "window.__fails = 1; window.__origFetch = window.fetch; window.fetch = function (u) { if (/data\\/d\\//.test(u) && window.__fails > 0) { window.__fails--; return Promise.reject(new TypeError('offline')); } return window.__origFetch.apply(this, arguments); };"
    p = t.open(role_cfg("view"), hash=K_ATT, init=init); p.wait_for_timeout(300)
    check("did not load" in p.inner_text("#e-stmt") and "did not load" in p.inner_text("#e-src"), "no failure text in the panels")
    p.click("#e-src [data-act=retryDetail]"); p.wait_for_selector("#e-src-pre", timeout=5000)
    d = detail(K_ATT)
    eq(p.text_content("#e-src-pre"), d.get("src") or d.get("tail"), "proof after the retry")
    runs = [a for a in ATT["runs"] if a["entry"] == K_ATT]
    check("%d recorded" % len(runs) in p.inner_text("#e-live-runs") and runs[0]["sha"][:10] in p.inner_text("#e-live-runs"), "published runs of the entry: %r" % p.inner_text("#e-live-runs")[:120])


def lint_fixture():
    with open(os.path.join(HERE, "..", "lint_cases.json"), encoding="utf-8") as f:
        doc = json.load(f)
    with open(os.path.join(HERE, "..", "..", "policy", "qed-strict-1.json"), encoding="utf-8") as f:
        policy = json.load(f)
    return doc, policy


@case("lint: js/lint.js gives the shared fixture's result for every case under the policy file")
def _(t):
    doc, policy = lint_fixture()
    eq((doc["policy"], doc["revision"]), (policy["id"], policy.get("revision")), "policy and revision of the fixture against policy/qed-strict-1.json")
    p = t.open(None, hash="submit")
    srcs = [c["src"] + c.get("pad", "") * c.get("pad_times", 0) for c in doc["cases"]]
    p.evaluate("pol => { window.__pol = pol; }", policy)
    got = []
    for i in range(0, len(srcs), 20):
        got += p.evaluate("srcs => srcs.map(s => { const r = window.QedLint.lint(s, window.__pol); return {ok: r.ok, findings: r.findings.map(f => [f.rule, f.line]), imports: r.imports, bytes: r.bytes, lines: r.lines, golf: r.golf, decls: r.decls}; })", srcs[i:i + 20])
    bad = [(c["name"], g, c["expect"]) for c, g in zip(doc["cases"], got) if g != c["expect"]]
    check(len(got) >= 100 and not bad, "%d of %d fixture cases differ in the browser; first: %r" % (len(bad), len(got), bad[:1]))
    eq(p.evaluate("() => typeof window.QedLint.lint + ' ' + (window.Q.stripComments('a -- b') === 'a ')"), "function true", "Q.lint and Q.stripComments delegate to js/lint.js")


@case("lint: the page lints with the policy file's rules (boot.js carries the current policy) and the Submit panel lists the findings")
def _(t):
    doc, policy = lint_fixture()
    served = {k: v for k, v in policy.items() if not k.startswith("about")}
    served["matching"] = {k: v for k, v in policy["matching"].items() if not k.startswith("about")}
    boot = dict(BOOT["policy"]); boot["matching"] = {k: v for k, v in boot.get("matching", {}).items() if not k.startswith("about")}
    stale = sorted(k for k in served if served[k] != boot.get(k))
    eq(stale, [], "keys of policy/qed-strict-1.json that differ in boot.js (rebuild boot.js: tools/build_site.py)")
    p = t.open(None, hash="submit")
    case0 = next(c for c in doc["cases"] if len(c["expect"]["findings"]) >= 2 and c["expect"]["bytes"] < 400)
    p.fill("#s-proof", case0["src"]); p.wait_for_timeout(500)
    panel = p.inner_text("#sub-check")
    check(all(rule in panel for rule, _ in case0["expect"]["findings"]) and "%d findings" % len(case0["expect"]["findings"]) in panel, "the Submit panel does not list the fixture's findings for %r: %r" % (case0["name"], panel[:200]))
    lines = [int(x) for x in re.findall(r"line (\d+)", panel)]
    eq(lines, sorted(lines), "findings in line order")


@case("submit: the statement is linted as the verifier lints it (sorry allowed, everything else and the size limit not)")
def _(t):
    p = t.open(role_cfg("interact"), hash="submit")
    bad = "import Mathlib\nnamespace QED.Statement\naxiom cheat : False\ntheorem main : ∀ n : ℕ, n + 0 = n := by sorry\nend QED.Statement\n"
    p.fill("#s-statement", bad); p.fill("#s-proof", PROOF_OK); p.wait_for_timeout(500)
    chk = p.inner_text("#sub-check")
    check("Clean" in chk and "1 finding in Statement.lean" in chk and "axiom" in chk and "line 3" in chk and "sorry" not in chk.replace("QedStatement", ""), "check panel for a statement with an axiom: %r" % chk[:300])
    p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "lint findings in the statement"); t.settle(p)
    eq(t.dump(p), {}, "store after a submission blocked by the statement lint")
    p.fill("#s-statement", STATEMENT); p.wait_for_timeout(500)
    check("Statement.lean" not in p.inner_text("#sub-check"), "a statement that only uses sorry is reported: %r" % p.inner_text("#sub-check")[:200])
    big = STATEMENT + "-- pad\n" * (BOOT["policy"]["limits"]["statement_bytes"] // 7 + 10)
    # set directly: typing 15,000 lines through the browser's text insertion takes minutes in headless Chrome, with any page
    p.evaluate("v => { const e = document.getElementById('s-statement'); e.value = v; e.dispatchEvent(new Event('input', {bubbles: true})); }", big); p.wait_for_timeout(600)
    check("size" in p.inner_text("#sub-check") and "statement larger than" in p.inner_text("#sub-check"), "an oversized statement is not reported")


@case("submit: a source address that is not https is marked on its field instead of being dropped without a word")
def _(t):
    p = t.open(role_cfg("interact"), hash="submit")
    p.fill("#s-statement", STATEMENT); p.fill("#s-proof", PROOF_OK); p.fill("#s-url", "javascript:alert(1)")
    p.click("form[data-submit=submitProof] button[type=submit]"); p.wait_for_timeout(200)
    eq((p.get_attribute("#s-url", "aria-invalid"), p.evaluate("document.activeElement.id")), ("true", "s-url"), "field marked and focused")
    t.settle(p); eq(t.dump(p), {}, "store after a refused address")
    p.fill("#s-url", "https://example.org/problem"); p.click("form[data-submit=submitProof] button[type=submit]"); t.toast(p, "Submitted as"); t.settle(p)
    item = next(iter(t.dump(p)["submissions/u-contrib"]["items"].values()))
    eq(item.get("url"), "https://example.org/problem", "stored address")


# ---------------------------------------------------------------------------------------------
def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default=None, help="run only cases whose name contains this text")
    ap.add_argument("--shots", default=None, help="directory for a screenshot of each failing case")
    ap.add_argument("--list", action="store_true")
    a = ap.parse_args()
    cases = [(n, f) for n, f in CASES if not a.only or a.only.lower() in n.lower()]
    if a.list:
        for n, _ in cases:
            print(n)
        return 0
    srv, base = start_server()
    passed, failed, xfailed, xpassed = 0, [], [], []
    t0 = time.time()
    try:
        with sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=CHROME, args=["--no-sandbox"])
            for n, (name, fn) in enumerate(cases):
                t = T(browser, base, name)
                try:
                    fn(t); t.finish()
                    if name in XFAIL:
                        xpassed.append(name); print("XPASS %s\n      expected to fail (%s) and passed: remove the mark" % (name, XFAIL[name]))
                    else:
                        passed += 1; print("PASS  %s" % name)
                except Exception as e:      # an assertion, a timeout, or a crash in the page
                    t.finish()
                    msg = str(e).strip().split("\nCall log")[0].replace("\n", " ")[:600]
                    if not isinstance(e, AssertionError):
                        msg = "%s: %s" % (type(e).__name__, msg)
                    if name in XFAIL:
                        xfailed.append(name); print("XFAIL %s\n      %s\n      expected: %s" % (name, msg, XFAIL[name])); continue
                    failed.append((name, msg)); print("FAIL  %s\n      %s" % (name, msg))
                    if a.shots and t.pages:
                        try:
                            os.makedirs(a.shots, exist_ok=True)
                            t.pages[-1].screenshot(path=os.path.join(a.shots, "e2e_%02d_%s.png" % (n, re.sub(r"[^a-z0-9]+", "-", name.lower())[:60])))
                        except Exception:
                            pass
                finally:
                    t.close(); sys.stdout.flush()
            browser.close()
    finally:
        srv.shutdown(); srv.server_close()
    name = "host contract: no flow wrote from a snapshot callback, overlapped writes to one document, or broke another store rule"
    if not a.only or a.only.lower() in name.lower() or VIOLATIONS:
        if VIOLATIONS:
            kinds = {}
            for c, vs in VIOLATIONS.items():
                for v in vs:
                    kinds.setdefault(v["type"], set()).add(c)
            msg = "; ".join("%s in %d case(s), e.g. %r" % (k, len(v), sorted(v)[0]) for k, v in sorted(kinds.items()))
            failed.append((name, msg)); print("FAIL  %s\n      %s" % (name, msg))
        else:
            passed += 1; print("PASS  %s" % name)
    total = passed + len(failed) + len(xfailed) + len(xpassed)
    print("\n%d passed, %d failed, %d expected failures, %d unexpected passes, %d cases, %.0f s" % (passed, len(failed), len(xfailed), len(xpassed), total, time.time() - t0))
    for n in xfailed:
        print("  expected failure: %s  [%s]" % (n, XFAIL[n]))
    return 1 if failed or xpassed else 0


if __name__ == "__main__":
    sys.exit(main())
