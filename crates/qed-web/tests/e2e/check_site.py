"""End-to-end checks of the site in Chrome: every page type at 320, 390, 768, 1280 and 1920 px, in
light and dark. For each it checks that the page does not scroll sideways, also once a 190-character
Lean name fills its breadcrumb and headings at 320 and 390 px, that controls are at
least 24 px tall and wide, that focus is visible, that there is one h1, and runs axe-core
(WCAG 2.2 A and AA rules). On the theorem page the Cite tabs must follow the WAI-ARIA tabs pattern
by keyboard. Without JavaScript, the theorem, run and log pages must show none of the controls the
script reveals and keep every copyable block in the tab order, and every citation format shows.
Screenshots go to OUTDIR.

  python3 -I check_site.py BASE_URL OUTDIR AXE_JS [--quick]

Exit status 1 if any page fails a check. Needs Playwright for Python and Chrome.
"""
import json, os, sys, urllib.parse, urllib.request
from playwright.sync_api import sync_playwright

base, out, axe_path = sys.argv[1].rstrip("/"), sys.argv[2], sys.argv[3]
quick = "--quick" in sys.argv
os.makedirs(out, exist_ok=True)
axe = open(axe_path).read()

def first(path, prefix):
    html = urllib.request.urlopen(base + path).read().decode()
    i = html.find('href="' + prefix)
    return html[i + 6: html.find('"', i + 6)] if i >= 0 else None

theorem = first("/p/mathlib", "/t/")
run = first("/log", "/v/")
submission = None
api = json.loads(urllib.request.urlopen(base + "/api/v1/status").read())
pages = {
    "home": "/", "theorem": theorem, "theorem-conditional": "/t/qed-dev-native/QedNative.fib_thirty",
    "theorem-unlisted": "/t/qed-dev-broken/QedBroken.lt_double", "project": "/p/mathlib", "projects": "/p",
    "build": first("/p/mathlib", "/p/mathlib/b/"), "source": "/s/mathlib", "sources": "/s", "fields": "/f",
    "field": "/f/mathematics/number-theory", "field-empty": "/f/physics", "search": "/search?q=prime",
    "search-empty": "/search", "run": run, "log": "/log", "log-entry": "/log/1", "submit": "/submit",
    "submission": "/submit/00000000-0000-4000-8000-000000000001", "about": "/about", "api": "/api",
    "mcp": "/mcp", "status": "/status", "data": "/data", "witness": "/witness", "not-found": "/no/such/page",
    "project-namespace": "/p/mathlib?ns=Nat", "project-modules": "/p/mathlib?module=Mathlib",
    "theorem-pair": first("/p/open-math-agents", "/t/"),
    "statement": "/search?mode=statement&statement=theorem+t+(p+%3A+%E2%84%95)+(hp+%3A+p.Prime)+%3A+2+%E2%89%A4+p",
}
# A disproof's page, and the statement it refutes asked as "Already proved?", which lists it.
pairs = json.loads(urllib.request.urlopen(base + "/api/v1/theorems?project=open-math-agents&limit=100").read())
disproof = next((i for i in pairs["items"] if i.get("polarity") == "disproof"), None)
if disproof:
    pages["theorem-disproof"] = "/t/" + disproof["slug"].split("/", 1)[0] + "/" + urllib.parse.quote(disproof["name"], safe=".'")
    refuted = disproof["statement"].split(": ¬", 1)[-1]
    pages["statement-disproved"] = "/search?mode=statement&statement=" + urllib.parse.quote(refuted)
