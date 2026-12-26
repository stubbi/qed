"""Behaviour of scripts/check-production.sh, the check that production works through its queue
and keeps up with main."""

import json
import unittest
from datetime import datetime, timezone

from support import Scratch

HANDED_OFF = "2026-12-02T10:00:00Z"
HANDED_OFF_EPOCH = 1796205600
WORKER_IMAGE = (
    "ghcr.io/stubbi/qed-worker:main-20261202090000-1111111@sha256:" + "2" * 64
)

# Public checkpoint at 2026-12-20T01:35:17Z, witnessed by Rekor 4500476602.
HEAD = {
    "seq": 4420,
    "head": "1e1bb241932e0301f6cc2915fd62adfe850e247ed08323443463bffc951f14ca",
    "signature": "sCIcVQLkS9WoX02O0yo4QHSzDxiSbUz5azSew5CJ6Hu7+JBp7ulH73taVgYYUwi3p4P919GpgJ5EMykcIvSjCA==",
    "key_id": "ed25519:4a2395b2f07a7561",
    "signature_valid": True,
}
ENTRY = {
    "seq": 4420, "entry_sha256": HEAD["head"],
    "attestation_sha256": "5a5ca4e1c2e6758ffd399a9d5eba8efd7a8592a9af1876ee21ea7f99a333a55a",
    "prev": "7412769cb77d25ab9c7120dd36b6cd8a0cf9e8d3b991c4d71669c41b5cbd5c8b",
}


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
        "workers": [{"name": "worker-111111111111-aabbcc", "last_locked_at": iso(now - 60)}],
        "runs": {
            "last_hour": {"ended": 6, "public_pass": 4, "public_fail": 1, "fault": 0, "abandoned": 0},
            "last_day": {"ended": 120, "public_pass": 90, "public_fail": 7, "fault": 2, "abandoned": 3},
            "running": 2,
            "last_finished_at": iso(now - 300),
        },
        "worker_starts": {"last_hour": 0, "last_day": 1, "first_seen": [iso(now - 5 * 3600)]},
        "candidates": [],
        "last_verification_at": None,
        "verifications_last_day": 0,
        "log_head": HEAD.copy(),
        "fixtures": False,
        "library_replays": [],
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
        self.entry = self.s.dir / "entry.json"
        self.entry.write_text(json.dumps(ENTRY))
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
        self.body.write_text(
            json.dumps({"version": "0.1.0", "commit": commit, "images": {"worker": WORKER_IMAGE}})
        )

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
                "FAKE_CURL_ENTRY_BODY": str(self.entry),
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

    def test_verifies_the_signed_head_independently_of_the_status_boolean(self):
        self.with_status(lambda body, now: body["log_head"].update(signature_valid=False))
        self.assertPasses(self.check(1), "verified log entry 4420")
        for field, value in [("signature", "A" + HEAD["signature"][1:]), ("head", "0" * 64),
                             ("signature", HEAD["signature"][:-3] + "B=="),
                             ("seq", 4419), ("key_id", "ed25519:wrong")]:
            with self.subTest(field=field):
                self.with_status(lambda body, now: body["log_head"].update({field: value}))
                self.assertFails(self.check(1), "signed log check failed")

    def test_an_unavailable_head_does_not_hide_a_late_release(self):
        self.record(self.later)
        self.with_status(lambda body, now: body.update(log_head=None))
        result = self.check(300)
        self.assertFails(result, "signed log check failed")
        self.assertIn("handed off 300 minutes ago", result.stdout)

    def test_verifies_the_entry_committed_to_by_the_signed_head(self):
        self.assertFails(self.check(1, FAKE_CURL_ENTRY_FAIL="1"), "signed log check failed")
        for field in ("entry_sha256", "attestation_sha256", "prev", "seq"):
            self.entry.write_text(json.dumps({**ENTRY, field: 1 if field == "seq" else "0" * 64}))
            self.assertFails(self.check(1), "signed log check failed")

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
        self.assertPasses(
            result, "runs in the last hour: 6 ended (4 public pass, 1 public fail, 0 fault), 0 abandoned"
        )
        self.assertIn("verify jobs: 3 ready, 0 held, 1 delayed", result.stdout)
        self.assertIn("1 worker starts in the last day", result.stdout)
        self.assertIn("main's latest release", result.stdout)

    def test_fails_when_ready_jobs_see_no_run_end_for_two_hours(self):
        def stalled(last_run_minutes, ready_minutes=180):
            def change(body, now):
                body["runs"]["last_finished_at"] = iso(now - last_run_minutes * 60)
                body["queue"]["verify"]["classes"][0]["oldest_ready_since"] = iso(now - ready_minutes * 60)

            return change

        self.with_status(stalled(119))
        self.assertPasses(self.check(1), "runs in the last hour")
        self.with_status(stalled(121))
        result = self.check(1)
        self.assertFails(result, "3 verify jobs are ready, the oldest since")
        self.assertIn("no run of any visibility has ended with a result", result.stdout)
        self.assertIn("over 2 hours ago", result.stdout)
        self.record(self.released)
        self.assertFails(self.check(300), "3 verify jobs are ready")

    def test_a_burst_after_an_idle_queue_or_a_seal_is_no_stall(self):
        # No run ended for hours because nothing was ready; jobs came 10 minutes ago, or a replay
        # released its held jobs.
        def burst(ready_minutes):
            def change(body, now):
                body["runs"]["last_finished_at"] = iso(now - 6 * 3600)
                body["queue"]["verify"] = {
                    "ready": 6000,
                    "held": 0,
                    "delayed": 0,
                    "classes": [verify_class("M", ready=6000, oldest_ready_since=iso(now - ready_minutes * 60))],
                }

            return change

        self.with_status(burst(10))
        self.assertPasses(self.check(1), "verify jobs: 6000 ready")
        self.with_status(burst(119))
        self.assertPasses(self.check(1), "verify jobs: 6000 ready")
        # Two hours later with still no run ended, it is a stall.
        self.with_status(burst(121))
        self.assertFails(self.check(1), "6000 verify jobs are ready")

    def test_fails_when_ready_jobs_never_saw_a_run_end(self):
        def never(body, now):
            body["runs"]["last_finished_at"] = None
            body["queue"]["verify"]["classes"][0]["oldest_ready_since"] = iso(now - 3 * 3600)

        self.with_status(never)
        self.assertFails(self.check(1), "has ended with a result yet.")
        # Jobs that came a minute ago into a new deployment are no stall.
        self.with_status(lambda body, now: body["runs"].update(last_finished_at=None))
        self.assertPasses(self.check(1), "runs in the last hour")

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

    # PARKED_BATCH=on: batch work is parked on purpose, and only interactive verify jobs are judged.

    def parked_batch(self, ready=0, ready_minutes=None, ended=5 * 3600, claimed=5 * 3600, running=0):
        """Serve 9,907 batch jobs ready for days beside `ready` interactive ones, the oldest ready
        for `ready_minutes`; a run last ended and the worker last claimed so many seconds ago."""

        def change(body, now):
            oldest = None if ready_minutes is None else iso(now - ready_minutes * 60)
            body["queue"]["verify"] = {
                "ready": 9907 + ready,
                "held": 0,
                "delayed": 0,
                "classes": [verify_class("S", ready=9907 + ready, oldest_ready_since=iso(now - 3 * 86400))],
                "interactive": {"ready": ready, "oldest_ready_since": oldest},
            }
            body["runs"].update(last_finished_at=iso(now - ended), running=running)
            body["workers"][0]["last_locked_at"] = iso(now - claimed)

        self.with_status(change)

    def test_parked_batch_work_is_no_stall_and_needs_no_claim(self):
        self.record(self.released)
        self.parked_batch()
        result = self.check(300, PARKED_BATCH="on")
        self.assertPasses(result, "Only interactive verify jobs are judged: 0 ready.")
        self.assertIn("verify jobs: 9907 ready", result.stdout)
        for env in ({}, {"PARKED_BATCH": "off"}):
            result = self.check(300, **env)
            self.assertFails(result, "9907 verify jobs are ready")
            self.assertIn("no worker ID for advertised revision 1111111", result.stdout)
            self.assertNotIn("PARKED_BATCH", result.stdout)

    def test_a_check_that_just_came_is_no_stall_while_batch_work_is_parked(self):
        self.record(self.released)
        self.parked_batch(ready=2, ready_minutes=59)
        self.assertPasses(self.check(300, PARKED_BATCH="on"), "judged: 2 ready")

    def test_fails_when_checks_wait_an_hour_while_batch_work_is_parked(self):
        self.record(self.released)
        self.parked_batch(ready=2, ready_minutes=61, claimed=60)
        result = self.check(300, PARKED_BATCH="on")
        self.assertFails(result, "2 interactive verify jobs are ready, the oldest since")
        self.assertIn("over 1 hour ago", result.stdout)
        self.assertNotIn("no worker ID", result.stdout)
        # Runs end, but the advertised worker takes none of the work.
        self.parked_batch(ready=2, ready_minutes=61, ended=60)
        result = self.check(300, PARKED_BATCH="on")
        self.assertFails(result, "no worker ID for advertised revision 1111111")
        self.assertNotIn("interactive verify jobs are ready", result.stdout)
        # Checks wait, and others end and are claimed.
        self.parked_batch(ready=2, ready_minutes=61, ended=60, claimed=60)
        self.assertPasses(self.check(300, PARKED_BATCH="on"), "worker revision 1111111 claimed work")

    def test_does_not_judge_a_release_without_interactive_counts_while_batch_work_is_parked(self):
        self.record(self.released)
        self.with_status(self.stalled)
        # Without a minute of grace the last claim is too old, were it judged.
        result = self.check(300, PARKED_BATCH="on", LAG_MINUTES="0")
        self.assertPasses(result, "This release does not count interactive verify jobs")
        self.assertIn("main's latest release", result.stdout)

    def test_rejects_malformed_interactive_counts_while_batch_work_is_parked(self):
        self.record(self.released)
        for ready, ready_minutes in [(-1, None), ("two", 5), (2, None)]:
            with self.subTest(ready=ready):
                self.parked_batch()
                served = self.status

                def status(now):
                    body = served(now)
                    body["queue"]["verify"]["interactive"] = {
                        "ready": ready,
                        "oldest_ready_since": ready_minutes and iso(now - ready_minutes * 60),
                    }
                    return body

                self.status = status
                self.assertFails(self.check(300, PARKED_BATCH="on"), "malformed run or verify-class counts")

    def test_refuses_an_unknown_parked_batch(self):
        self.assertEqual(self.check(1, PARKED_BATCH="yes").returncode, 2)

    def test_worker_starts_are_data_and_not_judged(self):
        # Every release starts a new worker; QedWorkerRestarting in stubbi/cloud reads restarts.
        self.with_status(
            lambda body, now: body.update(
                worker_starts={
                    "last_hour": 2,
                    "last_day": 5,
                    "first_seen": [iso(now - m * 60) for m in (10, 40, 70, 100, 110)],
                }
            )
        )
        self.assertPasses(self.check(1), "5 worker starts in the last day")

    def test_requires_the_advertised_worker_to_claim_active_work_after_the_release_grace(self):
        self.record(self.released)
        self.assertPasses(self.check(61), "worker revision 1111111 claimed work")

        def wrong_worker(body, now):
            body["workers"][0]["name"] = "worker-aaaaaaaaaaaa-aabbcc"

        self.with_status(wrong_worker)
        self.assertFails(self.check(61), "no worker ID for advertised revision 1111111")
        self.assertPasses(self.check(59), "has until the 60-minute release grace")

    def test_requires_a_recent_worker_claim_while_verification_work_is_active(self):
        self.record(self.released)

        def stale_worker(body, now):
            body["workers"][0]["last_locked_at"] = iso(now - 61 * 60)

        self.with_status(stale_worker)
        self.assertFails(self.check(61), "claimed work in the last 60 minutes")

        def future_worker(body, now):
            body["workers"][0]["last_locked_at"] = iso(now + 301)

        self.with_status(future_worker)
        self.assertFails(self.check(61), "claimed work in the last 60 minutes")

    def test_long_running_work_without_new_claims_is_inconclusive(self):
        self.record(self.released)

        def running(body, now):
            body["queue"]["verify"]["ready"] = 0
            body["queue"]["verify"]["classes"] = [verify_class("M")]
            body["runs"]["running"] = 1
            body["workers"][0]["last_locked_at"] = iso(now - 61 * 60)

        self.with_status(running)
        self.assertPasses(self.check(61), "only running work remains")

    def test_running_work_requires_the_advertised_worker_without_ready_jobs(self):
        self.record(self.released)

        def running(body, now):
            body["queue"]["verify"]["ready"] = 0
            body["queue"]["verify"]["classes"] = [verify_class("M")]
            body["runs"]["running"] = 1
            body["workers"][0]["name"] = "worker-aaaaaaaaaaaa-aabbcc"

        self.with_status(running)
        self.assertFails(self.check(61), "no worker ID for advertised revision 1111111")

    def test_reports_a_wrong_active_worker_without_failing_while_qed_is_held(self):
        self.record(self.released)
        self.with_status(lambda body, now: body["workers"][0].update(name="worker-aaaaaaaaaaaa-aabbcc"))
        self.assertPasses(self.check(61, mode="held"), "held: verification work is active")

    def test_rejects_malformed_active_work_counts(self):
        self.record(self.released)
        changes = [
            lambda body: body["runs"].update(running="two"),
            lambda body: body["runs"].update(running=-1),
            lambda body: body["queue"]["verify"]["classes"][0].update(ready=-3),
            lambda body: body["queue"]["verify"].update(ready=4),
            lambda body: body.update(workers={}),
        ]
        for change in changes:
            with self.subTest(change=change):
                self.with_status(lambda body, now: change(body))
                self.assertFails(self.check(61), "malformed run or verify-class counts")

    def test_does_not_require_a_worker_claim_while_verification_is_idle(self):
        self.record(self.released)

        def idle(body, now):
            body["queue"]["verify"]["ready"] = 0
            body["queue"]["verify"]["classes"] = [verify_class("M")]
            body["runs"]["running"] = 0
            body["workers"] = []

        self.with_status(idle)
        self.assertPasses(self.check(61), "main's latest release")

    def test_does_not_require_a_worker_claim_for_only_parked_work(self):
        self.record(self.released)

        def parked(body, now):
            body["queue"]["verify"] = {
                "ready": 2,
                "held": 0,
                "delayed": 0,
                "classes": [verify_class("XL", ready=2, oldest_ready_since=iso(now - 3 * 86400))],
            }
            body["runs"]["running"] = 0
            body["workers"] = []

        self.with_status(parked)
        self.assertPasses(self.check(61), "main's latest release")

    def test_rejects_an_unversioned_advertised_worker_when_work_is_active(self):
        self.record(self.released)
        self.body.write_text(
            json.dumps(
                {
                    "version": "0.1.0",
                    "commit": self.released,
                    "images": {"worker": "ghcr.io/stubbi/qed-worker@sha256:" + "2" * 64},
                }
            )
        )
        self.assertFails(self.check(61), "does not advertise a worker image with a source revision")

    @staticmethod
    def stalled(body, now):
        body["runs"]["last_finished_at"] = iso(now - 5 * 3600)
        body["queue"]["verify"]["classes"][0]["oldest_ready_since"] = iso(now - 5 * 3600)

    def test_reports_the_status_with_a_stall(self):
        self.with_status(self.stalled)
        result = self.check(1)
        self.assertFails(result, "3 verify jobs are ready")
        self.assertIn("status: runs in the last hour", result.stdout)

    def test_a_stall_does_not_hide_a_release_that_did_not_arrive(self):
        self.with_status(self.stalled)
        self.record(self.released)
        self.serve(self.older)
        result = self.check(61)
        self.assertFails(result, "3 verify jobs are ready")
        self.assertIn("main's latest release", result.stdout)
        self.assertIn("handed off 61 minutes ago", result.stdout)
        self.assertEqual(result.stdout.count("FAIL:"), 1, result.stdout)
        # A healthy status leaves the release alone to fail.
        self.status = healthy
        result = self.check(61)
        self.assertFails(result, "handed off 61 minutes ago")
        self.assertNotIn("verify jobs are ready", result.stdout)

    def test_names_held_jobs_when_runs_stall(self):
        def holding(held):
            def change(body, now):
                self.stalled(body, now)
                body["queue"]["verify"]["held"] = held

            return change

        self.with_status(holding(6000))
        self.assertFails(self.check(1), "6000 verify jobs are still held for a library replay, which QED no longer runs")
        self.with_status(holding(0))
        self.assertNotIn("held for a library replay", self.check(1).stdout)

    def test_reports_a_stall_without_failing_while_qed_is_held(self):
        self.with_status(self.stalled)
        self.assertPasses(self.check(1, mode="held"), "held: 3 verify jobs are ready")

    def test_reports_a_status_without_the_counts_and_does_not_judge_it(self):
        def older_release(body, now):
            for key in ("runs", "worker_starts"):
                del body[key]
            del body["queue"]["verify"]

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


if __name__ == "__main__":
    unittest.main()
