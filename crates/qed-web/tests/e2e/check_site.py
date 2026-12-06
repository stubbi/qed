"""End-to-end checks of the site in Chrome: every page type at 320, 390, 768, 1280 and 1920 px, in
light and dark. For each it checks that the page does not scroll sideways, also once a 190-character
Lean name fills its breadcrumb and headings at 320 and 390 px, that controls are at
least 24 px tall and wide, that focus is visible, that there is one h1, and runs axe-core
(WCAG 2.2 A and AA rules). Screenshots go to OUTDIR.

  python3 -I check_site.py BASE_URL OUTDIR AXE_JS [--quick]

For public production, pass --production and a --release UUID from a published native smoke.
The check discovers a listed theorem in that exact public release, or uses --theorem if given.
It visits public pages at 390 and 1280 px in light and dark without signing in.

For a held native deployment, pass --native-only with the test author's token file,
draft id, release id, theorem name and collection path. The script signs in and checks
the already published records without creating new ones.

Pass --account-flow separately to exercise account forms on a held deployment.
It creates one disposable account and checks each screen at 390 and 1280 px in
light and dark. Credentials stay in memory and are masked in screenshots.

Exit status 1 if any page fails a check. Needs Playwright for Python and Chrome.
"""
import argparse
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import re
import secrets
import stat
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
mode = parser.add_mutually_exclusive_group()
mode.add_argument("--production", action="store_true",
                  help="check public pages and a published native release without signing in")
mode.add_argument("--native-only", action="store_true",
                  help="inspect existing native records with a test access token")
mode.add_argument("--account-flow", action="store_true",
                  help="create one disposable account and test account forms on a held deployment")
parser.add_argument("--allow-http-loopback", action="store_true")
parser.add_argument("--loopback-tls-port", type=int,
                    help="map the approved QED origin to this unprivileged loopback bridge port")
parser.add_argument("--loopback-tls-spki",
                    help="one base64 SHA-256 SPKI fingerprint from the loopback bridge")
parser.add_argument("--token-file", type=Path)
parser.add_argument("--draft", type=uuid.UUID)
parser.add_argument("--release", type=uuid.UUID)
parser.add_argument("--theorem")
parser.add_argument("--collection")
args = parser.parse_args()

base, out = args.base_url.rstrip("/"), args.out
private_mode = args.native_only or args.account_flow
if args.production:
    if not args.release:
        parser.error("--production requires --release from a published native smoke")
    if args.token_file or args.draft or args.collection:
        parser.error("--production accepts only public release and theorem selection")
loopback_tls = args.loopback_tls_port is not None or args.loopback_tls_spki is not None
chrome_args = ["--no-sandbox"]
if loopback_tls:
    if (
        not private_mode
        or base not in {"https://qedsquare.com", "https://qed.so"}
        or args.allow_http_loopback
        or args.loopback_tls_port is None
        or not 1024 <= args.loopback_tls_port <= 65535
        or not re.fullmatch(r"[A-Za-z0-9+/]{43}=", args.loopback_tls_spki or "")
    ):
        parser.error("held TLS requires private mode, an approved QED origin, a loopback port and exactly one SPKI fingerprint")
    chrome_args += [
        "--no-proxy-server",
        f"--host-resolver-rules=MAP {urllib.parse.urlsplit(base).hostname} 127.0.0.1:{args.loopback_tls_port}",
        f"--ignore-certificate-errors-spki-list={args.loopback_tls_spki}",
    ]
if private_mode or args.production:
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
if args.native_only:
    if not all((args.token_file, args.draft, args.release, args.theorem, args.collection)):
        parser.error("--native-only requires --token-file, --draft, --release, --theorem and --collection")
    if not re.fullmatch(r"/c/[a-z0-9-]+/[a-z0-9-]+/[A-Za-z0-9.-]+", args.collection):
        parser.error("--collection must be the path of a published QED collection release")
    token = args.token_file.read_text().strip()
    if not re.fullmatch(r"qed_[a-fA-F0-9]{64}", token):
        parser.error("--token-file must contain a QED access token")
if private_mode:
    output = Path(out)
    output.mkdir(mode=0o700, parents=True, exist_ok=True)
    details = output.lstat()
    if (
        not stat.S_ISDIR(details.st_mode)
        or details.st_uid != os.getuid()
        or details.st_mode & 0o077
    ):
        parser.error("private screenshots need an output directory owned by the tester with mode 0700")
