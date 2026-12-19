"""Behaviour of scripts/check-course.sh against a fake site: one line per task and variant."""

import json
import subprocess
import tempfile
import threading
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from support import SCRIPTS

SCRIPT = SCRIPTS / "check-course.sh"

COURSE = {
    "slug": "s",
    "episodes": [
        {"code": "1.1", "tasks": [
            {"given": "theorem a : True := by", "starter": "  sorry", "solution": "  trivial",
             "expect": ["a"]},
            {"kind": "questions"},
            {"given": "theorem b : True := by", "starter": "  sorry", "solution": "  rfl",
             "expect": ["b"], "require": {"clean": True}},
        ]},
        {"code": "1.2", "tasks": [
            {"starter": "#eval 1", "solution": "#eval 1", "require": {"contains": ["#eval 1"]},
             "prompt": {"ask": "?", "answer": "1"}},
            {"given": "theorem c : True := by", "starter": "  sorry", "solution": "  trivial",
             "expect": ["c"], "needs": "mathlib"},
        ]},
    ],
}

# What the fake site answers for each (task, region).
OUTCOMES = {
    ("1.1.1", "  sorry"): "sorry",
    ("1.1.1", "  trivial"): "solved",
    ("1.1.3", "  sorry"): "warnings",
    ("1.1.3", "  rfl"): "failed",
    ("1.2.1", "#eval 1"): "solved",
}


class Site(BaseHTTPRequestHandler):
    checks = {}
    seen = []
    # How the site answers a poll: "done", "error" (500), "stalled" (never done) or "null"
    # (done without an outcome).
    mode = "done"

    def log_message(self, *args):
        pass

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Set-Cookie", "qed-dev-learner=guest; Path=/")
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        form = urllib.parse.parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
        task, proof = form["task"][0], form["proof"][0]
        Site.seen.append((task, self.headers.get("Origin"), self.headers.get("Cookie")))
        id = str(len(Site.checks))
        Site.checks[id] = OUTCOMES[(task, proof)]
        self.reply(202, {"id": id, "url": f"/learn/s/checks/{id}", "task": task})

    def do_GET(self):
        id = self.path.rsplit("/", 1)[1]
        if Site.mode == "error":
            self.reply(500, {"code": "db_error", "message": "The database is down."})
        elif Site.mode == "stalled":
            self.reply(200, {"state": "queued", "outcome": None, "step": None})
        elif Site.mode == "null":
            self.reply(200, {"state": "done", "outcome": None, "detail": None})
        else:
            self.reply(200, {"state": "done", "outcome": Site.checks[id],
                             "detail": "line one\nline two"})


class CheckCourse(unittest.TestCase):
    def setUp(self):
        Site.checks, Site.seen, Site.mode = {}, [], "done"
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Site)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.base = f"http://127.0.0.1:{self.server.server_port}"
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.course = Path(tmp.name) / "course.json"
        self.course.write_text(json.dumps(COURSE), encoding="utf-8")

    def run_script(self, *tasks):
        return subprocess.run(
            ["bash", str(SCRIPT), self.base, *tasks],
            env={"PATH": "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin",
                 "QED_COURSE_FILE": str(self.course), "QED_CHECK_TIMEOUT": "1"},
            capture_output=True, text=True, check=False, timeout=60,
        )

    def test_prints_one_line_per_task_and_variant(self):
        r = self.run_script()
        self.assertEqual(r.returncode, 1, r.stderr)
        # Lines that need no check come first; the checks follow in course order.
        self.assertEqual(r.stdout.splitlines(), [
            "skip 1.2.1 reference - none: the task has no expected names",
            "skip 1.2.1 starter - exempt: a prompt whose starter is its answer",
            "skip 1.2.2 - needs mathlib",
            "ok 1.1.1 reference sorry line one line two",
            "ok 1.1.1 solution solved line one line two",
            "ok 1.1.1 starter sorry line one line two",
            "ok 1.1.3 reference warnings line one line two",
            "FAIL 1.1.3 solution failed line one line two",
            "ok 1.1.3 starter warnings line one line two",
            "ok 1.2.1 solution solved line one line two",
        ])
        # One guest for every check, and the site's own origin.
        self.assertEqual({o for _, o, _ in Site.seen}, {self.base})
        self.assertEqual({c for _, _, c in Site.seen[1:]}, {"qed-dev-learner=guest"})

    def test_a_starter_never_passes_without_an_outcome(self):
        # A site that fails, a worker that never finishes, and a check without an outcome say
        # nothing about the starter: each is a FAIL.
        for mode, outcome in (("error", "http-500"), ("stalled", "timeout"), ("null", "")):
            with self.subTest(mode=mode):
                Site.mode = mode
                r = self.run_script("1.1.1")
                self.assertEqual(r.returncode, 1, r.stdout)
                starter = [l for l in r.stdout.splitlines() if " starter " in l]
                self.assertEqual(len(starter), 1)
                self.assertTrue(starter[0].startswith(f"FAIL 1.1.1 starter {outcome}"), starter)
                self.assertFalse([l for l in r.stdout.splitlines() if l.startswith("ok ")])

    def test_reads_a_course_file_relative_to_the_callers_directory(self):
        r = subprocess.run(
            ["bash", str(SCRIPT), self.base, "1.1.1"],
            env={"PATH": "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin",
                 "QED_COURSE_FILE": self.course.name},
            cwd=self.course.parent, capture_output=True, text=True, check=False, timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_checks_only_the_tasks_named(self):
        r = self.run_script("1.1.1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual({t for t, _, _ in Site.seen}, {"1.1.1"})
        self.assertEqual(len(r.stdout.splitlines()), 3)


if __name__ == "__main__":
    unittest.main()
