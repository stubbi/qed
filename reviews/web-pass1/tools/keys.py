import sys, json
from playwright.sync_api import sync_playwright
base = sys.argv[1]
paths = sys.argv[2:]
JS = """() => { const el = document.activeElement; if (!el || el === document.body) return null;
 const r = el.getBoundingClientRect(), s = getComputedStyle(el);
 const ring = (s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) >= 2) || s.boxShadow !== 'none';
 return {tag: el.tagName, id: el.id, text: (el.getAttribute('aria-label') || el.textContent || el.value || el.placeholder || '').trim().replace(/\\s+/g,' ').slice(0,40),
   ring, outline: s.outlineStyle + ' ' + s.outlineWidth + ' ' + s.outlineColor, y: Math.round(r.top + scrollY), h: Math.round(r.height), vis: r.bottom > 0 && r.top < innerHeight}; }"""
with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    ctx = b.new_context(viewport={"width": 1280, "height": 900})
    pg = ctx.new_page()
    for path in paths:
        pg.goto(base + path, wait_until="networkidle")
        print("==", path)
        seen = 0
        for i in range(int(sys.argv[1+0] and 400)):
            pg.keyboard.press("Tab")
            f = pg.evaluate(JS)
            if f is None:
                print(i, "BODY"); break
            if i < 45 or not f["ring"] or not f["vis"]:
                print(i, json.dumps(f, ensure_ascii=False))
            seen += 1
        print("tab stops seen:", seen)
    b.close()