else:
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
    entries = production_json(request, "/api/v1/log/entries?limit=1", "log").get("entries")
    if not isinstance(entries, list) or not entries or not isinstance(entries[0], dict):
        sys.exit("The public log has no entry to check.")
    seq = entries[0].get("seq")
    if type(seq) is not int or seq < 1:
        sys.exit("The public log did not return a valid entry number.")
    return {
        "home": "/", "projects": "/p", "sources": "/s", "fields": "/f",
        "revision": release, "theorem-connections": f"{release}/theorems/{proof}",
        "search": f"/search?q={proof}", "search-empty": "/search",
        "explore": "/explore", "explore-search": f"/explore?q={proof}",
        "log": "/log", "log-entry": f"/log/{seq}", "submit": "/submit",
        "workspace-sign-in": "/workspace",
        "cli": "/cli", "about": "/about", "press": "/press", "api": "/api", "mcp": "/mcp",
        "status": "/status", "data": "/data", "witness": "/witness",
        "not-found": "/no/such/page",
    }


def first(path, prefix):
    html = urllib.request.urlopen(base + path).read().decode()
    i = html.find('href="' + prefix)
    return html[i + 6: html.find('"', i + 6)] if i >= 0 else None

if args.account_flow or args.production:
    pages = {}
elif args.native_only:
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
        "search-empty": "/search", "explore": "/explore", "explore-search": "/explore?q=prime",
        "explore-filtered": "/explore?q=prime&field=mathematics/arithmetic&status=verified&sort=used",
        "explore-empty": "/explore?q=zzqqxxnothing", "run": run, "log": "/log", "log-entry": "/log/1", "submit": "/submit",
        "workspace-sign-in": "/workspace", "cli": "/cli",
        "submission": "/submit/00000000-0000-4000-8000-000000000001", "about": "/about", "press": "/press", "api": "/api",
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
    expected = "projects"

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
        current("projects")
        page.evaluate("() => document.getElementById('reading').scrollIntoView()")
        current("reading")
        page.evaluate("() => document.getElementById('checks').scrollIntoView()")
        current("checks")
        page.evaluate("() => scrollTo(0, document.documentElement.scrollHeight)")
        current("faq")
        page.goto(page.url.split("#")[0] + "#not")
        current("not")
        page.evaluate('''() => document.querySelector('.qa-contents a[href="#log"]').focus()''')
        page.keyboard.press("Enter")
        current("log")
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
    overflow = page.evaluate("document.documentElement.scrollWidth - document.documentElement.clientWidth")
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
        if private_mode:
            for error in check_native_keyboard(page):
                failures.append(f"{label}: {error}")
            page.evaluate(axe)
        else:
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
    if stretch and width <= 390:
        wide = page.evaluate(STRETCH, LONG)
        if wide > 0:
            failures.append(f"{label}: a long Lean name makes it scroll sideways by {wide} px")


class AccountCheckError(Exception):
    """Fixed diagnostic text that is safe to show alongside a credential test."""


def account_expect(condition, message):
    if not condition:
        raise AccountCheckError(message)


def load_account_page(page, path):
    response = page.goto(base + path, wait_until="domcontentloaded")
    account_expect(response and response.ok and page.url == base + path,
                   f"could not open {path}")


def submit_account_form(page, endpoint, button_name, fields=(), *, destination=None, status=200):
    account_expect(urllib.parse.urlsplit(page.url).netloc == origin.netloc
                   and urllib.parse.urlsplit(page.url).scheme == origin.scheme,
                   "account form is outside the configured origin")
    form = page.locator(f'form[action="{endpoint}"]')
    button = form.get_by_role("button", name=button_name, exact=True)
    action, method, target = button.evaluate("""button => [
        button.hasAttribute('formaction') ? button.formAction : button.form.action,
        button.hasAttribute('formmethod') ? button.formMethod : button.form.method,
        button.hasAttribute('formtarget') ? button.formTarget : button.form.target,
    ]""")
    account_expect(action == base + endpoint and method == "post" and target in ("", "_self"),
                   f"unexpected form target for {button_name}")
    for label, value in fields:
        form.get_by_label(label, exact=True).fill(value)
    with page.expect_navigation(wait_until="domcontentloaded") as pending:
        button.press("Enter")
    response = pending.value
    account_expect(response and response.status == status
                   and page.url == base + (destination or endpoint),
                   f"unexpected response to {button_name}")
    return response


