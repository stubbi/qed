"""Screenshots and checks for QED web pass 1.
python3 -I shoot.py BASE OUT [--only name,name] [--widths 390,1280] [--themes light,dark] [--noshot]
"""
import json, os, sys
from playwright.sync_api import sync_playwright

base, out = sys.argv[1].rstrip("/"), sys.argv[2]
args = sys.argv[3:]
def opt(n, d):
    return args[args.index(n) + 1] if n in args else d
only = set(opt("--only", "").split(",")) - {""}
widths = [int(x) for x in opt("--widths", "390,1280").split(",")]
themes = opt("--themes", "light,dark").split(",")
noshot = "--noshot" in args
dark_set = set(opt("--dark", "home,theorem,theorem-cond,project,search,run-pass,run-fail,submit,log,statement-yes").split(","))
axe = open("/home/claude/qed-web-work/node/node_modules/axe-core/axe.min.js").read()
ROUTES = json.load(open(os.path.join(os.path.dirname(__file__), "routes.json")))

CHECK = """() => {
  const vis = el => { const r = el.getBoundingClientRect(), s = getComputedStyle(el);
    return !(s.display === 'none' || s.visibility === 'hidden' || el.hidden || r.width === 0 || r.height === 0); };
  const res = {overflow: document.documentElement.scrollWidth - window.innerWidth, small: [], h1: document.querySelectorAll('h1').length,
    height: document.documentElement.scrollHeight, title: document.title};
  const targets = [...document.querySelectorAll('a[href], button, input:not([type=hidden]), select, textarea, summary, [tabindex]:not([tabindex="-1"])')].filter(vis);
  const rects = targets.map(t => t.getBoundingClientRect());
  targets.forEach((el, i) => {
    const r = rects[i];
    if (r.height >= 24 && r.width >= 24) return;
    // inline exception: link inside running text
    const p = el.closest('p, li, dd, td, .tm, .ts, .crumbs, .foot');
    const inline = el.tagName === 'A' && p && p.textContent.trim().length > el.textContent.trim().length + 3 && getComputedStyle(el).display === 'inline';
    // spacing exception: 24px circle centred on target does not intersect another target's rect
    const cx = r.left + r.width/2, cy = r.top + r.height/2;
    let clash = false;
    rects.forEach((o, j) => { if (j === i) return;
      const dx = Math.max(o.left - cx, 0, cx - o.right), dy = Math.max(o.top - cy, 0, cy - o.bottom);
      if (Math.hypot(dx, dy) < 12) clash = true; });
    if (!inline || clash) res.small.push({el: el.tagName + (el.className ? '.' + String(el.className).split(' ')[0] : '') + ' "' + (el.textContent || el.value || el.name || '').trim().slice(0, 30) + '"', w: Math.round(r.width), h: Math.round(r.height), inline, clash});
  });
  return res;
}"""

results = {}
with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    for theme in themes:
        for w in widths:
            mobile = w < 800
            ctx = b.new_context(viewport={"width": w, "height": 844 if mobile else 900}, color_scheme=theme,
                                has_touch=mobile, is_mobile=mobile, device_scale_factor=1, bypass_csp=True)
            page = ctx.new_page()
            errs = []
            page.on("pageerror", lambda e: errs.append("pageerror: " + str(e)))
            page.on("console", lambda m: errs.append(m.type + ": " + m.text) if m.type in ("error", "warning") else None)
            for name, path in ROUTES.items():
                if only and name not in only:
                    continue
                errs.clear()
                resp = page.goto(base + path, wait_until="networkidle")
                r = page.evaluate(CHECK)
                page.add_script_tag(content=axe)
                ax = page.evaluate("""async () => { const r = await axe.run(document, {runOnly: {type: 'tag', values: ['wcag2a','wcag2aa','wcag21a','wcag21aa','wcag22aa','best-practice']}});
                    return r.violations.map(v => ({id: v.id, impact: v.impact, n: v.nodes.length, t: v.nodes.slice(0,3).map(n => n.target.join(' ') + ' :: ' + (n.failureSummary||'').slice(0,160))})); }""")
                r["axe"] = ax
                r["status"] = resp.status if resp else None
                r["errors"] = list(errs)
                key = f"{name}_{w}_{theme}"
                results[key] = r
                if not noshot and (theme == "light" or name in dark_set):
                    page.screenshot(path=os.path.join(out, key + ".png"), full_page=True)
                print(json.dumps({"k": key, "st": r["status"], "ov": r["overflow"], "h1": r["h1"], "small": r["small"][:6], "axe": [(a["id"], a["n"]) for a in ax], "err": r["errors"][:3]}), flush=True)
            ctx.close()
    b.close()
json.dump(results, open(os.path.join(out, "..", "checks-" + "-".join(themes) + "-" + "-".join(map(str, widths)) + ".json"), "w"), indent=1)
