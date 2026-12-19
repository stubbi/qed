"""Exercise the browser check's production routing and failure handling."""
from contextlib import nullcontext, redirect_stdout
from io import StringIO
from pathlib import Path
import runpy
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, call, patch


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "crates/qed-web/tests/e2e/check_site.py"
ORIGIN = "https://qedsquare.com"
RELEASE = "00000000-0000-4000-8000-000000000001"


class ProductionBrowserTest(unittest.TestCase):
    def run_check(self, *, withdrawn=False, reject=None, search_link=True, safe_area_failure=False,
                  bad_media_kit=False, options=()):
        playwright = MagicMock()
        request = playwright.request.new_context.return_value
        reply = MagicMock()
        reply.status = 200
        reply.json.return_value = {
            "id": RELEASE, "withdrawn": withdrawn,
            "results": [
                {"name": "Private", "status": "unlisted"},
                {"name": "Smoke.é'x", "status": "verified"},
            ],
        }
        request.get.side_effect = [reply]
        browser = playwright.chromium.launch.return_value
        context = browser.new_context.return_value
        page = context.new_page.return_value
        page.viewport_size = {"width": 390, "height": 844}
        search = MagicMock()
        search.count.return_value = int(search_link)
        specimens = MagicMock()
        specimens.count.return_value = 3
        specimens.evaluate_all.return_value = [True] * 3

        # Exercise the public press checker with the same bytes the server embeds.
        assets = ROOT / "web/static/press"
        downloads = MagicMock()
        links, events = [], []
        for name in sorted(p.name for p in assets.iterdir() if p.suffix in (".svg", ".png", ".zip")):
            link = MagicMock()
            link.get_attribute.return_value = f"/static/press/{name}"
            links.append(link)
            path = assets / name
            if bad_media_kit and name == "qed-media-kit.zip":
                path = assets / "qed-compact-mark.svg"
            events.append(nullcontext(SimpleNamespace(value=SimpleNamespace(
                suggested_filename=name, path=lambda path=path: str(path),
            ))))
        downloads.all.return_value = links
        page.expect_download.side_effect = events
        page.request.get.return_value = SimpleNamespace(
            ok=True, body=lambda: (ROOT / "web/static/favicon.svg").read_bytes(),
        )

        # Explore's search field and its suggestions: open after typing, closed after Escape.
        field = MagicMock()
        expanded = iter(["true", "false"] * 8)
        attributes = {"role": "combobox", "aria-controls": "xq-sg", "aria-activedescendant": "xq-sg-0"}
        field.get_attribute.side_effect = (
            lambda name: next(expanded) if name == "aria-expanded" else attributes.get(name)
        )
        field.input_value.return_value = "prim"
        suggestions = MagicMock()
        suggestions.first.get_attribute.side_effect = (
            lambda name: {"id": "xq-sg-0", "aria-selected": "true", "data-kind": "t"}.get(name)
        )

        # The header's search field: "/" focuses it, and Escape closes its suggestions.
        header_field = MagicMock()
        header_field.get_attribute.side_effect = lambda name: "false" if name == "aria-expanded" else None
        header_list = MagicMock()
        header_list.is_visible.return_value = False

        def locator(selector):
            if selector == "#qa-q":
                return header_field
            if selector == "#qa-q-sg":
                return header_list
            if selector == ".press-preview img":
                return specimens
            if selector == "main a[download]":
                return downloads
            if selector == "#xq":
                return field
            if selector == "#xq-sg [role=option]":
                return suggestions
            return search

        page.locator.side_effect = locator
        visited = []

        def goto(url, **_):
            visited.append(url.removeprefix(ORIGIN))
            page.url = url
            return SimpleNamespace(
                status=404 if url.endswith("/no/such/page") else 200,
                headers={"content-type": "text/html; charset=utf-8"},
                request=SimpleNamespace(redirected_from=object() if url == reject else None),
            )

        page.goto.side_effect = goto
        def evaluate(code, *args):
            if "dataset.keyboardTest = String(i)" in code:
                return {"total": 1, "main": 1}
            if "document.activeElement?.dataset.keyboardTest" in code:
                return "0"
            if code == "document.activeElement && document.activeElement.id":
                return "qa-q"
            if "const outside = targets.filter" in code:
                return {"outside": ["Sign in"] if safe_area_failure else [], "scroll": False, "cropped": False}
            if args:
                if isinstance(args[0], list):
                    return [""] * len(args[0])
                return 0
            if "scrollWidth" in code:
                return {"overflow": 0, "small": [], "h1": 1}
            if "outlineStyle" in code:
                return "ok"
            return []

        page.evaluate.side_effect = evaluate
        api = SimpleNamespace(
            Error=RuntimeError,
            sync_playwright=MagicMock(),
        )
        api.sync_playwright.return_value.__enter__.return_value = playwright
        with TemporaryDirectory() as directory, redirect_stdout(StringIO()) as stdout:
            axe = Path(directory, "axe.js")
            axe.write_text("// axe fixture")
            argv = [str(SCRIPT), ORIGIN, directory, str(axe),
                    "--production", "--release", RELEASE, *options]
            with patch.object(sys, "argv", argv), patch.dict(sys.modules, {"playwright.sync_api": api}):
                with self.assertRaises(SystemExit) as exited:
                    runpy.run_path(str(SCRIPT), run_name="__main__")
            return exited.exception.code, stdout.getvalue(), visited, playwright

    def test_public_release_and_browser_matrix(self):
        executable = "/tmp/chrome with spaces"
        code, output, visited, playwright = self.run_check(options=("--chrome-executable", executable))
        self.assertEqual(code, 0)
        self.assertEqual(visited.count(f"/r/{RELEASE}/theorems/Smoke.%C3%A9%27x"), 4)
        self.assertEqual(visited.count("/explore?q=Smoke.%C3%A9%27x"), 4)
        page = playwright.chromium.launch.return_value.new_context.return_value.new_page.return_value
        self.assertEqual(page.locator.call_args_list.count(
            call(f'main a[href="/r/{RELEASE}/theorems/Smoke.%C3%A9%27x"]')
        ), 4)
        self.assertEqual(visited.count("/press"), 4)
        self.assertEqual(page.expect_download.call_count, 7)
        self.assertEqual(visited.count("/no/such/page"), 4)
        self.assertEqual(visited.count("/connect"), 4)
        self.assertIn("0 problems", output)
        self.assertNotIn("Private", output)
        self.assertFalse(any(path.startswith("/p/mathlib") for path in visited))
        self.assertEqual(playwright.request.new_context.return_value.get.call_args_list, [
            call(f"{ORIGIN}/api/v1/native/releases/{RELEASE}", max_redirects=0, timeout=15000),
        ])
        self.assertEqual(playwright.chromium.launch.call_args.kwargs["executable_path"], Path(executable))
        context_calls = playwright.chromium.launch.return_value.new_context.call_args_list
        self.assertEqual(
            {(call.kwargs["viewport"]["width"], call.kwargs["color_scheme"]) for call in context_calls},
            {(390, "light"), (390, "dark"), (1280, "light"), (1280, "dark")},
        )
        self.assertTrue(all(not call.kwargs["bypass_csp"] for call in context_calls))

    def test_redirect_fails_even_if_the_final_url_matches(self):
        code, output, _, _ = self.run_check(reject=ORIGIN + "/")
        self.assertEqual(code, 1)
        self.assertIn("expected HTTP 200 HTML without a redirect", output)

    def test_search_must_link_to_the_exact_release(self):
        code, output, _, _ = self.run_check(search_link=False)
        self.assertEqual(code, 1)
        self.assertEqual(output.count("missing the exact published theorem link"), 4)

    def test_cutout_failure_is_reported_in_both_window_heights(self):
        code, output, _, playwright = self.run_check(safe_area_failure=True)
        self.assertEqual(code, 1)
        self.assertEqual(output.count("safe-area layout at 844px"), 4)
        self.assertEqual(output.count("safe-area layout at 480px"), 4)
        page = playwright.chromium.launch.return_value.new_context.return_value.new_page.return_value
        page.set_viewport_size.assert_any_call({"width": 390, "height": 480})

    def test_press_download_failure_is_reported(self):
        code, output, _, _ = self.run_check(bad_media_kit=True)
        self.assertEqual(code, 1)
        self.assertIn("press 390 light: invalid media kit archive", output)

    def test_rejects_withdrawn_or_unlisted_evidence(self):
        for settings in ({"withdrawn": True}, {"options": ("--theorem", "Private")}):
            with self.subTest(settings=settings):
                code, output, visited, _ = self.run_check(**settings)
                self.assertIsInstance(code, str)
                self.assertNotIn("Private", code + output)
                self.assertFalse(visited)


if __name__ == "__main__":
    unittest.main()