def account_credential(page, response, heading, pattern):
    account_expect("no-store" in response.headers.get("cache-control", "").lower(),
                   "the credential response must be served with no-store")
    account_expect(page.get_by_role("heading", name=heading, exact=True).count() == 1,
                   f"missing credential screen {heading}")
    value = page.get_by_label("QED credential", exact=True).input_value()
    account_expect(re.fullmatch(pattern, value), f"invalid credential on {heading}")
    return value


def check_account_page(page, name):
    for theme in themes:
        page.emulate_media(color_scheme=theme)
        for width in (390, 1280):
            page.set_viewport_size({"width": width, "height": 900})
            page.evaluate("() => { document.activeElement?.blur(); window.scrollTo(0, 0); }")
            check_page(page, name, width, theme,
                       mask=(page.locator("#credential, input[type=password]"),), stretch=False)


def new_browser_context(browser, **options):
    if loopback_tls:
        # The held profile routes only the canonical name to the local TLS bridge.
        # The same listener refuses other hosts and plaintext proxy requests.
        options["proxy"] = {
            "server": f"http://127.0.0.1:{args.loopback_tls_port}",
            "bypass": urllib.parse.urlsplit(base).hostname,
        }
    return browser.new_context(**options)

def test_account_flow(browser):
    context = new_browser_context(browser, viewport={"width": 390, "height": 900},
                                  bypass_csp=False, service_workers="block")
    page = context.new_page()
    token_context = None
    account = "browser-check-" + secrets.token_hex(8)
    password = secrets.token_urlsafe(27)
    new_password = secrets.token_urlsafe(27)
    recovery_pattern = r"qed_recovery_[0-9a-f]{64}"
    token_pattern = r"qed_[0-9a-f]{64}"
    recovery_title = "Save your recovery code"
    replacement_title = "Save your replacement recovery code"
    label = "Browser check token"
    workspace = "/workspace"
    settings = f"{workspace}/account"
    register = f"{workspace}/register"
    recover = f"{workspace}/recover"
    login = f"{workspace}/password"
    stage = "registration"
    try:
        load_account_page(page, register)
        check_account_page(page, "account-register")
        response = submit_account_form(
            page, register, "Create account",
            (("Account name", account), ("Password", password)),
        )
        initial_recovery = account_credential(page, response, recovery_title, recovery_pattern)
        check_account_page(page, "account-initial-recovery-code")

        stage = "access token creation"
        load_account_page(page, settings)
        check_account_page(page, "account-access")
        response = submit_account_form(
            page, f"{settings}/tokens", "Create token",
            (("Token name", label), ("Confirm your password", password)),
        )
        access_token = account_credential(page, response, "Save your access token", token_pattern)
        check_account_page(page, "account-token-secret")

        stage = "access token sign-in"
        token_context = new_browser_context(browser, bypass_csp=False, service_workers="block")
        token_page = token_context.new_page()
        load_account_page(token_page, workspace)
        closed_targets = token_page.evaluate(NATIVE_TARGETS)["main"]
        token_page.get_by_text("Sign in with an access token", exact=True).press("Enter")
        open_targets = token_page.evaluate(NATIVE_TARGETS)["main"]
        account_expect(open_targets == closed_targets + 2,
                       "opening token sign-in must add its input and submit button to the keyboard order")
        check_account_page(token_page, "account-token-sign-in-expanded")
        submit_account_form(token_page, f"{workspace}/sign-in", "Sign in",
                            (("QED access token", access_token),), destination=workspace)
        account_expect(token_page.get_by_text("Signed in as", exact=False).count() == 1,
                       "the new token did not open the signed-in workspace")

        stage = "token-authenticated account access and password upgrade link"
        token_page.get_by_role("link", name="Account access", exact=True).press("Enter")
        token_page.wait_for_url(base + settings)
        account_expect(token_page.get_by_role("button", name=re.compile(r"^Revoke ")).count() == 0,
                       "a token-backed session can open a revoke form")
        upgrade = token_page.get_by_role("link", name="Sign in with your password", exact=True)
        account_expect(upgrade.get_attribute("href") == login, "password sign-in link targets the wrong route")
        check_account_page(token_page, "account-access-token-session")
        upgrade.press("Enter")
        token_page.wait_for_url(base + login)
        account_expect(token_page.get_by_label("Account name", exact=True).input_value() == account,
                       "the password sign-in field did not carry over the signed-in account")
        check_account_page(token_page, "account-token-session-password-sign-in")

        stage = "access token revocation"
        load_account_page(page, settings)
        revoke = page.get_by_role("button", name=re.compile(r"^Revoke " + re.escape(label) + r" \("))
        endpoint = revoke.evaluate("button => button.form.getAttribute('action')")
        account_expect(endpoint and re.fullmatch(
            r"/workspace/account/tokens/[0-9a-f-]{36}/revoke", endpoint),
            "unexpected revoke form")
        check_account_page(page, "account-active-token")
        submit_account_form(page, endpoint, revoke.get_attribute("aria-label"),
                            ((f"Confirm password to revoke {label}", password),), destination=settings)
        account_expect(revoke.count() == 0, "the revoked token still appears in the list")
        load_account_page(token_page, workspace)
        account_expect(token_page.get_by_text("Signed in as", exact=False).count() == 0,
                       "a session authenticated by the revoked token can still sign in")

        stage = "replacing a saved recovery code"
        response = submit_account_form(
            page, f"{settings}/recovery", "Replace recovery code",
            (("Confirm your password", password),),
        )
        saved_recovery = account_credential(page, response, replacement_title, recovery_pattern)
        account_expect(saved_recovery != initial_recovery, "replacement recovery code did not change")
        check_account_page(page, "account-replaced-code")

        stage = "password sign-in"
        load_account_page(page, workspace)
        submit_account_form(page, f"{workspace}/sign-out", "Sign out", destination=workspace)
        check_account_page(page, "account-password-sign-in")
        submit_account_form(page, login, "Sign in",
                            (("Account name", account), ("Password", password)),
                            destination=workspace)
        account_expect(page.get_by_text("Signed in as", exact=False).count() == 1,
                       "password sign-in did not open the signed-in workspace")
        submit_account_form(page, f"{workspace}/sign-out", "Sign out", destination=workspace)

        stage = "recovering an account"
        load_account_page(page, recover)
        check_account_page(page, "account-recover")
        response = submit_account_form(
            page, recover, "Reset password",
            (("Account name", account), ("New password", new_password),
             ("Recovery code", saved_recovery)),
        )
        rotated = account_credential(page, response, replacement_title, recovery_pattern)
        account_expect(rotated != saved_recovery, "account recovery did not rotate the saved code")
        check_account_page(page, "account-recovered-code")
        load_account_page(page, workspace)
        account_expect(page.get_by_text("Signed in as", exact=False).count() == 1,
                       "recovery did not establish a fresh authenticated session")
        submit_account_form(page, f"{workspace}/sign-out", "Sign out", destination=workspace)
        submit_account_form(page, login, "Sign in",
                            (("Account name", account), ("Password", new_password)),
                            destination=workspace)
        account_expect(page.get_by_text("Signed in as", exact=False).count() == 1,
                       "the recovered password did not open the signed-in workspace")
        submit_account_form(page, f"{workspace}/sign-out", "Sign out", destination=workspace)
    except AccountCheckError as error:
        failures.append(f"account flow, {stage}: {error}")
    except BrowserError:
        # Playwright call logs can contain values passed to fill(), so keep them out of output.
        failures.append(f"account flow, {stage}: browser action failed")
    finally:
        if token_context is not None:
            token_context.close()
        context.close()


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
    session = None
    if args.account_flow:
        test_account_flow(b)
    if args.native_only:
        login_context = new_browser_context(b)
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
    if pages:
        for theme in themes:
            for width in widths:
                ctx = new_browser_context(b,
                    viewport={"width": width, "height": 900},
                    color_scheme=theme,
                    bypass_csp=not (args.native_only or args.production),
                    storage_state=session,
                )
                page = ctx.new_page()
                for name, path in pages.items():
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
                        if args.native_only and (
                            not response or response.status != 200 or page.url != base + path
                        ):
                            failures.append(f"{name} {width} {theme}: expected the signed-in or public page at {path}")
                            continue
                        check_page(page, name, width, theme)
                    except BrowserError:
                        if not args.production:
                            raise
                        failures.append(f"{name} {width} {theme}: could not load or check the public page")
                ctx.close()
    b.close()

for failure in failures:
    print("FAIL", failure)
if args.account_flow:
    print(f"{len(failures)} problems in the account flow at 390 and 1280 px in light and dark")
else:
    print(f"{len(failures)} problems in {len(pages)} page types x {len(widths)} widths x {len(themes)} themes")
sys.exit(1 if failures else 0)
