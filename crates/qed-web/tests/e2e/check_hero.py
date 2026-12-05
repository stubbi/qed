"""Check the visible home background before and after WebGL initialization.

Run alongside check_site.py against a local or deployed web server. Needs Playwright
and Chrome, but no image-processing packages. Screenshots are saved in OUTDIR.
"""
import argparse
import base64
from pathlib import Path

from playwright.sync_api import sync_playwright


# Sample the upper band between the navigation and the heading. A black frame or
# the old narrow view containing only the sparse background stars fails this check.
VISIBLE_FIELD = """async png => {
  const bytes = Uint8Array.from(atob(png), ch => ch.charCodeAt(0));
  const frame = await createImageBitmap(new Blob([bytes], {type:'image/png'}));
  const canvas = document.createElement('canvas');
  canvas.width = Math.floor(frame.width * .7);
  canvas.height = Math.floor(frame.height * .14);
  const ctx = canvas.getContext('2d');
  ctx.drawImage(frame, Math.floor(frame.width * .15), Math.floor(frame.height * .12),
    canvas.width, canvas.height, 0, 0, canvas.width, canvas.height);
  frame.close();
  const {data} = ctx.getImageData(0, 0, canvas.width, canvas.height);
  let bright = 0;
  for (let i = 0; i < data.length; i += 4) {
    if ((.2126 * data[i] + .7152 * data[i+1] + .0722 * data[i+2]) > 90) bright++;
  }
  return bright / (data.length / 4);
}"""


def check_frame(page, out, label):
    frame = page.screenshot(path=str(out / f"{label}.png"))
    fraction = page.evaluate(VISIBLE_FIELD, base64.b64encode(frame).decode("ascii"))
    assert fraction > .15, f"{label}: galaxy missing from upper band ({fraction:.1%} bright)"
    print(f"{label}: {fraction:.1%} bright in upper band")


def check(browser, url, out, width, height, theme, fallback):
    mobile = width < 640
    label = f"{width}-{theme}-{'still' if fallback else 'live'}"
    context = browser.new_context(
        viewport={"width": width, "height": height},
        device_scale_factor=1,
        is_mobile=mobile,
        has_touch=mobile,
        color_scheme=theme,
    )
    try:
        page = context.new_page()
        if fallback:
            # Prevent both the modulepreload and dynamic import from fetching the
            # renderer. The HTML and CSS alone must give the page its background.
            page.route("**/static/milky-way.*.js", lambda route: route.abort())
        response = page.goto(url, wait_until="domcontentloaded")
        assert response and response.ok, f"{label}: home request failed"
        image = page.locator(".qs-poster img")
        details = image.evaluate(r"""async image => {
          await image.decode();
          return {
            source: image.currentSrc,
            downloaded: performance.getEntriesByType('resource')
              .filter(r => /milky-way-(desktop|mobile)\./.test(r.name))
              .map(r => r.name)
          };
        }""")
        variant = "mobile" if mobile else "desktop"
        assert f"milky-way-{variant}." in details["source"], label
        assert details["downloaded"] == [details["source"]], f"{label}: wrong still fetched"
        if not fallback:
            # The pinned component sets the opacity on its canvas wrapper after
            # warmup. Wait for the real renderer, not merely a canvas element.
            page.locator('.qed-milky-canvas > section > div[style*="opacity: 1"]').wait_for(
                timeout=30000
            )
        else:
            assert page.locator("canvas").count() == 0, label
        check_frame(page, out, label)
        assert page.evaluate("() => document.documentElement.scrollWidth <= innerWidth"), label
        # Check keyboard access without moving the mouse over the decorative field.
        page.keyboard.press("Tab")
        assert page.evaluate("""() => document.activeElement.matches('.qs-skip') &&
          getComputedStyle(document.activeElement).outlineStyle !== 'none'"""), label
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base_url")
    parser.add_argument("out", type=Path)
    parser.add_argument("--chrome-executable", default="/usr/bin/google-chrome")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path=args.chrome_executable,
            args=["--enable-webgl", "--enable-unsafe-swiftshader"],
        )
        try:
            for width, height in ((390, 844), (1280, 800)):
                for theme in ("light", "dark"):
                    for fallback in (True, False):
                        check(browser, args.base_url.rstrip("/") + "/", args.out,
                              width, height, theme, fallback)
        finally:
            browser.close()


if __name__ == "__main__":
    main()
