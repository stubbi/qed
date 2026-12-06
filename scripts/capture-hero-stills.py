#!/usr/bin/env python3
"""Capture the home background stills from the renderer's frame zero.

Every still is the frame the live renderer holds before time starts, so the canvas can replace
it without a visible change. Each geometry is captured at render densities 1, 1.5 and 2 with
the real module in Chrome, then encoded as WebP (quality 78, method 6). Needs Playwright,
Chrome and Pillow. Rebuild the module with build-hero.py first. See design.md.
"""
import argparse
import functools
import http.server
import io
import threading
from pathlib import Path

from PIL import Image
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parent.parent
STATIC = ROOT / 'web/static'

# Capture geometry in CSS pixels. The stills are displayed with object-fit: cover, and the
# camera keeps its vertical field of view, so a still matches the scene's scale when it is at
# least as wide as the viewport. Each width therefore reaches the widest aspect ratio of its
# group in crates/qed-web/src/pages/home.rs. Narrow stills stay below 640 px, where the
# galaxy moves to the centre. Even sizes keep every density at whole pixels.
GEOMETRY = {
    'mobile': (480, 870),            # aspect < 11/20
    'mobile-compact': (440, 704),    # 11/20 .. 5/8
    'mobile-short': (480, 600),      # 5/8 .. 4/5
    'mobile-square': (600, 600),     # 4/5 .. 1
    'mobile-landscape': (630, 420),  # 1 .. 3/2
    'mobile-wide': (632, 316),       # 3/2 .. 2, wider ones are cropped
    'portrait': (936, 1100),         # width >= 640, aspect < 17/20
    'portrait-tall': (1106, 1300),
    'desktop-short': (750, 450),     # 17/20 .. 5/3
    'desktop-medium': (1084, 650),
    'desktop': (1500, 900),
    'desktop-tall': (1668, 1000),
    'wide-short': (900, 450),        # 5/3 .. 2
    'wide-medium': (1300, 650),
    'wide': (1800, 900),
    'wide-tall': (2080, 1040),
    'ultrawide-short': (1080, 450),  # 2 .. 12/5, wider ones are cropped
    'ultrawide-medium': (1560, 650),
    'ultrawide': (2160, 900),
}
DENSITIES = {1: '', 1.5: '-1_5x', 2: '-2x'}

PAGE = b"""<!DOCTYPE html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/static/site.css"></head>
<body class="home-page"><div id="qed-home"><div class="qs-field" id="qed-milky-root" aria-hidden="true"></div></div>
<script type="module">
// Hold motion, as the landing controller does while the page is paused. Without a still on
// the page the renderer shows its canvas as soon as it holds frame zero.
addEventListener('message', e => {
  if (e.data?.type === 'qed-milky-ready') postMessage({type: 'qed-milky-settings', palette: 'original', paused: true}, '*');
});
import('/static/milky-way.js');
</script></body></html>
"""


class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(STATIC), **kwargs)

    def translate_path(self, path):
        return super().translate_path(path.removeprefix('/static'))

    def do_GET(self):
        if self.path == '/':
            self.send_response(200)
            self.send_header('Content-Type', 'text/html')
            self.end_headers()
            self.wfile.write(PAGE)
            return
        super().do_GET()

    def log_message(self, *args):
        pass


def capture(browser, base, name, density, width, height):
    context = browser.new_context(viewport={'width': width, 'height': height}, device_scale_factor=density)
    try:
        page = context.new_page()
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.goto(base)
        field = page.locator('#qed-milky-root[data-scene]')
        field.wait_for(timeout=900_000)
        assert field.get_attribute('data-scene') == 'shown', f'{name}: time must be held at frame zero'
        page.wait_for_function("() => getComputedStyle(document.getElementById('qed-milky-root')).opacity === '1'")
        assert not errors, f'{name}: {errors}'
        frame = Image.open(io.BytesIO(page.screenshot())).convert('RGB')
        assert frame.size == (width * density, height * density), f'{name}: {frame.size}'
        return frame
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('names', nargs='*', help='geometries to capture (default: all)')
    parser.add_argument('--chrome-executable', default='/usr/bin/google-chrome')
    parser.add_argument('--png', type=Path, help='also keep the lossless captures in this folder')
    args = parser.parse_args()
    names = args.names or list(GEOMETRY)
    unknown = set(names) - set(GEOMETRY)
    if unknown:
        raise SystemExit(f'Unknown geometry: {", ".join(sorted(unknown))}')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f'http://127.0.0.1:{server.server_address[1]}/'
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path=args.chrome_executable,
            args=['--enable-webgl', '--enable-unsafe-swiftshader', '--ignore-gpu-blocklist'],
        )
        try:
            for name in names:
                width, height = GEOMETRY[name]
                for density, suffix in DENSITIES.items():
                    frame = capture(browser, base, name, density, width, height)
                    if args.png:
                        args.png.mkdir(parents=True, exist_ok=True)
                        frame.save(args.png / f'milky-way-{name}{suffix}.png')
                    target = STATIC / f'milky-way-{name}{suffix}.webp'
                    frame.save(target, 'WEBP', quality=78, method=6)
                    print(f'{target.name}: {frame.width}x{frame.height}, {target.stat().st_size} bytes', flush=True)
        finally:
            browser.close()
            server.shutdown()


if __name__ == '__main__':
    main()
