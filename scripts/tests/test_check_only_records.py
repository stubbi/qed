"""Export checks that seal without an attempt, and registration after the seal."""

import unittest
from pathlib import Path
from unittest.mock import patch

from test_check_only_gate import FakeIntake, corpus, export_file, gate, lane_request, no_attempt, reseal, sealed


class NoAttempt(unittest.TestCase):
    def test_analysis_rejection_is_a_fail_but_no_kernel_rejection_or_timing(self):
        for path in ("lane", "batch"):
            result = no_attempt(path=path)
            case = {"expect": {"outcome": "fail", "checks": {"cache_hit": False}}}
            self.assertEqual(gate.judge_case(case, result, {}, {}), ("pass", []))
            self.assertEqual(gate.judge_pair({"ran": True, "result": result}, {"verdict": "fail"}),
                             ("pass", ""))
            self.assertFalse(gate.judge_check("kernels", "all-reject", result, {}, {}))
            self.assertIn("why", gate.lane_measurement(result, gate.ENVIRONMENT))

    def test_an_empty_attempt_list_needs_a_matching_analysis_rejection(self):
        for change in (
            lambda a: a["export_check"].pop("attempts"),
            lambda a: a["export_check"].update(via="batch"),
            lambda a: a["claim"].update(result="pass"),
            lambda a: a["steps"][0].update(counts=False),
            lambda a: a["steps"][0].update(verdict="ok"),
            lambda a: a["steps"].append(sealed()["attestation"]["steps"][0]),
        ):
            self.assertIsNone(gate.run_record(reseal(no_attempt(), change))[0])
        self.assertIsNone(gate.run_record(reseal(sealed(), lambda a: a["export_check"].update(attempts=[])))[0])

    def test_known_declarations_must_name_each_reused_kernel_and_verification(self):
        result = no_attempt(reuse=True)
        case = {"expect": {"outcome": "pass", "checks": {
            "cache_hit": False, "kernels_ran": False, "reused_entries": True}}}
        self.assertEqual(gate.judge_case(case, result, {}, {}), ("pass", []))
        self.assertIn("why", gate.lane_measurement(result, gate.ENVIRONMENT))
        self.assertIsNone(gate.run_record({**result, "sent": {**result["sent"], "fresh": True}})[0])
        for change in (
            lambda a: a["export_check"]["reused"][0]["kernels"].pop(),
            lambda a: a["export_check"]["reused"][0].update(verification="different"),
            lambda a: a["environment"]["tools"][0].update(sha256="f" * 64),
            lambda a: a["steps"][0]["outputs"].update(reused=False),
            lambda a: a["export_check"].update(attempts=[{"why": "request", "path": "lane"}]),
        ):
            self.assertIsNone(gate.run_record(reseal(result, change))[0])


class Registration(unittest.TestCase):
    def setUp(self):
        export = self.enterContext(export_file())
        sha = corpus.sha256(Path(export).read_bytes())
        self.api = FakeIntake(sealed(export=sha))
        self.api.uploaded.append(sha)
        self.api.asks = {"kind": "challenge", "statements": ["X.main"]}
        for step in self.api.record["attestation"]["steps"]:
            if step["kind"] == "kernel":
                step["outputs"] = {"registry_module_sha256": "a" * 64}
        self.initial = {**self.api.check(), "registry_module": None, "entries": []}
        self.module = {"module_sha256": "a" * 64, "lean_module": "QedGate.X", "entry_count": 1,
                       "namespace": "gate/run-1", "visibility": "private"}
        self.api.details = {"registry_module": self.module,
                            "entries": [{"entry_sha256": "b" * 64, "names": ["X.main"], "statement": True}]}
        self.request = lane_request(export, statements=["X.main"])
        self.backend = gate.ApiBackend(self.api, gate.ENVIRONMENT)

    def result(self):
        return self.backend.result(self.api, self.request, self.initial, 11, 12, "events")

    def test_read_the_same_ended_check_until_registration_without_retiming(self):
        with patch.object(self.api, "check", side_effect=[self.initial, self.api.check()]), \
                patch.object(gate.time, "sleep"):
            result = self.result()
        self.assertEqual(result["entries"], {"X.main": "b" * 64})
        self.assertEqual(result["timing"], {"counted_ms": 11, "sealed_ms": 12, "counted_seen_by": "events"})
        self.assertEqual([p for m, p, *_ in self.api.calls], [
            "/api/v1/checks/check-1/verification", "/api/v1/checks/check-1", "/api/v1/checks/check-1"])

    def test_registration_never_appears(self):
        self.api.details = {}
        with patch.object(gate.time, "sleep"), self.assertRaisesRegex(TimeoutError, "registry module"):
            self.result()
        self.assertLess(len(self.api.calls), 12)

    def test_a_different_check_or_registration_cannot_supply_the_missing_module(self):
        for change in ({"state": "started"}, {"verification_id": "v2"}, {"run_id": "run-2"},
                       {"source_sha256": "e" * 64}, {"namespace": "gate/other"},
                       {"registry_module": {**self.module, "module_sha256": "e" * 64}}):
            with self.subTest(change=change), patch.dict(self.api.details, change), self.assertRaises(ValueError):
                self.result()
