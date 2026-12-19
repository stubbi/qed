"""Behaviour of scripts/ship.sh."""

import subprocess
import unittest

from support import Scratch


class Ship(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        origin = self.s.dir / "origin.git"
        subprocess.run(["git", "init", "-q", "--bare", str(origin)], check=True)
        self.s.git("remote", "add", "origin", str(origin))
        self.s.commit({"README.md": "a"})
        self.s.git("switch", "-q", "-c", "feature")
        self.s.commit({"crates/x.rs": "b"})
        self.pr = {
            "number": 5,
            "headRefName": "feature",
            "isDraft": False,
            "url": "https://github.com/stubbi/qed/pull/5",
            "state": "MERGED",
            "mergeCommit": {"oid": "3" * 40},
            "labels": [{"name": "ship"}],
            "comments": [{"body": "The merge train took this off: these checks failed."}],
        }
        self.s.state = {"prs": [self.pr]}

    def ship(self, *args):
        return self.s.run("ship.sh", "feature", *args)

    def labelled(self):
        return [c[-1] for c in self.s.calls() if c[:2] == ["pr", "edit"]]

    def pushed(self):
        return self.s.git("ls-remote", "--heads", "origin", "feature") != ""

    def test_pushes_labels_and_reports_the_merge(self):
        result = self.ship()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.pushed())
        self.assertEqual(self.labelled(), ["ship"])
        self.assertIn("merged as 3333333", result.stdout)

    def test_refuses_a_draft_before_labelling_it(self):
        self.pr["isDraft"] = True
        result = self.ship()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gh pr ready 5", result.stderr)
        self.assertEqual(self.labelled(), [])

    def test_refuses_a_pull_request_that_conflicts_before_labelling_it(self):
        # GitHub runs no pull_request workflow on it, so the label would wake nothing.
        self.pr["mergeable"] = False
        result = self.ship()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("#5 conflicts with main", result.stderr)
        self.assertIn("Merge main into feature", result.stderr)
        self.assertEqual(self.labelled(), [])

    def test_labels_when_github_has_not_said_whether_it_conflicts(self):
        self.pr["mergeable"] = None
        result = self.s.run("ship.sh", "feature", env={"SHIP_MERGEABLE_WAIT": "0"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.labelled(), ["ship"])
        self.assertIn("has not said yet", result.stderr)

    def test_opens_a_pull_request_when_there_is_none(self):
        self.s.state["prs"] = []
        result = self.ship("--no-wait")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(any(c[:2] == ["pr", "create"] for c in self.s.calls()))
        self.assertEqual(self.labelled(), ["ship"])

    def test_keeps_the_commits_when_asked(self):
        self.assertEqual(self.ship("--merge-commit").returncode, 0)
        self.assertEqual(self.labelled(), ["ship", "merge-commit"])

    def test_stops_with_the_trains_comment_when_it_took_the_label_off(self):
        self.pr.update(state="OPEN", labels=[])
        result = self.ship()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("these checks failed", result.stderr)

    def test_a_dry_run_changes_nothing(self):
        result = self.ship("--dry-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.pushed())
        self.assertEqual(self.labelled(), [])
        self.assertIn("+ gh pr edit 5", result.stdout)


if __name__ == "__main__":
    unittest.main()
