"""Behaviour of scripts/course-from-videos.py: the course file follows the videos' sources."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from support import ROOT, SCRIPTS

SCRIPT = SCRIPTS / "course-from-videos.py"

STATEMENT = (
    "theorem ex1 : 2 * 3 + 1 = 7 := by\n  sorry\n\n"
    "theorem ex2 (x y : Nat) (h : x = y) :\n    x + x = y + y := by\n  sorry\n\n"
    "-- Finish it.\nexample : 7 * 8 = 56 := by\n  sorry"
)
SOLUTION = (
    "theorem ex1 : 2 * 3 + 1 = 7 := by\n  rfl\n\n"
    "theorem ex2 (x y : Nat) (h : x = y) :\n    x + x = y + y := by\n  rw [h]\n\n"
    "example : 7 * 8 = 56 := by decide"
)


def segment(id, chapter, start):
    return {"id": id, "chapter": chapter, "start": start, "end": start + 1}


class CourseFromVideos(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.episodes = self.dir / "episodes"
        (self.episodes / "1.1-rewriting").mkdir(parents=True)
        self.episode = {
            "code": "1.1",
            "title": "Rewriting: rfl and rw",
            "exercise": {"statement": STATEMENT, "solution": SOLUTION, "ask": "prove them"},
            "exercise_hint": "read the goal after every line",
        }
        self.timeline = {
            "total": 413.4,
            "segments": [
                segment("cold", "rfl says no", 0.6),
                segment("why", "What rfl does", 34.7),
                segment("close", "Too close", 40.0),
                segment("untitled", None, 60.0),
                segment("rw1", "One rewrite", 173.1),
                segment("outro", "Next episode", 406.0),
            ],
        }
        self.write_sources()
        self.overlay = self.dir / "overlay.json"
        self.out = self.dir / "course.json"
        self.write_overlay({
            "course": {"slug": "s", "title": "T"},
            "modules": [{"id": "1", "name": "One", "kind": "core", "quiz": []}],
            "episodes": [{
                "code": "1.1", "module": "1", "outcome": "Prove equations",
                "assignment": "Three proofs", "tasks": [
                    {"stars": 1, "title": "Compute", "at": "why", "from": {"proof": "ex1"},
                     "expect": ["ex1"], "hints": ["Compute both sides.", "@video"]},
                    {"stars": 2, "title": "Rewrite", "at": "rw1", "from": {"proof": "ex2"},
                     "expect": ["ex2"], "hints": ["rw [h]."]},
                    {"stars": 1, "title": "All", "from": {"file": True},
                     "require": {"contains": {"of": "statement", "starting": "example"},
                                 "min_theorems": 1},
                     "hints": ["decide."]},
                ],
            }],
        })

    def write_sources(self):
        folder = self.episodes / "1.1-rewriting"
        (folder / "episode.json").write_text(json.dumps(self.episode), encoding="utf-8")
        (folder / "timeline.json").write_text(json.dumps(self.timeline), encoding="utf-8")

    def write_overlay(self, overlay):
        self.overlay.write_text(json.dumps(overlay), encoding="utf-8")

    def run_script(self, *extra):
        return subprocess.run(
            [sys.executable, "-I", str(SCRIPT), "--episodes", str(self.episodes),
             "--overlay", str(self.overlay), "--out", str(self.out), *extra],
            capture_output=True, text=True, check=False,
        )

    def course(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(self.out.read_text(encoding="utf-8"))

    def test_takes_the_title_chapters_and_length_from_the_video(self):
        e = self.course()["episodes"][0]
        self.assertEqual(e["title"], "Rewriting: rfl and rw")
        self.assertEqual(e["minutes"], 7)
        # The first chapter starts at 0:00. A chapter under 10 s after the one before, one
        # without a name and one in the last 10 s are left out, as in the YouTube description.
        self.assertEqual(
            e["chapters"],
            [["0:00", "rfl says no"], ["0:34", "What rfl does"], ["2:53", "One rewrite"]],
        )
        self.assertEqual(e["stars"], 2)

    def test_a_video_with_two_chapters_has_none(self):
        for s in self.timeline["segments"][2:]:
            s["chapter"] = None
        self.write_sources()
        self.assertEqual(self.course()["episodes"][0]["chapters"], [])

    def test_splits_each_proof_into_statement_starter_and_solution(self):
        ex1, ex2, _ = self.course()["episodes"][0]["tasks"]
        self.assertEqual(ex1["given"], "theorem ex1 : 2 * 3 + 1 = 7 := by")
        self.assertEqual(ex1["starter"], "  sorry")
        self.assertEqual(ex1["solution"], "  rfl")
        self.assertEqual(
            ex2["given"], "theorem ex2 (x y : Nat) (h : x = y) :\n    x + x = y + y := by"
        )
        self.assertEqual(ex2["solution"], "  rw [h]")
        self.assertEqual(ex1["at"], "0:34")
        self.assertEqual(ex2["at"], "2:53")
        self.assertEqual(ex1["hints"], ["Compute both sides.", "Read the goal after every line."])

    def test_a_video_hint_keeps_a_lean_name_as_lean_spells_it(self):
        self.episode["exercise_hint"] = "ex2 needs h first"
        self.write_sources()
        ex1 = self.course()["episodes"][0]["tasks"][0]
        self.assertEqual(ex1["hints"][1], "ex2 needs h first.")

    def test_a_whole_file_task_keeps_the_videos_text(self):
        whole = self.course()["episodes"][0]["tasks"][2]
        self.assertEqual(whole["starter"], STATEMENT)
        self.assertEqual(whole["solution"], SOLUTION)
        self.assertEqual(whole["require"]["contains"], ["example : 7 * 8 = 56 := by"])
        self.assertEqual(list(whole)[:2], ["stars", "title"])

    def test_a_proof_on_the_statement_line_becomes_a_body(self):
        overlay = json.loads(self.overlay.read_text(encoding="utf-8"))
        overlay["episodes"][0]["tasks"] = [
            {"stars": 1, "title": "Decide", "from": {"proof": "example 1"},
             "expect": ["qed_example_1"], "hints": ["decide."]},
        ]
        self.write_overlay(overlay)
        t = self.course()["episodes"][0]["tasks"][0]
        self.assertEqual(t["given"], "-- Finish it.\nexample : 7 * 8 = 56 := by")
        self.assertEqual(t["solution"], "  decide")

    def test_writes_the_same_bytes_every_time(self):
        self.course()
        first = self.out.read_bytes()
        self.course()
        self.assertEqual(self.out.read_bytes(), first)
        self.assertEqual(self.run_script("--check").returncode, 0)

    def test_check_finds_a_changed_video(self):
        self.course()
        self.episode["exercise"]["solution"] = SOLUTION.replace("rw [h]", "rw [← h]")
        self.write_sources()
        result = self.run_script("--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn("differs", result.stderr)

    def test_refuses_a_block_the_video_does_not_have(self):
        overlay = json.loads(self.overlay.read_text(encoding="utf-8"))
        overlay["episodes"][0]["tasks"][0]["from"] = {"proof": "ex9"}
        self.write_overlay(overlay)
        result = self.run_script()
        self.assertEqual(result.returncode, 2)
        self.assertIn("ex9", result.stderr)
        self.assertFalse(self.out.exists())

    def test_refuses_an_unknown_task_field(self):
        overlay = json.loads(self.overlay.read_text(encoding="utf-8"))
        overlay["episodes"][0]["tasks"][0]["requires"] = {}
        self.write_overlay(overlay)
        result = self.run_script()
        self.assertEqual(result.returncode, 2)
        self.assertIn("requires", result.stderr)


class BuiltInOverlay(unittest.TestCase):
    def test_lists_each_episode_once_in_video_order(self):
        overlay = json.loads(
            (ROOT / "web/courses/lean-4-from-scratch.overlay.json").read_text(encoding="utf-8")
        )
        codes = [e["code"] for e in overlay["episodes"]]
        self.assertEqual(len(codes), 42)
        self.assertEqual(len(codes), len(set(codes)))
        self.assertEqual(codes[:4], ["0.0", "0.1", "0.2", "0.3"])


if __name__ == "__main__":
    unittest.main()
