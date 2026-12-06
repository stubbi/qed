"""Check the visible home background before and after WebGL initialization.

Run alongside check_site.py against a local or deployed web server. Needs Playwright
and Chrome, but no image-processing packages. Screenshots are saved in OUTDIR.
"""
import argparse
import base64
import re
import time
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



# Average the field into small cells so individual moving particles do not
# dominate the comparison. A zoom or a change in apparent brightness changes
# the distribution across these cells.
FIELD_PROFILE = """async png => {
  const bytes = Uint8Array.from(atob(png), ch => ch.charCodeAt(0));
  const frame = await createImageBitmap(new Blob([bytes], {type:'image/png'}));
  const canvas = document.createElement('canvas');
  canvas.width = 24;
  canvas.height = 16;
  const ctx = canvas.getContext('2d');
  ctx.imageSmoothingQuality = 'high';
  ctx.drawImage(frame, 0, 0, canvas.width, canvas.height);
  frame.close();
  const {data} = ctx.getImageData(0, 0, canvas.width, canvas.height);
  const cells = [];
  for (let i = 0; i < data.length; i += 4)
    cells.push((.2126 * data[i] + .7152 * data[i+1] + .0722 * data[i+2]) / 255);
  return cells;
}"""


def check_handoff(still, live, label):
    # The canvas appears on the frame the still shows, so only encoding and resampling
    # may separate them.
    live_mean = sum(live) / len(live)
    still_mean = sum(still) / len(still)
    brightness_error = abs(still_mean - live_mean) / live_mean
    framing_error = sum(abs(a - b) for a, b in zip(still, live)) / len(live) / live_mean
    print(f"{label}: still/live light {still_mean:.3f}/{live_mean:.3f}, profile error {framing_error:.1%}")
    assert brightness_error < BRIGHTNESS_LIMIT, f"{label}: brightness jumps by {brightness_error:.1%}"
    assert framing_error < FRAMING_LIMIT, f"{label}: composition jumps by {framing_error:.1%}"


def profile(page, fallback):
    # Remove only the foreground from the measurement; the saved screenshot
    # still shows the complete page. Never move the pointer over the field.
    page.evaluate("""fallback => {
      const selector = fallback ? '#qed-home > :not(.qs-poster):not(.qs-field)' :
        '#qed-home > :not(.qs-field)';
      for (const el of document.querySelectorAll(selector)) el.style.visibility = 'hidden';
    }""", fallback)
    try:
        frame = page.screenshot(scale="css")
        return page.evaluate(FIELD_PROFILE, base64.b64encode(frame).decode("ascii"))
    finally:
        page.evaluate("""() => {
          for (const el of document.querySelectorAll('#qed-home > :not(.qs-field)'))
            el.style.visibility = '';
        }""")


STILL = re.compile(r"milky-way-(desktop|mobile|portrait|wide|ultrawide)"
                   r"(-tall|-compact|-short|-square|-landscape|-wide|-medium)?(-1_5x|-2x)?\.")

# Measured on frame zero against the captured stills: encoding and resampling stay well
# below these. A still from another moment, or with other framing, exceeds them.
BRIGHTNESS_LIMIT = .04
FRAMING_LIMIT = .05


def check_frame(page, out, label):
    frame = page.screenshot(path=str(out / f"{label}.png"), scale="css")
    fraction = page.evaluate(VISIBLE_FIELD, base64.b64encode(frame).decode("ascii"))
    assert fraction > .05, f"{label}: galaxy missing from upper band ({fraction:.1%} bright)"
    print(f"{label}: {fraction:.1%} bright in upper band")