widths = [390, 1280] if quick else [320, 390, 768, 1280, 1920]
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
  return document.documentElement.scrollWidth - window.innerWidth;
}"""

# The Cite tabs by keyboard: one panel shows; the arrow keys, Home and End move the selection and
# the focus; Tab leaves the tab list for the panel.
TABS = """async () => {
  const tabs = [...document.querySelectorAll('[role=tablist][aria-label="Citation formats"] [role=tab]')];
  const list = document.querySelector('[role=tablist][aria-label="Citation formats"]');
  const out = [];
  if (!list || list.hidden || tabs.length !== 4) return ['no visible tab list of 4 tabs'];
  const shown = () => tabs.map(t => !document.getElementById(t.getAttribute('aria-controls')).hidden);
  const state = () => tabs.findIndex(t => t.getAttribute('aria-selected') === 'true');
  const key = (k) => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', {key: k, bubbles: true}));
  if (JSON.stringify(shown()) !== '[true,false,false,false]') out.push('panels shown at start: ' + shown());
  tabs[0].focus();
  for (const [k, want] of [['ArrowRight', 1], ['ArrowRight', 2], ['End', 3], ['ArrowRight', 0], ['ArrowLeft', 3], ['Home', 0]]) {
    key(k);
    if (state() !== want || document.activeElement !== tabs[want]) out.push(k + ' selects ' + state() + ', want ' + want);
    if (shown().filter(Boolean).length !== 1 || !shown()[want]) out.push(k + ' shows ' + shown());
    if (tabs.some((t, i) => t.tabIndex !== (i === want ? 0 : -1))) out.push(k + ': tabindex not roving');
  }
  return out;
}"""

FOCUS = """() => {
  const el = document.activeElement; if (!el || el === document.body) return 'none';
  const s = getComputedStyle(el);
  return (s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) >= 2) ? 'ok' : ('no ring on ' + el.tagName);
}"""

with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    for theme in themes:
        for w in widths:
            ctx = b.new_context(viewport={"width": w, "height": 900}, color_scheme=theme, bypass_csp=True)
            page = ctx.new_page()
            for name, path in pages.items():
                if not path:
                    continue
                page.goto(base + path, wait_until="networkidle")
                page.screenshot(path=os.path.join(out, f"{name}_{w}_{theme}.png"), full_page=True)
                r = page.evaluate(CHECK)
                if r["overflow"] > 0:
                    failures.append(f"{name} {w} {theme}: scrolls sideways by {r['overflow']} px")
                if r["small"]:
                    failures.append(f"{name} {w} {theme}: targets under 24 px: {', '.join(r['small'][:5])}")
                if r["h1"] != 1:
                    failures.append(f"{name} {w} {theme}: {r['h1']} h1 elements")
                if w in (390, 1280):
                    page.keyboard.press("Tab")
                    page.keyboard.press("Tab")
                    f = page.evaluate(FOCUS)
                    if f != "ok":
                        failures.append(f"{name} {w} {theme}: focus {f}")
                if w in (390, 1280) and name == "theorem":
                    for t in page.evaluate(TABS):
                        failures.append(f"{name} {w} {theme}: Cite tabs: {t}")
                    page.focus("#tab-cite-bib")
                    page.keyboard.press("Tab")
                    inside = page.evaluate("() => !!document.activeElement.closest('#panel-cite-bib')")
                    if not inside:
                        failures.append(f"{name} {w} {theme}: Tab from the Cite tabs does not reach the panel")
                    if page.evaluate(FOCUS) != "ok":
                        failures.append(f"{name} {w} {theme}: no focus ring in the Cite panel")
                if w in (390, 1280):
                    page.add_script_tag(content=axe)
                    res = page.evaluate("""async () => { const r = await axe.run(document, {runOnly: {type: 'tag', values: ['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa']}}); return r.violations.map(v => v.id + ' (' + v.impact + '): ' + v.nodes.slice(0,3).map(n => n.target.join(' ')).join(' | ')); }""")
                    for v in res:
                        failures.append(f"{name} {w} {theme}: axe {v}")
                if w <= 390:
                    wide = page.evaluate(STRETCH, LONG)
                    if wide > 0:
                        failures.append(f"{name} {w} {theme}: a long Lean name makes it scroll sideways by {wide} px")
            ctx.close()
    # Without the script, the controls it reveals (copy buttons, find in a log) take no space and
    # no focus, and every copyable block can still be focused and selected.
    ctx = b.new_context(viewport={"width": 390, "height": 900}, java_script_enabled=False)
    page = ctx.new_page()
    for name in ("theorem", "run", "log"):
        if not pages.get(name):
            continue
        page.goto(base + pages[name])
        shown = page.evaluate("() => [...document.querySelectorAll('[hidden]')].filter(e => e.getClientRects().length).map(e => e.getAttribute('data-copy') || e.tagName)")
        if shown:
            failures.append(f"{name} without JavaScript: hidden controls show: {', '.join(shown[:5])}")
        stuck = page.evaluate("() => [...document.querySelectorAll('pre[id]')].filter(e => e.tabIndex !== 0).map(e => e.id)")
        if stuck:
            failures.append(f"{name} without JavaScript: blocks the keyboard cannot reach: {', '.join(stuck[:5])}")
        if name == "theorem":
            unseen = page.evaluate("() => ['cite-bib', 'cite-ris', 'cite-csl', 'cite-text'].filter(id => !document.getElementById(id) || !document.getElementById(id).getClientRects().length)")
            if unseen:
                failures.append(f"{name} without JavaScript: citation formats that do not show: {', '.join(unseen)}")
    ctx.close()
    b.close()

for f in failures:
    print("FAIL", f)
print(f"{len(failures)} problems in {len(pages)} page types x {len(widths)} widths x {len(themes)} themes")
sys.exit(1 if failures else 0)
