import sys
from playwright.sync_api import sync_playwright
base = sys.argv[1]
with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])
    pg = b.new_page(viewport={"width": 1280, "height": 900})
    for path in sys.argv[2:]:
        pg.goto(base + path, wait_until="networkidle")
        print("=====", path)
        print(pg.locator("body").aria_snapshot())
    b.close()