def check(browser, url, out, width, height, dpr, theme, fallback):
    mobile = width < 640
    label = f"{width}x{height}-{dpr}x-{theme}-{'still' if fallback else 'live'}"
    context = browser.new_context(
        viewport={"width": width, "height": height},
        device_scale_factor=dpr,
        is_mobile=mobile,
        has_touch=mobile,
        color_scheme=theme,
    )
    try:
        page = context.new_page()
        # Record requests here: the held page clock replaces the page's performance timeline.
        requested = []
        page.on("request", lambda request: requested.append(request.url))
        if not fallback:
            # Hold the page clock. Frames and timers run only when the check advances it, so
            # the crossfade timer cannot start time before frame zero is compared.
            page.clock.install(time=0)
            page.clock.pause_at(1000)
        if fallback:
            # Prevent both the modulepreload and dynamic import from fetching the
            # renderer. The HTML and CSS alone must give the page its background.
            page.route("**/static/milky-way.*.js", lambda route: route.abort())
        response = page.goto(url, wait_until="domcontentloaded")
        assert response and response.ok, f"{label}: home request failed"
        image = page.locator(".qs-poster img")
        details = {
            "source": image.evaluate("async image => { await image.decode(); return image.currentSrc; }"),
            "downloaded": [url for url in requested if STILL.search(url)],
        }
        aspect = width / height
        if mobile:
            if aspect >= 1.5:
                variant = "mobile-wide"
            elif aspect >= 1:
                variant = "mobile-landscape"
            elif aspect >= 4 / 5:
                variant = "mobile-square"
            elif aspect >= 5 / 8:
                variant = "mobile-short"
            elif aspect >= 11 / 20:
                variant = "mobile-compact"
            else:
                variant = "mobile"
        elif aspect < 17 / 20:
            variant = "portrait-tall" if height >= 1150 else "portrait"
        else:
            variant = "ultrawide" if aspect >= 2 else "wide" if aspect >= 5 / 3 else "desktop"
        if variant in ("desktop", "wide", "ultrawide"):
            if height < 570:
                variant += "-short"
            elif height < 750:
                variant += "-medium"
            elif height >= 950 and variant != "ultrawide":
                variant += "-tall"
        if dpr >= 1.75:
            variant += "-2x"
        elif dpr >= 1.25:
            variant += "-1_5x"
        assert f"milky-way-{variant}." in details["source"], label
        assert details["downloaded"] == [details["source"]], f"{label}: wrong still fetched {details}"
        if not fallback:
            # The bridge shows the canvas once it holds frame zero with the still's framing.
            scene = "() => document.getElementById('qed-milky-root').dataset.scene || ''"
            for _ in range(3000):
                if page.evaluate(scene):
                    break
                page.clock.run_for(16)
            else:
                raise AssertionError(f"{label}: the renderer never showed its canvas")
            # The crossfade runs on the compositor, outside the held page clock.
            for _ in range(200):
                if page.evaluate("() => getComputedStyle(document.getElementById('qed-milky-root')).opacity") == "1":
                    break
                time.sleep(.05)
            else:
                raise AssertionError(f"{label}: canvas never became fully visible")
            assert page.evaluate(scene) == "shown", f"{label}: time started before the comparison"
        else:
            assert page.locator("canvas").count() == 0, label
        check_frame(page, out, label)
        field = profile(page, fallback)
        assert page.evaluate("() => document.documentElement.scrollWidth <= innerWidth"), label
        # Check keyboard access without moving the mouse over the decorative field.
        page.keyboard.press("Tab")
        assert page.evaluate("""() => document.activeElement.matches('.qs-skip') &&
          getComputedStyle(document.activeElement).outlineStyle !== 'none'"""), label
        return field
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
            for width, height, dpr in ((390, 844, 1), (390, 844, 3), (1280, 800, 1),
                                       (1512, 982, 2), (1440, 900, 1.5), (1440, 810, 2),
                                       (1920, 1080, 1), (1920, 800, 1), (768, 1024, 2),
                                       (360, 640, 2), (600, 450, 2), (568, 320, 2),
                                       (430, 800, 2), (600, 610, 2), (640, 400, 2),
                                       (800, 500, 2), (1000, 625, 2), (1080, 450, 1.5),
                                       (390, 664, 3), (375, 548, 2), (820, 1180, 2),
                                       (1024, 1292, 2), (1920, 970, 1), (1512, 865, 2)):
                for theme in ("light", "dark"):
                    profiles = [check(browser, args.base_url.rstrip("/") + "/", args.out,
                                      width, height, dpr, theme, fallback)
                                for fallback in (True, False)]
                    check_handoff(*profiles, f"{width}x{height}-{dpr}x-{theme}")
        finally:
            browser.close()


if __name__ == "__main__":
    main()
