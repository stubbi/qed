"""End-to-end checks of the site in Chrome: every page type at 320, 390, 768, 1280 and 1920 px, in
light and dark. For each it checks that the page does not scroll sideways, also once a 190-character
Lean name fills its breadcrumb and headings at 320 and 390 px, that controls are at
least 24 px tall and wide, that focus is visible, that there is one h1, and runs axe-core
(WCAG 2.2 A and AA rules). Screenshots go to OUTDIR.

  python3 -I check_site.py BASE_URL OUTDIR AXE_JS [--quick]

For a held native deployment, pass --native-only with the test author's token file,
draft id, release id, theorem name and collection path. The script signs in and checks
the already published records without creating new ones.

Exit status 1 if any page fails a check. Needs Playwright for Python and Chrome.
"""
import argparse
import json
import os
from pathlib import Path
import re
import stat
import sys
import urllib.parse
import urllib.request
import uuid

from playwright.sync_api import sync_playwright

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("base_url")
parser.add_argument("out")
parser.add_argument("axe_js", type=Path)
parser.add_argument("--quick", action="store_true")
parser.add_argument("--native-only", action="store_true")
parser.add_argument("--allow-http-loopback", action="store_true")
parser.add_argument("--token-file", type=Path)
parser.add_argument("--draft", type=uuid.UUID)
parser.add_argument("--release", type=uuid.UUID)
parser.add_argument("--theorem")
parser.add_argument("--collection")
args = parser.parse_args()

base, out = args.base_url.rstrip("/"), args.out
if args.native_only:
    origin = urllib.parse.urlsplit(base)
    if (
        origin.hostname is None
        or origin.username is not None
        or origin.password is not None
        or origin.path
        or origin.query
        or origin.fragment
    ):
        parser.error("use an origin without credentials, path, query or fragment")
    local_http = (
        args.allow_http_loopback
        and origin.scheme == "http"
        and origin.hostname in {"localhost", "127.0.0.1", "::1"}
    )
    if origin.scheme != "https" and not local_http:
        parser.error("use HTTPS for a test token, or enable loopback HTTP for local testing")
    if not all((args.token_file, args.draft, args.release, args.theorem, args.collection)):
        parser.error("--native-only requires --token-file, --draft, --release, --theorem and --collection")
    if not re.fullmatch(r"/c/[a-z0-9-]+/[a-z0-9-]+/[A-Za-z0-9.-]+", args.collection):
        parser.error("--collection must be the path of a published QED collection release")
    token = args.token_file.read_text().strip()
    if not re.fullmatch(r"qed_[a-fA-F0-9]{64}", token):
        parser.error("--token-file must contain a QED access token")
if args.native_only:
    output = Path(out)
    output.mkdir(mode=0o700, parents=True, exist_ok=True)
    details = output.lstat()
    if (
        not stat.S_ISDIR(details.st_mode)
        or details.st_uid != os.getuid()
        or details.st_mode & 0o077
    ):
        parser.error("native screenshots need a private output directory owned by the tester")
else:
    os.makedirs(out, exist_ok=True)
axe = args.axe_js.read_text()

def first(path, prefix):
    html = urllib.request.urlopen(base + path).read().decode()
    i = html.find('href="' + prefix)
    return html[i + 6: html.find('"', i + 6)] if i >= 0 else None

if args.native_only:
    release = f"/r/{args.release}"
    theorem = urllib.parse.quote(args.theorem, safe="")
    pages = {
        "workspace": "/workspace",
        "account-access": "/workspace/account",
        "private-draft": f"/workspace/drafts/{args.draft}",
        "revision": release,
        "theorem-connections": f"{release}/theorems/{theorem}",
        "collection-form": "/workspace/collections/new",
        "collection-release": args.collection,
        "cli": "/cli",
    }
