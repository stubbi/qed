import sys, json, re
from playwright.sync_api import sync_playwright
base = sys.argv[1]; path = sys.argv[2]
with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    for strip in (False, True, False, True):
        ctx = b.new_context(viewport={"width": 390, "height": 844}, is_mobile=True, has_touch=True)
        pg = ctx.new_page()
        def handle(route, strip=strip):
            r = route.fetch()
            body = re.sub(r'<link rel="preload"[^>]*>', '', r.text()) if strip else r.text()
            route.fulfill(response=r, body=body)
        pg.route(base + path, handle)
        cdp = ctx.new_cdp_session(pg)
        cdp.send("Network.enable")
        cdp.send("Network.emulateNetworkConditions", {"offline": False, "latency": 2000, "downloadThroughput": 50000, "uploadThroughput": 50000})
        cdp.send("Emulation.setCPUThrottlingRate", {"rate": 4})
        pg.goto(base + path, wait_until="load", timeout=120000)
        perf = pg.evaluate("""() => { const fcp = performance.getEntriesByName('first-contentful-paint')[0];
          const css = performance.getEntriesByType('resource').find(r => r.name.includes('.css'));
          return {fcp: fcp ? Math.round(fcp.startTime) : null, css_end: css ? Math.round(css.responseEnd) : null}; }""")
        print("preloads stripped" if strip else "as served", perf)
        ctx.close()
    b.close()
