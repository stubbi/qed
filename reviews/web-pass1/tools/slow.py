import sys, json, time
from playwright.sync_api import sync_playwright
base = sys.argv[1]
with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    for path in sys.argv[2:]:
        for js in (True, False):
            ctx = b.new_context(viewport={"width": 390, "height": 844}, is_mobile=True, has_touch=True, java_script_enabled=js)
            pg = ctx.new_page()
            cdp = ctx.new_cdp_session(pg)
            cdp.send("Network.enable")
            cdp.send("Network.emulateNetworkConditions", {"offline": False, "latency": 2000, "downloadThroughput": 50000, "uploadThroughput": 50000})
            cdp.send("Emulation.setCPUThrottlingRate", {"rate": 4})
            sizes = {}
            def on_resp(e):
                sizes[e["requestId"]] = [e["response"]["url"], 0, e["response"].get("headers", {}).get("content-encoding", "")]
            def on_fin(e):
                if e["requestId"] in sizes: sizes[e["requestId"]][1] = e["encodedDataLength"]
            cdp.on("Network.responseReceived", on_resp)
            cdp.on("Network.loadingFinished", on_fin)
            t0 = time.time()
            pg.goto(base + path, wait_until="load", timeout=120000)
            t_load = time.time() - t0
            perf = pg.evaluate("""() => { const n = performance.getEntriesByType('navigation')[0]; const fcp = performance.getEntriesByName('first-contentful-paint')[0];
              return {ttfb: Math.round(n.responseStart), dcl: Math.round(n.domContentLoadedEventEnd), load: Math.round(n.loadEventEnd), fcp: fcp ? Math.round(fcp.startTime) : null, fonts: document.fonts.status}; }""")
            total = sum(v[1] for v in sizes.values())
            print(json.dumps({"path": path, "js": js, "perf": perf, "transfer_bytes": total, "requests": [(v[0].replace(base, ''), v[1], v[2]) for v in sizes.values()]}))
            ctx.close()
    b.close()