else:
    theorem = first("/p/mathlib", "/t/")
    run = first("/log", "/v/")
    pages = {
        "home": "/", "theorem": theorem, "theorem-conditional": "/t/qed-dev-native/QedNative.fib_thirty",
        "theorem-unlisted": "/t/qed-dev-broken/QedBroken.lt_double", "project": "/p/mathlib", "projects": "/p",
        "build": first("/p/mathlib", "/p/mathlib/b/"), "source": "/s/mathlib", "sources": "/s", "fields": "/f",
        "field": "/f/mathematics/number-theory", "field-empty": "/f/physics", "search": "/search?q=prime",
        "search-empty": "/search", "run": run, "log": "/log", "log-entry": "/log/1", "submit": "/submit",
        "workspace-sign-in": "/workspace", "cli": "/cli",
        "submission": "/submit/00000000-0000-4000-8000-000000000001", "about": "/about", "api": "/api",
        "mcp": "/mcp", "status": "/status", "data": "/data", "witness": "/witness", "not-found": "/no/such/page",
        "project-namespace": "/p/mathlib?ns=Nat", "project-modules": "/p/mathlib?module=Mathlib",
        "theorem-pair": first("/p/open-math-agents", "/t/"),
        "statement": "/search?mode=statement&statement=theorem+t+(p+%3A+%E2%84%95)+(hp+%3A+p.Prime)+%3A+2+%E2%89%A4+p",
    }
    # A disproof's page, and the statement it refutes asked as "Already proved?", which lists it as
    # a negation candidate.
    pairs = json.loads(urllib.request.urlopen(base + "/api/v1/theorems?project=open-math-agents&limit=100").read())
    disproof = next((i for i in pairs["items"] if i.get("polarity") == "disproof"), None)
    if disproof:
        pages["theorem-disproof"] = "/t/" + disproof["slug"].split("/", 1)[0] + "/" + urllib.parse.quote(disproof["name"], safe=".'")
        refuted = disproof["statement"].split(": ¬", 1)[-1]
        pages["statement-negation"] = "/search?mode=statement&statement=" + urllib.parse.quote(refuted)
widths = [390, 1280] if args.quick else [320, 390, 768, 1280, 1920]
themes = ["light", "dark"]
failures = []

CHECK = """() => {
  const res = {overflow: document.documentElement.scrollWidth - window.innerWidth, small: [], h1: document.querySelectorAll('h1').length};
  for (const el of document.querySelectorAll('button, input, select, textarea, .nav a, .pager a, summary, .btn')) {
    const r = el.getBoundingClientRect(), s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden' || el.hidden || r.width === 0) continue;
    if (r.height < 24 || r.width < 24) res.small.push((el.id || el.tagName) + ' ' + Math.round(r.width) + 'x' + Math.round(r.height));
  }
  return res;
}"""

# Lean names can be hundreds of characters without a break. Put one into the breadcrumb and every
# heading: the page must still not scroll sideways (WCAG 1.4.10).
LONG = "Edge.Algebra.Order.Lattice.Complete.Supremum.Distributive.Infinite.Frame.theorem_" + "a" * 110
STRETCH = """(long) => {
  const set = (sel) => document.querySelectorAll(sel).forEach(e => { e.textContent = long; });
  set('.crumbs li:last-child span'); set('.section > header h2'); set('main h1');
  set('main pre[aria-label="Lean statement"]'); set('.proof-graph code');
  return document.documentElement.scrollWidth - window.innerWidth;
}"""

FOCUS = """() => {
  const el = document.activeElement; if (!el || el === document.body) return 'none';
  const s = getComputedStyle(el);
  return (s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) >= 2) ? 'ok' : ('no ring on ' + el.tagName);
}"""

NATIVE_TARGETS = """() => {
  const selectors = 'a[href], button, input, select, textarea, summary, [tabindex="0"]';
  const visible = [...document.querySelectorAll(selectors)].filter(el =>
    el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length &&
    getComputedStyle(el).visibility === 'visible');
  const targets = visible.filter(el => el.closest('main'));
  for (const [i, el] of targets.entries()) el.dataset.keyboardTest = String(i);
  return {total: visible.length, main: targets.length};
}"""

