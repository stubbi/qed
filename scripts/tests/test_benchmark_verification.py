"""Check that benchmark comparisons bind independent source and evidence."""
import copy
import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location(
    "benchmark", pathlib.Path(__file__).resolve().parents[1] / "benchmark-verification-batch.py"
)
benchmark = importlib.util.module_from_spec(spec)
spec.loader.exec_module(benchmark)


class VerificationBenchmarkTests(unittest.TestCase):
    def fixture(self):
        item = {"key": "0", "environment": "test", "origin": {
            "repository": "owner/repo", "number": 1, "head": "a" * 40, "path": "Proof.lean"
        }, "input": {"kind": "pair",
            "challenge": [{"module": "Challenge", "path": "Challenge.lean", "text": "theorem x : True := sorry"}],
            "solution": {"path": "Proof.lean", "text": "theorem y : True := True.intro"},
            "comparison": {"kind": "statement", "module": "Challenge", "target": "x", "result": "y", "polarity": "proof"}}}
        row = {"key": "0", "run_id": 1, "attempt": 1, "job_id": 1, "verdict": "pass",
               **item["origin"], "equivalence": "exact", "created_at": "2026-12-07T00:00:00Z",
               "started_at": "2026-12-07T00:01:00Z", "finished_at": "2026-12-07T00:02:00Z",
               "input_manifest": {"files": benchmark.pair_files(item["input"]),
                   "comparison": copy.deepcopy(item["input"]["comparison"]), "environment": {
                       "id": "test", "toolchain": "leanprover/lean4:v4.36.0", "lean_githash": "b" * 40, "packages": {"mathlib": "c" * 40}
                   }, "checker": {"checkout": "d" * 40, **{k: "a" * 64 for k in ("workflow_sha256", "checker_sha256", "dependency_manifest_sha256", "policy_sha256")}}}}
        baseline = [row] + [{"key": str(i), "run_id": i+1, "attempt": 1, "job_id": i+1,
                           "equivalence": "incompatible", "incompatible_reason": "fixture excluded"} for i in range(1, 100)]
        return baseline, {"items": [item]}

    def test_exact_and_incompatible_subset(self):
        baseline, batch = self.fixture()
        self.assertEqual(set(benchmark.validate(baseline, batch)), {"0"})
        baseline[1].pop("incompatible_reason")
        with self.assertRaises(ValueError):
            benchmark.validate(baseline, batch)

    def test_different_bytes_and_comparison_refused(self):
        baseline, batch = self.fixture()
        batch["items"][0]["input"]["solution"]["text"] += " "
        with self.assertRaises(ValueError):
            benchmark.validate(baseline, batch)
        baseline, batch = self.fixture()
        batch["items"][0]["input"]["comparison"]["result"] = "other"
        with self.assertRaises(ValueError):
            benchmark.validate(baseline, batch)

    def test_evidence_requires_exact_target_environment_and_bytes(self):
        baseline, batch = self.fixture()
        row = baseline[0]
        manifest = row["input_manifest"]
        item = {"environment": "test", "verification_id": "run", "verdict": "pass", "polarity": "proof"}
        evidence = {"verification_id": "run", "attestation_sha256": "e" * 64, "attestation": {
            "attestation_sha256": "e" * 64, "environment": copy.deepcopy(manifest["environment"]),
            "subject": {"kind": "pair", "inputs": copy.deepcopy(manifest["files"]), "target": "x",
                        "target_module": "Challenge", "candidates": ["y"]},
            "claim": {"result": "pass", "polarity": "proof", "theorem": "y", "target": "x"}}}
        self.assertEqual(benchmark.validate_evidence(row, item, evidence)["verification_id"], "run")
        early_fault = copy.deepcopy(evidence)
        early_fault["attestation"]["environment"]["lean_githash"] = ""
        early_fault["attestation"]["claim"].update(result="fault", polarity=None, theorem=None)
        failed_item = dict(item, verdict="fault", polarity=None)
        self.assertFalse(benchmark.validate_evidence(row, failed_item, early_fault)["environment_qualified"])
        with self.assertRaises(RuntimeError):
            benchmark.validate_evidence(row, item, dict(evidence, attestation={
                **evidence["attestation"], "environment": early_fault["attestation"]["environment"]
            }))
        for group, key, value in [("subject", "target", "z"), ("claim", "theorem", "z"),
                                  ("environment", "packages", {}), ("subject", "inputs", [])]:
            altered = copy.deepcopy(evidence)
            altered["attestation"][group][key] = value
            with self.assertRaises(RuntimeError):
                benchmark.validate_evidence(row, item, altered)

    def test_fault_attempt_is_recorded_but_not_used_for_matched_latency(self):
        baseline, _ = self.fixture()
        row = baseline[0]
        item = {"id": "item", "key": "0", "verdict": "fault", "accepted_at": row["created_at"],
                "started_at": row["started_at"], "finished_at": row["finished_at"]}
        rows, summary = benchmark.compare({"0": row}, {"items": [item]}, {
            "item": {"environment_qualified": False}
        })
        self.assertFalse(rows[0]["comparable"])
        self.assertEqual(summary["all_attempts"]["qed_total_seconds"]["count"], 1)
        self.assertEqual(summary["matched_mathematical_verdicts"]["qed_total_seconds"]["count"], 0)

    def test_client_observation_measures_first_terminal_response(self):
        observed = {}
        pending = {"items": [{"id": "item", "state": "running"}]}
        finished = {"items": [{"id": "item", "state": "finished"}]}
        benchmark.observe_finished(pending, observed, 2.0)
        self.assertEqual(observed, {})
        benchmark.observe_finished(finished, observed, 3.2)
        benchmark.observe_finished(finished, observed, 4.3)
        self.assertEqual(observed, {"item": 3.2})

    def test_partition_retains_order_and_request_bounds(self):
        _, batch = self.fixture()
        batch.update(schema="qed.verification-batch/v1", request_id="12345678-1234-1234-1234-123456789012")
        batch["items"] *= 3
        parts = benchmark.partition_batch(batch, max_items=2)
        self.assertEqual([len(p["items"]) for p in parts], [2, 1])
        self.assertEqual(len({p["request_id"] for p in parts}), 2)
        self.assertEqual([i for p in parts for i in p["items"]], batch["items"])
        self.assertEqual(parts, benchmark.partition_batch(batch, max_items=2))
        one = benchmark.partition_batch(batch, max_items=100)
        self.assertEqual(one, [batch])
        with self.assertRaises(ValueError):
            benchmark.partition_batch(batch, max_source=1)
        with self.assertRaises(ValueError):
            benchmark.partition_batch(batch, max_body=1)


if __name__ == "__main__":
    unittest.main()
