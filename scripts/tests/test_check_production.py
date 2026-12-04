"""Behaviour of scripts/check-production.sh, the check that production keeps up with main."""

import json
import unittest

from support import Scratch

HANDED_OFF = "2026-12-02T10:00:00Z"
HANDED_OFF_EPOCH = 1796205600


class ProductionCheck(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.older = self.s.commit({"crates/a.rs": "a"})
        self.released = self.s.commit({"crates/a.rs": "b"})
        self.later = self.s.commit({"crates/a.rs": "c"})
        self.s.state = {"deployments": [], "writer_runs": {}}
        self.body = self.s.dir / "version.json"
        self.serve(self.released)

    def record(self, sha, state="success", written=HANDED_OFF):
        self.s.state["deployments"].insert(
            0,
            {
                "id": len(self.s.state["deployments"]) + 1,
                "sha": sha,
                "environment": "image-handoff",
                "statuses": [
                    {"state": state, "log_url": "https://github.com/stubbi/qed/actions/runs/700", "created_at": written}
                ],
            },
        )
        self.s.state["writer_runs"]["700"] = {
            "head_branch": "main",
            "path": ".github/workflows/images.yaml",
            "created_at": "2026-12-02T09:00:00Z",
            "updated_at": "2026-12-02T11:00:00Z",
        }

    def serve(self, commit):
        self.body.write_text(json.dumps({"version": "0.1.0", "commit": commit, "images": {}}))

    def check(self, minutes_later, mode="live", **env):
        return self.s.run(
            "check-production.sh",
            env={
                "QED_PRODUCTION": mode,
                "LAG_MINUTES": "60",
                "NOW": str(HANDED_OFF_EPOCH + minutes_later * 60),
                "FAKE_CURL_BODY": str(self.body),
                **env,
            },
        )

    def assertPasses(self, result, text):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(text, result.stdout)

    def assertFails(self, result, text):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(text, result.stdout)

    def test_checks_availability_before_the_first_handoff(self):
        self.assertPasses(self.check(300), "database health check passes")
        self.assertPasses(self.check(300), "release freshness cannot be compared")
        self.assertFails(self.check(1, FAKE_CURL_FAIL="1"), "version does not answer")
        self.body.write_text("<html>")
        self.assertFails(self.check(1), "names no commit")

    def test_fails_database_health_with_or_without_a_handoff(self):
        self.assertFails(self.check(1, FAKE_CURL_HEALTH_FAIL="1"), "healthz does not answer")
        self.record(self.released)
        self.assertFails(self.check(1, FAKE_CURL_HEALTH_FAIL="1"), "healthz does not answer")

    def test_reports_unavailability_without_a_handoff_while_held(self):
        self.assertPasses(self.check(1, mode="held", FAKE_CURL_FAIL="1"), "held:")
        self.assertPasses(self.check(1, mode="held", FAKE_CURL_HEALTH_FAIL="1"), "held:")

    def test_passes_when_production_runs_the_latest_release(self):
        self.record(self.released)
        self.assertPasses(self.check(300), "main's latest release")

    def test_passes_when_production_runs_a_later_commit(self):
        self.record(self.released)
        self.serve(self.later)
        self.assertPasses(self.check(300), "later than the last recorded release")

    def test_waits_for_a_release_younger_than_the_limit(self):
        self.record(self.released)
        self.serve(self.older)
        self.assertPasses(self.check(59), "has until 60 minutes")

    def test_fails_when_production_lags_past_the_limit(self):
        self.record(self.released)
        self.serve(self.older)
        self.assertFails(self.check(61), "handed off 61 minutes ago")

    def test_fails_when_the_site_does_not_answer_or_names_no_commit(self):
        self.record(self.released)
        self.assertFails(self.check(1, FAKE_CURL_FAIL="1"), "does not answer")
        self.body.write_text("<html>")
        self.assertFails(self.check(1), "names no commit")

    def test_compares_with_the_newest_successful_release(self):
        self.record(self.released)
        self.record(self.later, state="failure")
        self.assertPasses(self.check(300), "main's latest release")

    def test_ignores_a_record_another_workflow_wrote(self):
        self.record(self.later)
        self.s.state["writer_runs"]["700"]["path"] = ".github/workflows/other.yaml"
        self.assertPasses(self.check(300), "has not handed off a release yet")

    def test_reports_without_failing_while_qed_is_held(self):
        self.record(self.released)
        self.serve(self.older)
        self.assertPasses(self.check(61, mode="held"), "held: production runs")
        self.assertPasses(self.check(1, mode="held", FAKE_CURL_FAIL="1"), "held:")

    def test_refuses_an_unknown_mode(self):
        self.assertEqual(self.check(1, mode="maybe").returncode, 2)


if __name__ == "__main__":
    unittest.main()
