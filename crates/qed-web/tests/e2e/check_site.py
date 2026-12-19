"""End-to-end checks of the site in Chrome: every page type at 320, 390, 768, 1280 and 1920 px, in
light and dark. For each it checks that the page does not scroll sideways, also once a 190-character
Lean name fills its breadcrumb and headings at 320 and 390 px, that controls are at
least 24 px tall and wide, that focus is visible, that there is one h1, and runs axe-core
(WCAG 2.2 A and AA rules). Screenshots go to OUTDIR.

  python3 -I check_site.py BASE_URL OUTDIR AXE_JS [--quick]

With QED_E2E_COOKIE set to "name=value" (a session cookie of a development account), it also
visits the signed-in home and /settings with that cookie.

For public production, pass --production and a --release UUID from a published native smoke.
The check discovers a listed theorem in that exact public release, or uses --theorem if given.
It visits public pages at 390 and 1280 px in light and dark without signing in.

Exit status 1 if any page fails a check. Needs Playwright for Python and Chrome.
"""
import argparse
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import re
import struct
import sys
from tempfile import TemporaryDirectory
import urllib.parse
import urllib.request
import uuid
import zipfile

from playwright.sync_api import Error as BrowserError, sync_playwright

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("base_url")
parser.add_argument("out")
parser.add_argument("axe_js", type=Path)
parser.add_argument("--quick", action="store_true")
parser.add_argument("--chrome-executable", type=Path, default=Path("/usr/bin/google-chrome"),
                    help="path to the Chrome binary when it is outside /usr/bin")
parser.add_argument("--production", action="store_true",
                    help="check public pages and a published native release without signing in")
parser.add_argument("--allow-http-loopback", action="store_true")
parser.add_argument("--loopback-tls-port", type=int,
                    help="map the approved QED origin to this unprivileged loopback bridge port")
parser.add_argument("--loopback-tls-spki",
                    help="one base64 SHA-256 SPKI fingerprint from the loopback bridge")
parser.add_argument("--release", type=uuid.UUID)
parser.add_argument("--theorem")
args = parser.parse_args()

base, out = args.base_url.rstrip("/"), args.out
if args.production and not args.release:
    parser.error("--production requires --release from a published native smoke")
loopback_tls = args.loopback_tls_port is not None or args.loopback_tls_spki is not None
chrome_args = ["--no-sandbox"]
if loopback_tls:
    if (
        not args.production
        or base not in {"https://qedsquare.com", "https://qed.so"}
        or args.allow_http_loopback
        or args.loopback_tls_port is None
        or not 1024 <= args.loopback_tls_port <= 65535
        or not re.fullmatch(r"[A-Za-z0-9+/]{43}=", args.loopback_tls_spki or "")
    ):
        parser.error("held TLS requires --production, an approved QED origin, a loopback port and exactly one SPKI fingerprint")
    chrome_args += [
        "--no-proxy-server",
        f"--host-resolver-rules=MAP {urllib.parse.urlsplit(base).hostname} 127.0.0.1:{args.loopback_tls_port}",
        f"--ignore-certificate-errors-spki-list={args.loopback_tls_spki}",
    ]
if args.production:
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
        parser.error("use HTTPS, or enable loopback HTTP for local testing")
os.makedirs(out, exist_ok=True)
try:
    axe = args.axe_js.read_text()
except (OSError, UnicodeError):
    if args.production:
        parser.error("could not read axe-core JavaScript")
    raise


def production_json(request, path, label):
    try:
        response = request.get(base + path, max_redirects=0, timeout=15000)
        if response.status != 200:
            sys.exit(f"Public {label} lookup returned HTTP {response.status}.")
        result = response.json()
    except (BrowserError, ValueError):
        sys.exit(f"The public {label} API did not return a readable JSON response.")
    if not isinstance(result, dict):
        sys.exit(f"The public {label} API did not return the expected record.")
    return result


def production_pages(request):
    release = f"/r/{args.release}"
    result = production_json(request, f"/api/v1/native/releases/{args.release}", "release")
    if (
        result.get("id") != str(args.release)
        or result.get("withdrawn") is not False
        or not isinstance(result.get("results"), list)
    ):
        sys.exit("The public release API did not identify the expected active release.")
    names = [
        item["name"] for item in result["results"]
        if isinstance(item, dict) and item.get("status") in ("verified", "conditional")
        and isinstance(item.get("name"), str) and item["name"] not in ("", ".", "..")
    ]
    if not names:
        sys.exit("The public release has no listed theorem to check.")
    theorem = args.theorem if args.theorem is not None else names[0]
    if theorem not in names:
        sys.exit("The selected theorem is absent from the public release's listed results.")
    proof = urllib.parse.quote(theorem, safe="")
    return {
        "home": "/", "revision": release, "theorem-connections": f"{release}/theorems/{proof}",
        "explore": "/explore", "search": f"/explore?q={proof}", "statement": "/search?mode=statement",
        "workspace-sign-in": "/workspace", "connect": "/connect", "about": "/about", "press": "/press",
        "toolchains": "/toolchains", "not-found": "/no/such/page",
    }


COURSE = "/learn/lean-4-from-scratch"
shapes = False


def first(path, prefix):
    html = urllib.request.urlopen(base + path).read().decode()
    i = html.find('href="' + prefix)
    return html[i + 6: html.find('"', i + 6)] if i >= 0 else None

if args.production:
    pages = {}
else:
    theorem = first("/explore", "/leanprover-community/mathlib4/")
    run = first(theorem, "/runs/")
    pages = {
        "home": "/", "theorem": theorem, "theorem-conditional": "/t/qed-dev-native/QedNative.fib_thirty",
        "theorem-unlisted": "/t/qed-dev-broken/QedBroken.lt_double", "explore": "/explore",
        "explore-search": "/explore?q=prime",
        "explore-filtered": "/explore?q=prime&field=mathematics/arithmetic&status=verified&sort=used",
        "explore-empty": "/explore?q=zzqqxxnothing", "run": run, "workspace-sign-in": "/workspace",
        "connect": "/connect", "about": "/about", "press": "/press", "toolchains": "/toolchains",
        "not-found": "/no/such/page", "profile": "/leanprover-community", "profile-results": "/leanprover-community/results",
        "project": "/leanprover-community/mathlib4",
        "project-search": "/explore?q=prime&project=leanprover-community/mathlib4", "project-runs": "/leanprover-community/mathlib4/-/runs",
        "theorem-pair": first("/lefttosolve2", "/t/"),
        "learn": "/learn/lean-4-from-scratch", "learn-episode": "/learn/lean-4-from-scratch/1.2",
        "learn-task": "/learn/lean-4-from-scratch/1.2/1",
        "statement": "/search?mode=statement&statement=theorem+t+(p+%3A+%E2%84%95)+(hp+%3A+p.Prime)+%3A+2+%E2%89%A4+p",
    }
    # A disproof's page, and the statement it refutes asked as "Already proved?", which lists it as
    # a negation candidate.
    pairs = json.loads(urllib.request.urlopen(base + "/api/v1/theorems?limit=100").read())
    disproof = next((i for i in pairs["items"] if i.get("polarity") == "disproof"), None)
    if disproof:
        pages["theorem-disproof"] = "/t/" + disproof["slug"].split("/", 1)[0] + "/" + urllib.parse.quote(disproof["name"], safe=".'")
        refuted = disproof["statement"].split(": ¬", 1)[-1]
        pages["statement-negation"] = "/search?mode=statement&statement=" + urllib.parse.quote(refuted)
    # With the fixture of every task shape (QED_DEV_COURSE, docs/learn.md), one episode per shape.
    shapes = "data-kind=\"registry\"" in urllib.request.urlopen(base + COURSE + "/4.5").read().decode()
    if shapes:
        for code in ["0.2", "1.3", "3.3", "4.1", "4.5", "5.2", "C.3", "M.7", "P.1"]:
            pages["learn-" + code] = COURSE + "/" + code