def check_native_keyboard(page):
    counts = page.evaluate(NATIVE_TARGETS)
    seen, errors = set(), []
    for _ in range(counts["total"] + 2):
        page.keyboard.press("Tab")
        target = page.evaluate("() => document.activeElement?.dataset.keyboardTest")
        if target is None or target in seen:
            continue
        seen.add(target)
        focus = page.evaluate(FOCUS)
        if focus != "ok":
            errors.append(focus)
        if len(seen) == counts["main"]:
            break
    if len(seen) != counts["main"]:
        errors.append(f"reached {len(seen)} of {counts['main']} native keyboard targets")
    return errors

with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    session = None
    if args.native_only:
        login_context = b.new_context()
        login = login_context.new_page()
        login.goto(base + "/workspace", wait_until="networkidle")
        if login.url != base + "/workspace":
            sys.exit("The workspace redirected before sign-in.")
        login.get_by_text("Sign in with an access token", exact=True).click()
        token_input = login.get_by_label("QED access token", exact=True)
        action = token_input.evaluate("input => input.form?.action")
        method = token_input.evaluate("input => input.form?.method")
        if action != base + "/workspace/sign-in" or method != "post":
            sys.exit("The sign-in form did not point to the expected workspace endpoint.")
        token_input.fill(token)
        token_input.press("Enter")
        login.get_by_text("Signed in as", exact=False).wait_for()
        if login.url != base + "/workspace":
            sys.exit("The workspace redirected after sign-in.")
        session = login_context.storage_state()
        login_context.close()
    for theme in themes:
        for w in widths:
            ctx = b.new_context(
                viewport={"width": w, "height": 900},
                color_scheme=theme,
                bypass_csp=not args.native_only,
                storage_state=session,
            )
            page = ctx.new_page()
            for name, path in pages.items():
                if not path:
                    continue
                response = page.goto(base + path, wait_until="networkidle")
                if args.native_only and (not response or response.status != 200 or page.url != base + path):
                    failures.append(f"{name} {w} {theme}: expected the signed-in or public page at {path}")
                    continue
                page.screenshot(path=os.path.join(out, f"{name}_{w}_{theme}.png"), full_page=True)
                r = page.evaluate(CHECK)
                if r["overflow"] > 0:
                    failures.append(f"{name} {w} {theme}: scrolls sideways by {r['overflow']} px")
                if r["small"]:
                    failures.append(f"{name} {w} {theme}: targets under 24 px: {', '.join(r['small'][:5])}")
                if r["h1"] != 1:
                    failures.append(f"{name} {w} {theme}: {r['h1']} h1 elements")
                if w in (390, 1280):
                    if args.native_only:
                        for error in check_native_keyboard(page):
                            failures.append(f"{name} {w} {theme}: {error}")
                    else:
                        page.keyboard.press("Tab")
                        page.keyboard.press("Tab")
                        f = page.evaluate(FOCUS)
                        if f != "ok":
                            failures.append(f"{name} {w} {theme}: focus {f}")
                if w in (390, 1280):
                    if args.native_only:
                        page.evaluate(axe)
                    else:
                        page.add_script_tag(content=axe)
                    res = page.evaluate("""async () => { const r = await axe.run(document, {runOnly: {type: 'tag', values: ['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa']}}); return r.violations.map(v => v.id + ' (' + v.impact + '): ' + v.nodes.slice(0,3).map(n => n.target.join(' ')).join(' | ')); }""")
                    for v in res:
                        failures.append(f"{name} {w} {theme}: axe {v}")
                if w <= 390:
                    wide = page.evaluate(STRETCH, LONG)
                    if wide > 0:
                        failures.append(f"{name} {w} {theme}: a long Lean name makes it scroll sideways by {wide} px")
            ctx.close()
    b.close()

for f in failures:
    print("FAIL", f)
print(f"{len(failures)} problems in {len(pages)} page types x {len(widths)} widths x {len(themes)} themes")
sys.exit(1 if failures else 0)

