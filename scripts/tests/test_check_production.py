"""Behaviour of scripts/check-production.sh, the check that production works through its queue
and keeps up with main."""

import json
import re
import unittest
from datetime import datetime, timezone

from support import ROOT, Scratch

HANDED_OFF = "2026-12-02T10:00:00Z"
HANDED_OFF_EPOCH = 1796205600
ENV = "v4.33.1-fc-9097e2f9"


def iso(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def verify_class(cost_class, ready=0, held=0, delayed=0, oldest_ready_since=None):
    return {
        "cost_class": cost_class,
        "ready": ready,
        "held": held,
        "delayed": delayed,
        "oldest_ready_since": oldest_ready_since,
    }


def healthy(now):
    """What /api/v1/status answers while runs end and the queue moves, at `now`."""
    classes = [verify_class("M", ready=3, delayed=1, oldest_ready_since=iso(now - 600))]
    return {
        "database": "ok",
        "queue": {
            "jobs": [{"kind": "verify", "state": "queued", "count": 4}],
            "oldest_queued": iso(now - 600),
            "failed_last_day": 0,
            "verify": {"ready": 3, "held": 0, "delayed": 1, "classes": classes},
        },
        "workers": [{"name": "worker-a", "last_locked_at": iso(now - 60)}],
        "runs": {
            "last_hour": {"pass": 4, "fail": 1, "fault": 0, "abandoned": 0},
            "last_day": {"pass": 90, "fail": 7, "fault": 2, "abandoned": 3},
            "running": 2,
            "last_finished_at": iso(now - 300),
        },
        "worker_starts": {"last_hour": 0, "last_day": 1, "first_seen": [iso(now - 5 * 3600)]},
        "candidates": [],
        "last_verification_at": None,
        "verifications_last_day": 0,
        "log_head": None,
        "fixtures": False,
        "library_replays": [],
    }


def replay(roots, not_passed, sealed=False, in_use=True, image="a" * 64):
    """A library replay of ENV under its current key, as the status shows it."""
    return {
        "environment": ENV,
        "image_sha256": image,
        "in_use": in_use,
        "current": {
            "kernels_sha256": "b" * 64,
            "roots": [{"state": state, "count": count} for state, count in roots],
            "sealed": sealed,
            "set_sha256": "c" * 64 if sealed else None,
            "updated_at": not_passed[0]["updated_at"] if not_passed else HANDED_OFF,
            "not_passed": not_passed,
        },
        "older": [],
    }


def root(name, state, attempts, started_at, reason=None):
    return {
        "root": name,
        "state": state,
        "attempts": attempts,
        "interruptions": 0,
        "reason": reason,
        "started_at": started_at,
        "finished_at": None if state in ("running", "waiting") else started_at,
        "updated_at": started_at,
    }


class ProductionCheck(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.older = self.s.commit({"crates/a.rs": "a"})
        self.released = self.s.commit({"crates/a.rs": "b"})
        self.later = self.s.commit({"crates/a.rs": "c"})
        self.s.state = {"deployments": [], "writer_runs": {}}
        self.body = self.s.dir / "version.json"
        self.status_body = self.s.dir / "status.json"
        self.status = healthy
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
        now = HANDED_OFF_EPOCH + minutes_later * 60
        status = self.status(now)
        self.status_body.write_text(status if isinstance(status, str) else json.dumps(status))
        return self.s.run(
            "check-production.sh",
            env={
                "QED_PRODUCTION": mode,
                "LAG_MINUTES": "60",
                "NOW": str(now),
                "FAKE_CURL_BODY": str(self.body),
                "FAKE_CURL_STATUS_BODY": str(self.status_body),
                **env,
            },
        )

    def with_status(self, change):
        """Serve the healthy status at each check's time, changed by `change(status, now)`."""

        def status(now):
            body = healthy(now)
            change(body, now)
            return body

        self.status = status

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
        result = self.check(1, FAKE_CURL_HEALTH_FAIL="1")
        self.assertFails(result, "healthz does not answer")
        self.assertNotIn("health check passes", result.stdout)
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

    # Whether production works through its queue, from /api/v1/status.

    def test_reports_the_runs_and_the_queue_while_they_move(self):
        self.record(self.released)
        result = self.check(300)
        self.assertPasses(result, "runs in the last hour: 4 pass, 1 fail, 0 fault, 0 abandoned")
        self.assertIn("verify jobs: 3 ready, 0 held, 1 delayed", result.stdout)
        self.assertIn("1 worker starts in the last day", result.stdout)
        self.assertIn("main's latest release", result.stdout)

    def test_fails_when_ready_jobs_see_no_run_end_for_two_hours(self):
        def last_run(minutes):
            return lambda body, now: body["runs"].update(last_finished_at=iso(now - minutes * 60))

        self.with_status(last_run(119))
        self.assertPasses(self.check(1), "runs in the last hour")
        self.with_status(last_run(121))
        result = self.check(1)
        self.assertFails(result, "3 verify jobs are ready, and no run of any visibility has ended with a result")
        self.assertIn("over 2 hours ago", result.stdout)
        # Before the release freshness, which would pass.
        self.record(self.released)
        self.assertFails(self.check(300), "3 verify jobs are ready")

    def test_fails_when_ready_jobs_never_saw_a_run_end(self):
        self.with_status(lambda body, now: body["runs"].update(last_finished_at=None))
        self.assertFails(self.check(1), "has ended with a result yet.")

    def test_held_delayed_and_parked_jobs_are_no_stall(self):
        def quiet_queue(body, now):
            body["runs"]["last_finished_at"] = iso(now - 10 * 3600)
            body["queue"]["verify"] = {
                "ready": 2,
                "held": 6000,
                "delayed": 4,
                "classes": [
                    verify_class("M", held=6000, delayed=4),
                    verify_class("XL", ready=2, oldest_ready_since=iso(now - 3 * 86400)),
                ],
            }

        self.with_status(quiet_queue)
        self.assertPasses(self.check(1), "verify jobs: 2 ready, 6000 held, 4 delayed")
        self.assertFails(self.check(1, PARKED_CLASSES="S"), "2 verify jobs are ready")
        self.assertFails(self.check(1, PARKED_CLASSES=""), "2 verify jobs are ready")
        self.assertPasses(self.check(1, PARKED_CLASSES="L,XL"), "runs in the last hour")

    def test_fails_on_a_library_replay_that_cannot_end_in_a_set(self):
        def replays(*items):
            return lambda body, now: body.update(library_replays=list(items))

        started = iso(HANDED_OFF_EPOCH - 3600)
        stuck = root(
            "FormalConjectures.ErdosProblems.«184»..«246»", "fault", 3, started, "kernel: exit code 128"
        )
        self.with_status(replays(replay([("pass", 120), ("fault", 1)], [stuck])))
        self.assertFails(
            self.check(1),
            "The library replay of v4.33.1-fc-9097e2f9 is stuck: root "
            "FormalConjectures.ErdosProblems.«184»..«246» faulted on each of its 3 attempts "
            "(kernel: exit code 128).",
        )
        self.with_status(replays(replay([("pass", 120), ("fail", 1)], [root("Mathlib.A", "fail", 1, started)])))
        self.assertFails(self.check(1), "cannot end in a set: 1 of its roots failed")
        # A fault with attempts left is tried again; a sealed replay is done.
        self.with_status(replays(replay([("pass", 120), ("fault", 1)], [root("Mathlib.A", "fault", 2, started)])))
        self.assertPasses(self.check(1), "runs in the last hour")
        self.with_status(replays(replay([("pass", 200), ("fault", 1)], [stuck], sealed=True)))
        self.assertPasses(self.check(1), "runs in the last hour")
        self.with_status(replays(replay([("pass", 200)], [], sealed=True)))
        self.assertPasses(self.check(1), "runs in the last hour")

    def test_fails_when_a_replay_root_has_not_passed_in_a_day(self):
        def waiting_since(hours):
            def change(body, now):
                roots = [
                    root("Mathlib.B", "running", 1, iso(now - 600)),
                    root("Mathlib.A", "waiting", 1, iso(now - hours * 3600)),
                ]
                body["library_replays"] = [replay([("pass", 50), ("waiting", 1), ("running", 1)], roots)]

            return change

        self.with_status(waiting_since(23))
        self.assertPasses(self.check(1), "runs in the last hour")
        self.with_status(waiting_since(25))
        result = self.check(1)
        self.assertFails(result, "The library replay of v4.33.1-fc-9097e2f9 has been pending for over 24 hours")
        self.assertIn("root Mathlib.A is waiting and has not passed", result.stdout)

    def test_fails_when_workers_keep_starting(self):
        def starts(*minutes_ago, last_hour=0):
            return lambda body, now: body.update(
                worker_starts={
                    "last_hour": last_hour,
                    "last_day": len(minutes_ago),
                    "first_seen": [iso(now - m * 60) for m in minutes_ago],
                }
            )

        self.with_status(starts(70, 80, 90, 100, 110, last_hour=0))
        self.assertFails(self.check(1), "5 worker processes started within an hour (limit 4)")
        self.with_status(starts(80, 90, 100, 110))
        self.assertPasses(self.check(1), "4 worker starts in the last day")
        # Five in two hours, never five in one, and five that are older.
        self.with_status(starts(1, 30, 61, 90, 119))
        self.assertPasses(self.check(1), "5 worker starts in the last day")
        self.with_status(starts(130, 140, 150, 160, 170))
        self.assertPasses(self.check(1), "5 worker starts in the last day")
        # The list is bounded; the count of the last hour is not.
        self.with_status(starts(last_hour=7))
        self.assertFails(self.check(1), "7 worker processes started within an hour")

    def test_reports_every_stall_at_once(self):
        def stalled(body, now):
            body["runs"]["last_finished_at"] = iso(now - 5 * 3600)
            body["library_replays"] = [replay([("fault", 1)], [root("Mathlib.A", "fault", 3, iso(now - 7200))])]

        self.with_status(stalled)
        result = self.check(1)
        self.assertFails(result, "3 verify jobs are ready")
        self.assertIn("is stuck: root Mathlib.A", result.stdout)
        self.assertIn("status: runs in the last hour", result.stdout)

    def test_a_stall_does_not_hide_a_release_that_did_not_arrive(self):
        def stalled(body, now):
            body["library_replays"] = [replay([("fault", 1)], [root("Mathlib.A", "fault", 3, iso(now - 7200))])]

        self.with_status(stalled)
        self.record(self.released)
        self.serve(self.older)
        result = self.check(61)
        self.assertFails(result, "is stuck: root Mathlib.A")
        self.assertIn("main's latest release", result.stdout)
        self.assertIn("handed off 61 minutes ago", result.stdout)
        self.assertEqual(result.stdout.count("FAIL:"), 1, result.stdout)
        # A healthy status leaves the release alone to fail.
        self.status = healthy
        self.assertFails(self.check(61), "handed off 61 minutes ago")
        self.assertNotIn("stuck", self.check(61).stdout)

    def test_judges_only_replays_of_images_the_worker_still_uses(self):
        # The pin moved to a new image (or environment); the old image's stuck root stays in the
        # status, last changed long ago, and is history.
        old = "2026-12-15T09:00:00Z"
        stuck = root("FormalConjectures.ErdosProblems.«184»..«246»", "fault", 3, old, "exit code 128")

        def retired(body, now):
            body["library_replays"] = [
                replay([("pass", 120), ("fault", 1)], [stuck], in_use=False),
                replay([("pass", 40), ("running", 1)], [root("Mathlib.B", "running", 1, iso(now - 600))],
                       image="d" * 64),
            ]

        self.with_status(retired)
        self.assertPasses(self.check(1), "library images in use: 1 of 2")
        # While the worker still uses it, the same root fails the check, however old it is.
        self.with_status(lambda body, now: body.update(library_replays=[replay([("fault", 1)], [stuck])]))
        self.assertFails(self.check(1), "is stuck: root FormalConjectures.ErdosProblems.«184»..«246»")

    def test_names_a_pending_replay_that_holds_jobs_when_runs_stall(self):
        def holding(body, now):
            body["runs"]["last_finished_at"] = iso(now - 3 * 3600)
            body["queue"]["verify"]["held"] = 6000
            body["library_replays"] = [
                replay([("pass", 40), ("running", 1)], [root("Mathlib.B", "running", 1, iso(now - 600))])
            ]

        self.with_status(holding)
        self.assertFails(
            self.check(1), "6000 verify jobs are held for the library replay of v4.33.1-fc-9097e2f9"
        )
        self.with_status(lambda body, now: body["runs"].update(last_finished_at=iso(now - 3 * 3600)))
        self.assertNotIn("held for the library replay", self.check(1).stdout)

    def test_reports_a_stall_without_failing_while_qed_is_held(self):
        self.with_status(lambda body, now: body["runs"].update(last_finished_at=None))
        self.assertPasses(self.check(1, mode="held"), "held: 3 verify jobs are ready")

    def test_reports_a_status_without_the_counts_and_does_not_judge_it(self):
        def older_release(body, now):
            for key in ("runs", "worker_starts"):
                del body[key]
            del body["queue"]["verify"]
            stuck = replay([("fault", 1)], [root("Mathlib.A", "fault", 3, iso(now - 7200))])
            del stuck["in_use"]
            body["library_replays"] = [stuck]

        self.with_status(older_release)
        self.record(self.released)
        result = self.check(300)
        self.assertPasses(result, "note: https://qedsquare.com/api/v1/status has no run counts")
        self.assertIn("main's latest release", result.stdout)

    def test_fails_when_the_status_does_not_answer_or_is_not_json(self):
        self.assertFails(self.check(1, FAKE_CURL_STATUS_FAIL="1"), "api/v1/status does not answer")
        self.assertPasses(self.check(1, mode="held", FAKE_CURL_STATUS_FAIL="1"), "held:")
        self.status = lambda now: "<html>"
        self.assertFails(self.check(1), "answered with something the check cannot read: <html>")

    def test_a_stuck_root_is_one_with_the_attempts_the_code_allows(self):
        code = (ROOT / "crates/qed-core/src/db/library_replay.rs").read_text()
        script = (ROOT / "scripts/check-production.sh").read_text()
        allowed = re.search(r"pub const MAX_ATTEMPTS: i32 = (\d+);", code)
        checked = re.search(r"^REPLAY_ATTEMPTS=(\d+)$", script, re.M)
        self.assertIsNotNone(allowed)
        self.assertIsNotNone(checked)
        self.assertEqual(checked.group(1), allowed.group(1))


if __name__ == "__main__":
    unittest.main()