# The pages that need a session. The cookie comes from the environment, never from a flag, so that
# it stays out of the process list.
signed_in_pages = {}
cookie_pair = os.environ.get("QED_E2E_COOKIE", "")
if cookie_pair and not args.production:
    cookie_name, _, cookie_value = cookie_pair.partition("=")
    if not cookie_name or not cookie_value:
        parser.error("QED_E2E_COOKIE must be name=value")
    signed_in_pages = {"home-signed-in": "/", "settings": "/settings"}
widths = [390, 1280] if args.quick or args.production else [320, 390, 768, 1280, 1920]
themes = ["light", "dark"]
failures = []

# Chromium can give closed details content rectangles even though it cannot receive focus.
DETAILS_VISIBLE = """(el) => {
  for (let details = el.closest('details:not([open])'); details;
       details = details.parentElement?.closest('details:not([open])')) {
    if (!details.querySelector(':scope > summary')?.contains(el)) return false;
  }
  return true;
}"""

CHECK = """() => {
  const detailsVisible = """ + DETAILS_VISIBLE + """;
  const res = {overflow: document.documentElement.scrollWidth - window.innerWidth, small: [], h1: document.querySelectorAll('h1').length};
  for (const el of document.querySelectorAll('button, input, select, textarea, .nav a, .pager a, summary, .btn, #qed-press a[download]')) {
    const r = el.getBoundingClientRect(), s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden' || el.hidden ||
        r.width === 0 || !detailsVisible(el)) continue;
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
  const detailsVisible = """ + DETAILS_VISIBLE + """;
  const selectors = 'a[href], button, input, select, textarea, summary, [tabindex="0"]';
  const visible = [...document.querySelectorAll(selectors)].filter(el =>
    el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length &&
    getComputedStyle(el).visibility === 'visible' && detailsVisible(el));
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


def check_home_safe_areas(page, label):
    """Exercise cutout insets and short windows without changing the device settings."""
    viewport = page.viewport_size
    properties = [f"--qs-safe-{side}" for side in ("top", "right", "bottom", "left")]
    previous = page.evaluate("""properties => {
      const root = document.getElementById('qed-home');
      return properties.map(name => root.style.getPropertyValue(name));
    }""", properties)
    try:
        for height in (viewport["height"], 480):
            page.set_viewport_size({"width": viewport["width"], "height": height})
            result = page.evaluate("""() => {
              const root = document.getElementById('qed-home');
              for (const [side, value] of Object.entries({top:47,right:47,bottom:34,left:47}))
                root.style.setProperty('--qs-safe-' + side, value + 'px');
              root.querySelector('.qs-skip').focus();
              const targets = [...root.querySelectorAll('.qs-header a, .qs-footer a, .qs-pause:not([hidden]), .qs-skip, .qs-search')];
              const outside = targets.filter(el => {
                const r = el.getBoundingClientRect();
                return r.top < 46.5 || r.bottom > innerHeight - 33.5 ||
                  r.left < 46.5 || r.right > innerWidth - 46.5;
              }).map(el => el.getAttribute('aria-label') || el.textContent.trim());
              const section = root.querySelector('.qed-milky-canvas > section');
              return {outside, scroll: document.documentElement.scrollHeight > innerHeight + 1,
                cropped: section && Math.abs(section.getBoundingClientRect().height - root.getBoundingClientRect().height) > 1};
            }""")
            if result["outside"] or result["scroll"] or result["cropped"]:
                failures.append(f"{label}: safe-area layout at {height}px: {result}")
    finally:
        page.set_viewport_size(viewport)
        page.evaluate("""({properties, previous}) => {
          const root = document.getElementById('qed-home');
          properties.forEach((name, index) => previous[index] ?
            root.style.setProperty(name, previous[index]) : root.style.removeProperty(name));
          root.querySelector('.qs-skip').blur();
        }""", {"properties": properties, "previous": previous})

def check_about_contents(page, label):
    """The section index follows reading position and native navigation."""
    expected = "publishing"

    def current(section):
        nonlocal expected
        expected = section
        page.wait_for_function("""id => {
          const links = document.querySelectorAll('.qa-contents a[aria-current="location"]');
          return links.length === 1 && links[0].hash === '#' + id &&
            getComputedStyle(links[0]).textDecorationLine.includes('underline');
        }""", arg=section, timeout=3000)

    try:
        page.evaluate("() => { document.activeElement?.blur(); scrollTo(0, 0); }")
        current("publishing")
        page.evaluate("() => document.getElementById('reading').scrollIntoView()")
        current("reading")
        page.evaluate("() => document.getElementById('checks').scrollIntoView()")
        current("checks")
        page.evaluate("() => scrollTo(0, document.documentElement.scrollHeight)")
        current("faq")
        page.goto(page.url.split("#")[0] + "#not")
        current("not")
        page.evaluate('''() => document.querySelector('.qa-contents a[href="#licences"]').focus()''')
        page.keyboard.press("Enter")
        current("licences")
    except BrowserError:
        failures.append(f"{label}: section index did not highlight {expected}")
    finally:
        page.evaluate("""() => {
          history.replaceState(null, '', location.pathname);
          document.activeElement?.blur();
          scrollTo(0, 0);
        }""")


def check_press_assets(page, label, download_files):
    for error in check_native_keyboard(page):
        failures.append(f"{label}: {error}")
    images = page.locator(".press-preview img")
    if images.count() != 3 or not all(images.evaluate_all(
        "imgs => imgs.map(img => img.complete && img.naturalWidth > 0)"
    )):
        failures.append(f"{label}: a logo specimen did not load")
    if not download_files:
        return
    names = {
        "qed-wordmark-on-light.svg", "qed-wordmark-on-light.png",
        "qed-wordmark-on-dark.svg", "qed-wordmark-on-dark.png",
        "qed-compact-mark.svg", "qed-compact-mark.png", "qed-media-kit.zip",
    }
    downloaded = {}
    for link in page.locator("main a[download]").all():
        name = link.get_attribute("href").rsplit("/", 1)[-1]
        if name not in names:
            failures.append(f"{label}: unexpected asset {name}")
            continue
        with page.expect_download() as event:
            link.press("Enter")
        download = event.value
        if download.suggested_filename != name:
            failures.append(f"{label}: unexpected filename for {name}")
        downloaded[name] = Path(download.path()).read_bytes()
    if set(downloaded) != names:
        failures.append(f"{label}: incomplete media kit downloads")
        return
    for name, dimensions in (
        ("qed-wordmark-on-light.png", (1200, 415)),
        ("qed-wordmark-on-dark.png", (1200, 415)),
        ("qed-compact-mark.png", (512, 512)),
    ):
        png = downloaded[name]
        if (len(png) < 26 or png[:8] != b"\x89PNG\r\n\x1a\n"
                or struct.unpack(">II", png[16:24]) != dimensions):
            failures.append(f"{label}: {name} has the wrong PNG dimensions")
        elif "wordmark" in name and png[25] != 6:
            failures.append(f"{label}: {name} has no RGBA channel")
    favicon = page.request.get(base + "/static/favicon.svg")
    if not favicon.ok or favicon.body() != downloaded["qed-compact-mark.svg"]:
        failures.append(f"{label}: compact mark differs from the site favicon")
    try:
        with zipfile.ZipFile(io.BytesIO(downloaded.pop("qed-media-kit.zip"))) as archive:
            if set(archive.namelist()) != set(downloaded) | {"README.txt"}:
                failures.append(f"{label}: media kit archive has the wrong contents")
            for name, data in downloaded.items():
                if archive.read(name) != data:
                    failures.append(f"{label}: {name} differs from the archive")
    except (zipfile.BadZipFile, KeyError):
        failures.append(f"{label}: invalid media kit archive")


def check_suggestions(page, label):
    """The suggestions under Explore's search field: a combobox list box that the arrow keys move
    through, that copies a search into the field, and that Escape closes, restoring the text."""
    field = page.locator("#xq")
    field.fill("")
    field.focus()
    page.keyboard.type("prim", delay=40)
    try:
        page.wait_for_selector("#xq-sg:not([hidden]) [role=option]", timeout=5000)
    except BrowserError:
        failures.append(f"{label}: no suggestions for prim")
        return
    if field.get_attribute("role") != "combobox" or field.get_attribute("aria-expanded") != "true":
        failures.append(f"{label}: the search field is not an expanded combobox")
    if field.get_attribute("aria-controls") != "xq-sg":
        failures.append(f"{label}: the search field does not name its list box")
    overflow = page.evaluate(CHECK)["overflow"]
    if overflow > 0:
        failures.append(f"{label}: the open suggestions scroll sideways by {overflow} px")
    # check_page has loaded axe into the page.
    open_violations = page.evaluate("""async () => (await axe.run(document, {runOnly: {type: 'tag',
        values: ['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa']}})).violations.map(v => v.id)""")
    for v in open_violations:
        failures.append(f"{label}: axe with suggestions open: {v}")
    page.keyboard.press("ArrowDown")
    active = field.get_attribute("aria-activedescendant")
    first = page.locator("#xq-sg [role=option]").first
    if not active or first.get_attribute("id") != active or first.get_attribute("aria-selected") != "true":
        failures.append(f"{label}: ArrowDown did not make the first suggestion active")
    if first.get_attribute("data-kind") == "q" and field.input_value() != first.get_attribute("data-value"):
        failures.append(f"{label}: the active search was not copied into the field")
    page.keyboard.press("Escape")
    if field.input_value() != "prim" or field.get_attribute("aria-expanded") != "false":
        failures.append(f"{label}: Escape did not close the suggestions and restore the text")
    field.fill("")


def check_header_search(page, label):
    """The header's search field: "/" from the page focuses it, typing opens the suggestions, and
    Escape closes them."""
    page.locator("body").click(position={"x": 1, "y": 1})
    page.keyboard.press("/")
    if page.evaluate("document.activeElement && document.activeElement.id") != "qa-q":
        failures.append(f"{label}: / did not focus the header's search field")
        return
    page.keyboard.type("nat", delay=40)
    try:
        page.wait_for_selector("#qa-q-sg[role=listbox]:not([hidden]) [role=option]", timeout=5000)
    except BrowserError:
        failures.append(f"{label}: no suggestions under the header's search field for nat")
        return
    page.keyboard.press("Escape")
    if page.locator("#qa-q-sg").is_visible() or page.locator("#qa-q").get_attribute("aria-expanded") != "false":
        failures.append(f"{label}: Escape did not close the header's suggestions")
    page.locator("#qa-q").fill("")


def check_slash_in_text(page, label):
    """"/" typed into a text area stays in it: the search shortcut leaves text fields alone."""
    page.locator("details:has(#d-body) > summary").click()
    body = page.locator("#d-body")
    body.fill("a")
    body.focus()
    page.keyboard.press("/")
    if not body.input_value().endswith("/"):
        failures.append(f"{label}: / typed in the discussion form did not reach the text area")
    if page.evaluate("document.activeElement && document.activeElement.id") != "d-body":
        failures.append(f"{label}: / typed in the discussion form moved the focus")
    body.fill("")


def check_page(page, name, width, theme, *, mask=(), stretch=True):
    label = f"{name} {width} {theme}"
    page.screenshot(path=os.path.join(out, f"{name}_{width}_{theme}.png"),
                    full_page=True, mask=list(mask))
    size = page.evaluate(CHECK)
    if size["overflow"] > 0:
        failures.append(f"{label}: scrolls sideways by {size['overflow']} px")
    if size["small"]:
        failures.append(f"{label}: targets under 24 px: {', '.join(size['small'][:5])}")
    if size["h1"] != 1:
        failures.append(f"{label}: {size['h1']} h1 elements")
    if width in (390, 1280):
        page.keyboard.press("Tab")
        page.keyboard.press("Tab")
        focus = page.evaluate(FOCUS)
        if focus != "ok":
            failures.append(f"{label}: focus {focus}")
        if args.production:
            page.evaluate(axe)
        else:
            page.add_script_tag(content=axe)
        violations = page.evaluate("""async () => {
          const result = await axe.run(document, {runOnly: {type: 'tag',
            values: ['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa']}});
          return result.violations.map(v => v.id + ' (' + v.impact + '): ' +
            v.nodes.slice(0,3).map(n => n.target.join(' ')).join(' | '));
        }""")
        for violation in violations:
            failures.append(f"{label}: axe {violation}")
    if name == "home" and width in (390, 1280):
        check_home_safe_areas(page, label)
    if name == "about" and width in (390, 1280):
        check_about_contents(page, label)
    if name == "press" and width in (390, 1280):
        check_press_assets(page, label, width == 390 and theme == "light")
    if name == "explore" and width in (390, 1280):
        check_suggestions(page, label)
    if name == "about" and width == 1280:
        check_header_search(page, label)
    if name == "theorem" and width == 1280:
        check_slash_in_text(page, label)
    if stretch and width <= 390:
        wide = page.evaluate(STRETCH, LONG)
        if wide > 0:
            failures.append(f"{label}: a long Lean name makes it scroll sideways by {wide} px")


SOLVED = {"id": "c1", "task": "1.3.1", "state": "done", "outcome": "solved", "created_at": "2026-12-18T10:00:00Z",
          "lean": "Lean 4.36.0", "theorems": ["add_comm'"], "steps": [], "outputs": [],
          "marks": [{"name": "Lean default", "verdict": "accepted", "class": "acc"},
                    {"name": "nanoda", "verdict": "accepted", "class": "acc"}],
          "kernels_text": "Kernels: Lean default and nanoda accepted.", "accepted": "2 of 2 counted kernels accepted",
          "axioms_text": "Axioms: none.", "log": {"seq": 7, "url": "/api/v1/log/entries/7"}}


EARLY = {"id": "c1", "task": "1.3.1", "state": "done", "outcome": "failed", "created_at": "2026-12-18T10:00:00Z",
         "lean": "Lean 4.36.0", "steps": [], "outputs": [], "log": None,
         "detail": "The line before your code: unsolved goals\nm n : Nat\n⊢ m + n = n + m",
         "region": "  intro h\n  simp\n\n",
         "error": {"line": None, "at_end": True, "plain": "Your proof ends before the goal is proved.",
                   "message": "unsolved goals\nm n : Nat\n⊢ m + n = n + m", "goal": "m n : Nat\n⊢ m + n = n + m"}}


def check_course_page(browser):
    """The course page for a learner with progress: the count, Continue, the one Up next row and
    the certificate's foot line come from the learner's progress, which a stand-in serves."""
    real = json.loads(urllib.request.urlopen(urllib.request.Request(
        base + COURSE + "/progress", headers={"Accept": "application/json"})).read())
    html = urllib.request.urlopen(base + COURSE).read().decode()
    rows = re.findall(r'data-ep="([^"]+)" data-tasks="(\d+)"', html)
    with_tasks = [(code, int(n)) for code, n in rows if int(n) > 0]
    if len(with_tasks) < 2:
        failures.append("course page: fewer than two episodes with tasks")
        return
    # Every task of the first episode with tasks solved: Continue goes to the next one.
    (first, n), (target, _) = with_tasks[0], with_tasks[1]
    done = [f"{first}.{i}" for i in range(1, n + 1)]
    part = dict(real["parts"][0], solved=len(done))
    fake = dict(real, done=done, solved=done, watched=[], parts=[part] + real["parts"][1:],
                modules=[dict(m, done=False) for m in real["modules"]])
    for width in (390, 1280):
        ctx = new_browser_context(browser, viewport={"width": width, "height": 900}, bypass_csp=True)
        page = ctx.new_page()
        page.route("**" + COURSE + "/progress*", lambda r: r.fulfill(
            status=200, content_type="application/json", body=json.dumps(fake)))
        page.goto(base + COURSE, wait_until="networkidle")
        label = f"course page {width}"
        got = page.evaluate("""() => ({
          qual: document.querySelector('[data-qual]').textContent,
          go: document.querySelector('[data-go]').textContent,
          href: document.querySelector('[data-go]').getAttribute('href'),
          next: [...document.querySelectorAll('.lr-row.next')].map(r => r.dataset.ep),
          foot: document.querySelector('[data-count]').textContent,
          squares: document.querySelectorAll('.lr-eps .lr-sq').length,
          bar: document.querySelectorAll('[data-bar] i').length,
        })""")
        want = {
            "qual": f"{len(done)} of {part['tasks']} tasks done",
            "go": f"Continue with {target}", "href": f"{COURSE}/{target}", "next": [target],
            "foot": f"{len(done)} of {part['tasks']} tasks solved", "squares": 1,
            "bar": len(real["modules"]),
        }
        for k, v in want.items():
            if got[k] != v:
                failures.append(f"{label}: {k} is {got[k]!r}, not {v!r}")
        page.evaluate(axe)
        violations = page.evaluate("""async () => (await axe.run(document, {runOnly: {type: 'tag',
            values: ['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa']}})).violations.map(v => v.id)""")
        for v in violations:
            failures.append(f"{label}: axe {v}")
        if page.evaluate("document.documentElement.scrollWidth - innerWidth") > 0:
            failures.append(f"{label}: scrolls sideways")
        page.screenshot(path=f"{out}/course-progress-{width}.png")
        ctx.close()
    # Everything on the path done: no Continue and no Up next row; a guest has no empty bar.
    path = [c for c, _ in rows if c[0] not in ("M", "P")]
    every = [f"{c}.{i}" for c, n in rows for i in range(1, int(n) + 1)]
    part = dict(real["parts"][0], solved=real["parts"][0]["tasks"])
    finished = dict(real, done=every, solved=every, watched=path, parts=[part] + real["parts"][1:],
                    modules=[dict(m, done=True) for m in real["modules"]])
    ctx = new_browser_context(browser, viewport={"width": 1280, "height": 900}, bypass_csp=True)
    page = ctx.new_page()
    page.goto(base + COURSE, wait_until="networkidle")
    if page.evaluate("getComputedStyle(document.querySelector('[data-bar]')).display") != "none":
        failures.append("course page guest: the empty progress bar takes space")
    page.route("**" + COURSE + "/progress*", lambda r: r.fulfill(
        status=200, content_type="application/json", body=json.dumps(finished)))
    page.goto(base + COURSE, wait_until="networkidle")
    got = page.evaluate("""() => ({
      go: getComputedStyle(document.querySelector('[data-go]')).display,
      next: document.querySelectorAll('.lr-row.next').length,
    })""")
    if got["go"] != "none" or got["next"] != 0:
        failures.append(f"course page, everything done: {got}")
    ctx.close()


def check_course(browser):
    """The course's tasks with the keyboard alone, with a screen reader's names, and without
    JavaScript. Checks are answered by a stand-in for the server: no worker runs here."""
    ctx = new_browser_context(browser, viewport={"width": 390, "height": 900}, bypass_csp=True)
    page = ctx.new_page()
    # Questions, by keyboard only: Tab to an option, arrows choose, Enter sends. The address
    # names the task, which opens it.
    page.goto(base + COURSE + "/0.2#task-3", wait_until="networkidle")
    page.focus("#task-3 input[name=q0]")
    page.keyboard.press("ArrowDown")
    for _ in range(3):  # the next question, past its scrollable Lean
        page.keyboard.press("Tab")
        if page.evaluate("document.activeElement.name") == "q1":
            break
    else:
        failures.append("course: Tab does not move from one question to the next")
    page.keyboard.press("ArrowDown")
    page.keyboard.press("Tab")
    if page.evaluate("document.activeElement.textContent") != "Check answers":
        failures.append("course: Tab does not reach Check answers after the last question")
    page.keyboard.press("Enter")
    page.wait_for_function("document.activeElement.matches('[data-summary]')", timeout=5000)
    summary = page.inner_text("#task-3 [data-summary]")
    if " of 2 right." not in summary:
        failures.append(f"course: the questions' summary reads {summary!r}")
    # Fixed parts are labelled in words, and the region is a native field Tab leaves.
    page.goto(base + COURSE + "/1.3", wait_until="networkidle")
    names = page.evaluate("""() => [...document.querySelectorAll('#task-1 pre')].map(p =>
      (document.getElementById(p.getAttribute('aria-labelledby')) || {}).textContent)""")
    if "QED adds this before your code" not in names:
        failures.append(f"course: the fixed Lean has no label: {names}")
    page.focus("#lr-p1")
    page.keyboard.press("Tab")
    if page.evaluate("document.activeElement.id") == "lr-p1":
        failures.append("course: Tab does not leave the proof field")
    # The result appears in place; the strip has a name that lists each kernel.
    page.route("**/checks", lambda r: r.fulfill(status=202, content_type="application/json",
               body=json.dumps({"id": "c1", "url": COURSE + "/checks/c1", "task": "1.3.1"})))
    page.route("**/checks/c1", lambda r: r.fulfill(status=200, content_type="application/json",
               body=json.dumps(SOLVED)))
    page.click("#task-1 [data-send]")
    page.wait_for_selector("#task-1 .strip[role=img]")
    label = page.get_attribute("#task-1 .strip", "aria-label") or ""
    if "Lean default" not in label or "nanoda" not in label:
        failures.append(f"course: the kernel strip is named {label!r}")
    live = page.inner_text("#task-1 [data-live]")
    if live != "Task 1: solved.":
        failures.append(f"course: the live region says {live!r}")
    # A proof that stops early is the learner's: the end of their code, never "outside your code".
    page.unroute("**/checks/c1")
    page.route("**/checks/c1", lambda r: r.fulfill(status=200, content_type="application/json",
               body=json.dumps(EARLY)))
    page.click("#task-1 [data-send]")
    page.wait_for_selector("#task-1 .lr-lines")
    result = page.inner_text("#task-1 [data-result]")
    if "Your proof ends before the goal is proved." not in result or "The end of your code" not in result:
        failures.append(f"course: a proof that stops early reads {result[:200]!r}")
    rows = page.evaluate("[...document.querySelectorAll('#task-1 .lr-lines .lr-ln')].map(e => e.textContent)")
    if rows != ["1", "2"]:
        failures.append(f"course: the excerpt's gutter reads {rows}")
    # A check the server lost, and a server error while polling: the button works again.
    page.unroute("**/checks/c1")
    page.route("**/checks/c1", lambda r: r.fulfill(status=404, content_type="application/json", body="{}"))
    page.click("#task-1 [data-send]")
    page.wait_for_function("document.querySelector('#task-1 [data-send]').textContent === 'Check with QED'", timeout=5000)
    live = page.inner_text("#task-1 [data-live]")
    if "QED lost track of this check." not in live:
        failures.append(f"course: a lost check is announced as {live!r}")
    calls = []
    def flaky(r):
        calls.append(1)
        if len(calls) == 1:
            r.fulfill(status=503, body="")
        else:
            r.fulfill(status=200, content_type="application/json", body=json.dumps(SOLVED))
    page.unroute("**/checks/c1")
    page.route("**/checks/c1", flaky)
    page.click("#task-1 [data-send]")
    try:
        page.wait_for_selector("#task-1 .strip[role=img]", timeout=10000)
    except BrowserError:
        failures.append("course: a server error while polling is not tried again")
    # A registry trace sends the run the learner read.
    page.goto(base + COURSE + "/4.5", wait_until="networkidle")
    sent = []
    page.route("**/findings", lambda r: (sent.append(r.request.post_data or ""),
               r.fulfill(status=200, content_type="application/json", body=json.dumps({"state": "waiting", "detail": "x"}))))
    form = page.locator("[data-kind=registry] [data-finding]").first
    form.locator("input[name=subject]").fill("Nat.add_comm")
    form.locator("input[name=verification]").fill("/runs/0f82b3b8")
    form.locator("[data-send]").click()
    page.wait_for_timeout(500)
    if not sent or "verification=%2Fruns%2F0f82b3b8" not in sent[0]:
        failures.append(f"course: the registry form's script sends {sent[:1]}")
    ctx.close()
    # Without JavaScript the forms post and the server answers with a page.
    ctx = new_browser_context(browser, viewport={"width": 1280, "height": 900}, java_script_enabled=False)
    page = ctx.new_page()
    page.goto(base + COURSE + "/0.2/3", wait_until="load")
    page.check("#task-3 input[name=q0][value='1']")
    page.click("#task-3 [data-send]")
    page.wait_for_load_state("load")
    body = page.inner_text("main")
    if "Right." not in body or "Choose an answer." not in body:
        failures.append("course: without JavaScript the answers page does not say which is right")
    ctx.close()
    check_episode(browser)


def check_episode(browser):
    """The episode page and a task's own page share one learner's state: drafts, hint rungs and
    solved tasks. A guest is told once, after the first solve, where it is kept."""
    ctx = new_browser_context(browser, viewport={"width": 1280, "height": 900}, bypass_csp=True)
    page = ctx.new_page()
    done = []
    def progress(r):
        r.fulfill(status=200, content_type="application/json", body=json.dumps(
            {"watched": [], "done": done, "open": [], "quizzes": [], "parts": [], "signed_in": False}))
    page.route("**/progress*", progress)
    page.route("**/checks", lambda r: r.fulfill(status=202, content_type="application/json",
               body=json.dumps({"id": "c1", "url": COURSE + "/checks/c1", "task": "1.2.1"})))
    page.route("**/checks/c1", lambda r: r.fulfill(status=200, content_type="application/json",
               body=json.dumps(dict(SOLVED, task="1.2.1"))))
    page.goto(base + COURSE + "/1.2", wait_until="networkidle")
    page.evaluate("localStorage.clear()")
    page.reload(wait_until="networkidle")
    opened = page.evaluate("[...document.querySelectorAll('details.lr-fold')].map(d => d.open)")
    if opened[:1] != [True] or any(opened[1:]):
        failures.append(f"episode: only the first task opens, got {opened}")
    # Each row has one visible "Open on its own", so it is one tab stop, whether open or folded.
    own = page.evaluate("""() => [...document.querySelectorAll('.lr-task')].map(t =>
      [...t.querySelectorAll('.lr-own')].filter(a => a.getClientRects().length && a.tabIndex >= 0 &&
        getComputedStyle(a).visibility === 'visible' && !a.closest('details:not([open]) > .lr-body')).length)""")
    if not own or any(n != 1 for n in own):
        failures.append(f"episode: each row should have one visible Open on its own, got {own}")
    # A draft and an opened hint show on the task's own page.
    page.fill("#lr-p1", "  induction n")
    page.wait_for_timeout(400)
    page.click("#task-1 details[data-hint='1'] > summary")
    page.wait_for_timeout(200)
    page.goto(base + COURSE + "/1.2/1", wait_until="networkidle")
    if page.input_value("#lr-p1") != "  induction n":
        failures.append("task page: the draft from the episode page is not there")
    if not page.evaluate("document.querySelector(\"details[data-hint='1']\").open"):
        failures.append("task page: the hint opened on the episode page is closed")
    # After a solve: what QED checked, the next step, and the guest's note once.
    page.click("#task-1 [data-send]")
    page.wait_for_selector("#task-1 .lr-solved")
    result = page.inner_text("#task-1 .lr-solved")
    for words in ["Solved.", "To solve it: ", "Lean 4.36.0 built", "2 of 2 counted kernels accepted",
                  "Axioms: none.", "Log entry 7"]:
        if words not in result:
            failures.append(f"task page: the result lacks {words!r}: {result!r}")
    if not page.is_visible("[data-then] a"):
        failures.append("task page: no next step after a solve")
    if page.locator("text=Saved in this browser.").count() != 1:
        failures.append("task page: the guest is not told once where the solve is kept")
    page.click("#task-1 [data-send]")
    page.wait_for_timeout(500)
    if page.locator("text=Saved in this browser.").count() != 1:
        failures.append("task page: the guest note shows more than once")
    # Back on the episode, the solved task folds and the next one opens.
    done.append("1.2.1")
    page.goto(base + COURSE + "/1.2", wait_until="networkidle")
    opened = page.evaluate("[...document.querySelectorAll('details.lr-fold')].map(d => d.open)")
    if opened[:2] != [False, True]:
        failures.append(f"episode: with task 1 solved, task 2 should be the open one, got {opened}")
    if page.locator("text=Saved in this browser.").count():
        failures.append("episode: the guest note shows again")
    ctx.close()
    # A signed-in learner never sees the note, and neither does anyone while /progress has not
    # answered; neither case uses up the guest's one note.
    for who, reply in [("signed in", {"status": 200, "content_type": "application/json", "body": json.dumps(
            {"watched": [], "done": [], "open": [], "quizzes": [], "parts": [], "signed_in": True})}),
                       ("progress failed", {"status": 503, "body": ""})]:
        ctx = new_browser_context(browser, viewport={"width": 390, "height": 900}, bypass_csp=True)
        page = ctx.new_page()
        # A handler with two parameters is given the request as the second: bind the reply.
        page.route("**/progress*", (lambda answer: lambda r: r.fulfill(**answer))(reply))
        page.route("**/checks", lambda r: r.fulfill(status=202, content_type="application/json",
                   body=json.dumps({"id": "c1", "url": COURSE + "/checks/c1", "task": "1.2.1"})))
        page.route("**/checks/c1", lambda r: r.fulfill(status=200, content_type="application/json",
                   body=json.dumps(dict(SOLVED, task="1.2.1"))))
        page.goto(base + COURSE + "/1.2/1", wait_until="networkidle")
        page.click("#task-1 [data-send]")
        page.wait_for_selector("#task-1 .lr-solved")
        page.wait_for_timeout(300)
        if page.locator("text=Saved in this browser.").count():
            failures.append(f"task page, {who}: the guest note shows")
        if page.evaluate("localStorage.getItem('qed-learn:lean-4-from-scratch:signin-note')"):
            failures.append(f"task page, {who}: the guest's one note is used up")
        ctx.close()
    check_layout(browser)
    check_corner(browser)


# A stand-in for the YouTube embed: it answers the iframe API's messages as the real player does,
# with no request leaving the machine. play() and pause() drive it from the test.
STUB_PLAYER = """<!doctype html><body style="margin:0;background:#334"><script>
var state = -1, at = 0; window.cmds = [];
function send(info) { parent.postMessage(JSON.stringify({event: "infoDelivery", info: info}), "*"); }
function set(s) { state = s; send({playerState: s, currentTime: at, duration: 600}); }
window.play = function () { set(1); }; window.pause = function () { set(2); };
setInterval(function () { if (state === 1) { at += 0.25; send({currentTime: at, duration: 600}); } }, 250);
addEventListener("message", function (e) {
  var m = JSON.parse(e.data);
  if (m.event === "listening") set(1);
  if (m.event === "command") { cmds.push(m.func); if (m.func === "pauseVideo") set(2); if (m.func === "playVideo") set(1); }
});
</script>"""
YOUTUBE = re.compile(r"^https?://([^/]*\.)?(youtube(-nocookie)?\.com|ytimg\.com|googlevideo\.com)/")


def stub_player(ctx):
    """Every request to YouTube, counted; the embed gets the stand-in."""
    hits = []
    def answer(r):
        hits.append(r.request.url)
        r.fulfill(status=200, content_type="text/html", body=STUB_PLAYER)
    ctx.route(YOUTUBE, answer)
    return hits


def player_frame(page):
    return next(f for f in page.frames if "/embed/" in f.url)


RECTS = """() => {
  const r = (s) => { const e = document.querySelector(s); return e && e.getBoundingClientRect().toJSON(); };
  return {video: r('.lr-video'), task: r('.lr-task'), title: r('.lr-task .lr-tt'), h1: r('.lr-page h1'),
          meta: r('.lr-page > .lr-meta'), tasks: r('.lr-tasks'), work: r('.lr-work')};
}"""


def check_layout(browser):
    """Side by side (spec section 2): a switch at 1200 px and wider, the title and facts across
    the full width, the first task row level with the video, and the choice kept."""
    ctx = new_browser_context(browser, viewport={"width": 1280, "height": 900}, bypass_csp=True)
    hits = stub_player(ctx)
    page = ctx.new_page()
    page.route("**/progress*", lambda r: r.fulfill(status=200, content_type="application/json", body=json.dumps(
        {"watched": [], "done": [], "open": [], "quizzes": [], "parts": [], "signed_in": False})))
    page.goto(base + COURSE + "/1.2", wait_until="networkidle")
    page.evaluate("localStorage.clear()")
    page.reload(wait_until="networkidle")
    switch = page.locator(".lr-top [role=group][aria-label=Layout]")
    if not switch.is_visible():
        failures.append("layout: no switch at 1280 px")
        ctx.close()
        return
    if page.get_attribute(".lr-lay button[value=stacked]", "aria-pressed") != "true":
        failures.append("layout: Stacked is not the first choice")
    page.click("text=Side by side")
    page.wait_for_timeout(200)
    for width in (1280, 1440):
        page.set_viewport_size({"width": width, "height": 900})
        page.evaluate("window.scrollTo(0, 0)")
        page.wait_for_timeout(200)
        r = page.evaluate(RECTS)
        if abs(r["task"]["top"] - r["video"]["top"]) > 1 or abs(r["title"]["top"] - r["video"]["top"]) > 4:
            failures.append(f"layout {width}: the first task row is not level with the video: {r['task']['top']}, {r['title']['top']} against {r['video']['top']}")
        if not (r["tasks"]["left"] > r["video"]["right"] and r["video"]["width"] / r["work"]["width"] > 0.5):
            failures.append(f"layout {width}: the video and the tasks are not side by side: {r}")
        if (r["meta"]["bottom"] > r["video"]["top"] or r["h1"]["right"] <= r["tasks"]["left"]
                or abs(r["meta"]["width"] - r["work"]["width"]) > 1):
            failures.append(f"layout {width}: the title and facts do not run across both columns: {r}")
        page.evaluate("window.scrollTo(0, 700)")
        page.wait_for_timeout(200)
        top = page.evaluate("document.querySelector('.lr-video').getBoundingClientRect().top")
        if not 0 <= top <= 40:
            failures.append(f"layout {width}: the video does not stay at the top while the tasks scroll: {top}")
        if page.evaluate("document.documentElement.scrollWidth - innerWidth") > 0:
            failures.append(f"layout {width}: the page scrolls sideways")
    if page.evaluate("localStorage.getItem('qed-learn:layout')") != "side":
        failures.append("layout: the choice is not stored")
    # A playing video does not float beside the tasks: it is already in view.
    page.evaluate("window.scrollTo(0, 0)")
    page.click(".lr-video a")
    page.wait_for_selector(".lr-video iframe")
    page.wait_for_timeout(500)
    page.evaluate("window.scrollTo(0, document.body.scrollHeight)")
    page.wait_for_timeout(400)
    if page.locator(".lr-float").count():
        failures.append("layout: the corner player appears beside the tasks")
    # Every episode with tasks opens side by side: without a video, and with questions, a registry
    # trace or a pull request. One without tasks has no switch and stays stacked.
    for code in ["1.3", "0.3", "0.2", "4.5", "M.7"]:
        page.goto(base + COURSE + "/" + code, wait_until="networkidle")
        if not page.locator(".lr-page.lr-sbs").count():
            failures.append(f"layout {code}: the stored choice does not apply")
        if page.evaluate("document.documentElement.scrollWidth - innerWidth") > 0:
            failures.append(f"layout {code}: the page scrolls sideways side by side")
        r = page.evaluate(RECTS)
        if r["tasks"] and abs(r["task"]["top"] - r["video"]["top"]) > 1:
            failures.append(f"layout {code}: the first task row is not level with the video")
    page.goto(base + COURSE + "/1.1", wait_until="networkidle")
    if page.locator(".lr-lay").count() or page.locator(".lr-sbs").count():
        failures.append("layout 1.1: an episode without tasks offers the switch")
    # Below 1200 px the switch is hidden and the page is stacked.
    page.set_viewport_size({"width": 1100, "height": 900})
    page.goto(base + COURSE + "/1.2", wait_until="networkidle")
    if switch.is_visible() or page.evaluate("getComputedStyle(document.querySelector('.lr-work')).display") == "grid":
        failures.append("layout: below 1200 px the switch shows or the page is not stacked")
    ctx.close()
    # Without a script there is no switch, and the page is stacked.
    ctx = new_browser_context(browser, viewport={"width": 1280, "height": 900}, java_script_enabled=False)
    page = ctx.new_page()
    page.goto(base + COURSE + "/1.2", wait_until="networkidle")
    if page.locator(".lr-lay").count() or page.evaluate("getComputedStyle(document.querySelector('.lr-work')).display") == "grid":
        failures.append("layout: without a script there is a switch or two columns")
    ctx.close()
    if any(not YOUTUBE.match(h) or "/embed/" not in h for h in hits):
        failures.append(f"layout: a request to YouTube other than the embed: {hits}")


FLOAT = """() => {
  const v = document.querySelector('.lr-video'), bar = document.querySelector('.lr-pip');
  const on = v.classList.contains('lr-float') && !bar.hidden;
  const a = v.getBoundingClientRect(), b = bar.getBoundingClientRect();
  return {on, top: a.top, left: Math.min(a.left, b.left), right: Math.max(a.right, b.right), bottom: b.bottom,
          width: a.width, mark: !!v.querySelector('iframe[data-mark]'), anim: getComputedStyle(v).animationName,
          spot: document.querySelector('.lr-spot').getBoundingClientRect().height, focus: document.activeElement.tagName};
}"""
AWAY = "() => { const s = document.querySelector('.lr-spot'); window.scrollTo(0, s.getBoundingClientRect().bottom + scrollY + 40); }"


def check_corner(browser):
    """The corner player (spec section 4), with a stand-in for YouTube: nothing loads before
    play; the same iframe floats while it plays and its place is out of view, and comes back."""
    for width, height in [(1280, 900), (390, 844)]:
        for motion in ["no-preference", "reduce"]:
            where = f"corner player {width} {motion}"
            ctx = new_browser_context(browser, viewport={"width": width, "height": height}, bypass_csp=True,
                                      reduced_motion=motion)
            hits = stub_player(ctx)
            page = ctx.new_page()
            page.goto(base + COURSE + "/1.2", wait_until="networkidle")
            page.evaluate("localStorage.clear()")
            if hits:
                failures.append(f"{where}: YouTube is asked before play: {hits}")
            page.click(".lr-video a")
            page.wait_for_selector(".lr-video iframe")
            page.wait_for_timeout(600)
            page.evaluate("document.querySelector('.lr-video iframe').dataset.mark = '1'")
            spot = page.evaluate("document.querySelector('.lr-spot').getBoundingClientRect().height")
            if page.evaluate(FLOAT)["on"]:
                failures.append(f"{where}: the player floats while its place is in view")
            page.evaluate(AWAY)
            page.wait_for_timeout(400)
            f = page.evaluate(FLOAT)
            want = 300 if width > 600 else 200
            if not f["on"] or not f["mark"] or abs(f["width"] - want) > 1 or abs(f["spot"] - spot) > 1:
                failures.append(f"{where}: the same player does not float at {want} px, holding its place: {f}")
            if f["right"] > width - 15 or f["bottom"] > height - 15:
                failures.append(f"{where}: the player is not inside the corner: {f}")
            # At the end of the page the next episode's button scrolls clear of the player.
            page.evaluate("window.scrollTo(0, document.documentElement.scrollHeight)")
            page.wait_for_timeout(400)
            f = page.evaluate(FLOAT)
            b = page.evaluate("document.querySelector('.lr-next .xp-btn').getBoundingClientRect().toJSON()")
            if not f["on"] or not (f["bottom"] <= b["top"] or f["top"] >= b["bottom"] or f["right"] <= b["left"] or f["left"] >= b["right"]):
                failures.append(f"{where}: at the end of the page the player covers Go to: player {f}, button {b}")
            if motion == "reduce":
                page.screenshot(path=f"{out}/corner-{width}.png")
            if (f["anim"] == "none") != (motion == "reduce"):
                failures.append(f"{where}: the player's motion is {f['anim']}")
            # Escape inside a field, such as the Lean field, leaves the player playing.
            if page.evaluate("(() => { const t = document.querySelector('#qed-learn textarea, #qed-learn input:not([type=hidden])'); if (t) t.focus({ preventScroll: true }); return !!t; })()"):
                page.keyboard.press("Escape")
                page.wait_for_timeout(300)
                if not page.evaluate(FLOAT)["on"]:
                    failures.append(f"{where}: Escape in a field closes the player")
            # The corner controls follow the page content in focus order.
            page.focus(".lr-next a")
            page.keyboard.press("Tab")
            if page.evaluate("document.activeElement.textContent") != "Back to video":
                failures.append(f"{where}: Back to video does not follow the page in focus order")
            page.keyboard.press("Tab")
            if page.evaluate("document.activeElement.getAttribute('aria-label')") != "Close player":
                failures.append(f"{where}: the close button is not next, named Close player")
            # Escape closes it: paused and back in its place.
            page.keyboard.press("Escape")
            page.wait_for_timeout(300)
            f = page.evaluate(FLOAT)
            if f["on"] or not f["mark"] or "pauseVideo" not in player_frame(page).evaluate("cmds"):
                failures.append(f"{where}: Escape does not pause and return the player: {f}")
            if f["focus"] == "BODY":
                failures.append(f"{where}: focus is lost after Escape")
            # A paused video does not float.
            page.evaluate("window.scrollTo(0, 0)")
            page.wait_for_timeout(300)
            page.evaluate(AWAY)
            page.wait_for_timeout(400)
            if page.evaluate(FLOAT)["on"]:
                failures.append(f"{where}: a paused video floats")
            # Played again: Back to video scrolls up, and the player is in its place with focus.
            page.evaluate("window.scrollTo(0, 0)")
            page.wait_for_timeout(300)
            player_frame(page).evaluate("play()")
            page.evaluate(AWAY)
            page.wait_for_timeout(400)
            if not page.evaluate(FLOAT)["on"]:
                failures.append(f"{where}: the player does not float again when played")
            page.click(".lr-pip >> text=Back to video")
            page.wait_for_timeout(900)
            f = page.evaluate(FLOAT)
            if f["on"] or f["top"] < 0 or f["top"] > height or f["focus"] != "IFRAME":
                failures.append(f"{where}: Back to video does not bring the player back into view: {f}")
            # The close button pauses it and puts it back.
            page.evaluate(AWAY)
            page.wait_for_timeout(400)
            page.get_by_role("button", name="Close player").click()
            page.wait_for_timeout(300)
            f = page.evaluate(FLOAT)
            if f["on"] or player_frame(page).evaluate("cmds").count("pauseVideo") < 2 or not f["mark"]:
                failures.append(f"{where}: Close player does not pause and return the player: {f}")
            if len(hits) != 1:
                failures.append(f"{where}: the player loaded {len(hits)} times, expected once")
            ctx.close()
    check_corner_keyboard(browser)


def check_corner_keyboard(browser):
    """On a phone with the keyboard open, the corner player stays above the keyboard and never
    covers the Check button of the task being written. The keyboard is a smaller visual viewport."""
    ctx = new_browser_context(browser, viewport={"width": 390, "height": 844}, bypass_csp=True,
                              has_touch=True, is_mobile=True, reduced_motion="reduce")
    stub_player(ctx)
    ctx.add_init_script("""(() => {
      const keys = 330, listeners = {};
      const vv = {get height() { return innerHeight - keys; }, offsetTop: 0, width: innerWidth, scale: 1,
                  addEventListener: (t, f) => (listeners[t] = listeners[t] || []).push(f), removeEventListener() {}};
      window.panTo = (y) => { vv.offsetTop = y; (listeners.scroll || []).forEach(f => f()); };
      Object.defineProperty(window, 'visualViewport', {get: () => vv});
    })()""")
    page = ctx.new_page()
    page.goto(base + COURSE + "/1.2", wait_until="networkidle")
    page.click(".lr-video a")
    page.wait_for_selector(".lr-video iframe")
    page.wait_for_timeout(500)
    page.focus("#lr-p1")
    visible = page.evaluate("innerHeight") - 330
    covered, floated = [], 0
    send = page.evaluate("document.querySelector('#task-1 [data-send]').getBoundingClientRect().top + scrollY")
    # Scroll the button through the visible part, from below the keyboard's edge to the top.
    for y in range(int(send - visible), int(send) + 1, 24):
        page.evaluate(f"window.scrollTo(0, {y})")
        page.wait_for_timeout(120)
        f = page.evaluate(FLOAT)
        b = page.evaluate("document.querySelector('#task-1 [data-send]').getBoundingClientRect().toJSON()")
        if not f["on"]:
            continue
        floated += 1
        if f["bottom"] > visible - 15:
            covered.append(f"behind the keyboard at {y}: {f['bottom']}")
        if b["bottom"] > 0 and b["top"] < visible and not (
                f["bottom"] <= b["top"] or f["top"] >= b["bottom"] or f["right"] <= b["left"] or f["left"] >= b["right"]):
            covered.append(f"over Check at {y}: player {f['top']}-{f['bottom']}, button {b['top']}-{b['bottom']}")
    if covered:
        failures.append("corner player, phone keyboard: " + "; ".join(covered[:3]))
    if not floated:
        failures.append("corner player, phone keyboard: the player never floated while the task was in view")
    # iOS pans the visual viewport to the caret and fires only its scroll event: the player follows.
    page.evaluate("document.activeElement.blur()")
    page.evaluate("window.scrollTo(0, document.querySelector('.lr-next').getBoundingClientRect().top + scrollY - 200)")
    page.wait_for_timeout(200)
    page.evaluate("panTo(100)")
    page.evaluate("window.scrollBy(0, -1)")
    page.wait_for_timeout(200)
    page.evaluate("panTo(0)")
    page.wait_for_timeout(200)
    f = page.evaluate(FLOAT)
    if not f["on"] or f["bottom"] > visible - 15:
        failures.append(f"corner player, phone keyboard: the player does not follow a pan of the visual viewport: {f}")
    ctx.close()


def new_browser_context(browser, **options):
    if loopback_tls:
        # The held profile routes only the canonical name to the local TLS bridge.
        # The same listener refuses other hosts and plaintext proxy requests.
        options["proxy"] = {
            "server": f"http://127.0.0.1:{args.loopback_tls_port}",
            "bypass": urllib.parse.urlsplit(base).hostname,
        }
    return browser.new_context(**options)

@contextmanager
def chrome_tmp():
    if not loopback_tls:
        yield
        return
    with TemporaryDirectory(prefix="qed-held-chrome-") as directory:
        previous = os.environ.get("TMPDIR")
        # Playwright creates its Chromium user-data directory under this driver temp directory.
        os.environ["TMPDIR"] = directory
        try:
            yield
        finally:
            if previous is None:
                del os.environ["TMPDIR"]
            else:
                os.environ["TMPDIR"] = previous

with chrome_tmp(), sync_playwright() as p:
    if args.production:
        request = p.request.new_context()
        try:
            pages = production_pages(request)
        finally:
            request.dispose()
    try:
        b = p.chromium.launch(executable_path=args.chrome_executable, args=chrome_args)
    except BrowserError:
        if args.production:
            sys.exit("Could not launch Chrome for the public browser check.")
        raise
    for group, cookie in ((pages, None), (signed_in_pages, cookie_pair)):
        if not group:
            continue
        for theme in themes:
            for width in widths:
                ctx = new_browser_context(b,
                    viewport={"width": width, "height": 900},
                    color_scheme=theme,
                    bypass_csp=not args.production,
                )
                if cookie:
                    ctx.add_cookies([{"name": cookie_name, "value": cookie_value, "url": base}])
                page = ctx.new_page()
                for name, path in group.items():
                    if not path:
                        continue
                    try:
                        response = page.goto(base + path, wait_until="networkidle")
                        if args.production:
                            status = 404 if name == "not-found" else 200
                            if (not response or response.status != status or page.url != base + path
                                    or response.request.redirected_from is not None
                                    or not response.headers.get("content-type", "").startswith("text/html")):
                                failures.append(f"{name} {width} {theme}: expected HTTP {status} HTML without a redirect")
                                continue
                            if name == "search":
                                theorem_link = page.locator(f'main a[href="{pages["theorem-connections"]}"]')
                                if theorem_link.count() == 0:
                                    failures.append(f"{name} {width} {theme}: missing the exact published theorem link")
                        check_page(page, name, width, theme)
                    except BrowserError:
                        if not args.production:
                            raise
                        failures.append(f"{name} {width} {theme}: could not load or check the public page")
                ctx.close()
    if not args.production:
        check_course_page(b)
    if shapes and not args.production:
        check_course(b)
    b.close()

for failure in failures:
    print("FAIL", failure)
print(f"{len(failures)} problems in {len(pages) + len(signed_in_pages)} page types x {len(widths)} widths x {len(themes)} themes")
sys.exit(1 if failures else 0)
