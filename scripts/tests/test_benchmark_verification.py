"""Check that benchmark comparisons bind independent source and evidence."""
import copy
import importlib.util
import pathlib
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "benchmark", pathlib.Path(__file__).resolve().parents[1] / "benchmark-verification-batch.py"
)
benchmark = importlib.util.module_from_spec(spec)
spec.loader.exec_module(benchmark)


class VerificationBenchmarkTests(unittest.TestCase):
    def seal(self, evidence):
        digest = benchmark.attestation_digest(evidence["attestation"])
        evidence["attestation"]["attestation_sha256"] = digest
        evidence["attestation_sha256"] = digest
        return evidence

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
               "workflow_updated_at": "2026-12-07T00:02:04Z",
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
        step = {"idx": 0, "name": "kernel:lean", "kind": "kernel", "sandbox": "job:gvisor-qed", "verdict": "ok", "counts": True,
                "started_at": row["started_at"], "finished_at": row["finished_at"],
                "wall_ms": 59000, "cpu_ms": 100, "peak_memory_bytes": 0}
        evidence = self.seal({"verification_id": "run", "attestation_sha256": "e" * 64, "attestation": {
            "attestation_sha256": "e" * 64, "environment": copy.deepcopy(manifest["environment"]),
            "subject": {"kind": "pair", "inputs": copy.deepcopy(manifest["files"]), "target": "x",
                        "target_module": "Challenge", "candidates": ["y"]},
            "claim": {"result": "pass", "polarity": "proof", "theorem": "y", "target": "x"}, "steps": [step]}})
        result = benchmark.validate_evidence(row, item, evidence)
        self.assertEqual(result["verification_id"], "run")
        self.assertTrue(result["digest_verified"])
        self.assertEqual(result["step_timings"][0]["step_elapsed_seconds"], 60)
        self.assertEqual(result["step_timings"][0]["sandbox_reported_ms"], 59000)
        self.assertEqual(result["step_timings"][0]["sandbox"], "job:gvisor-qed")
        tampered = copy.deepcopy(evidence)
        tampered["attestation"]["steps"][0]["wall_ms"] = 0
        with self.assertRaises(RuntimeError):
            benchmark.validate_evidence(row, item, tampered)
        early_fault = copy.deepcopy(evidence)
        early_fault["attestation"]["environment"]["lean_githash"] = ""
        early_fault["attestation"]["claim"].update(result="fault", polarity=None, theorem=None)
        self.seal(early_fault)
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
                benchmark.validate_evidence(row, item, self.seal(altered))

    def test_canonical_json_matches_qed_rules(self):
        self.assertEqual(benchmark.canonical_json({"\uE000": 2, "\U0001F600": 1}), '{"😀":1,"\uE000":2}')
        self.assertEqual(benchmark.canonical_json({'x': [True, None, 2**64 - 1, '\n\u0001é∀']}),
                         '{"x":[true,null,18446744073709551615,"\\n\\u0001é∀"]}')
        for value in (1.0, 2**64, -2**63 - 1):
            with self.assertRaises(ValueError):
                benchmark.canonical_json({"x": value})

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
        self.assertEqual(rows[0]["github_workflow_seconds"], 124)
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

    def test_two_part_burst_retries_evidence_and_preserves_item_addresses(self):
        baseline, batch = self.fixture()
        row0 = baseline[0]
        row1 = copy.deepcopy(row0)
        row1["key"] = "1"
        row1["run_id"] = 2
        item0 = batch["items"][0]
        item1 = dict(item0, key="1")
        parts = [{"items": [item0]}, {"items": [item1]}]
        manifests = {"0": row0, "1": row1}
        calls = []
        evidence_retries = {}

        def fake(_opener, _origin, _token, path, body=None, timeout=60):
            calls.append(path)
            self.assertGreater(timeout, 0)
            if path == "verification-batches":
                key = body["items"][0]["key"]
                row = manifests[key]
                return 202, {"id": "batch-" + key, "items": [{
                    "key": key, "id": "item-" + key, "state": "finished", "verdict": "pass",
                    "verification_id": "run-" + key, "environment": "test", "polarity": "proof",
                    "accepted_at": row["created_at"], "started_at": row["started_at"],
                    "finished_at": row["finished_at"],
                }]}
            key = path.split("/")[1].removeprefix("batch-")
            self.assertEqual(path, f"verification-batches/batch-{key}/items/item-{key}/verification")
            evidence_retries[key] = evidence_retries.get(key, 0) + 1
            if key == "1" and evidence_retries[key] == 1:
                return 429, {"retry_after": 0.0001}
            row = manifests[key]
            manifest = row["input_manifest"]
            env = dict(manifest["environment"], images={"verify": "v", "environment": "e"})
            return 200, self.seal({"verification_id": "run-" + key, "attestation_sha256": "e" * 64,
                "attestation": {"attestation_sha256": "e" * 64, "environment": env,
                    "subject": {"kind": "pair", "inputs": manifest["files"], "target": "x",
                                "target_module": "Challenge", "candidates": ["y"]},
                    "claim": {"result": "pass", "target": "x", "polarity": "proof", "theorem": "y"}, "steps": []}})

        with tempfile.TemporaryDirectory() as td:
            out = pathlib.Path(td) / "result.json"
            result = benchmark.run_benchmark(None, "https://example.test", "token", [row0, row1],
                                             manifests, parts, 0.001, 10, out, fake)
        self.assertEqual(result["batch_ids"], ["batch-0", "batch-1"])
        self.assertEqual(result["comparable_count"], 2)
        self.assertEqual(evidence_retries, {"0": 1, "1": 2})
        for r in result["rows"]:
            self.assertEqual(r["batch_id"], "batch-" + r["key"])
            self.assertEqual(r["evidence"]["item_id"], r["item_id"])
            self.assertEqual(r["evidence"]["images"]["environment"], "e")
            self.assertGreaterEqual(r["qed_client_total_seconds"], 0)

    def test_submission_or_evidence_failure_retains_partial_state(self):
        baseline, batch = self.fixture()
        row = baseline[0]
        status = {"id": "batch", "items": [{"key": "0", "id": "item", "state": "finished",
                  "verdict": "pass", "verification_id": "v"}]}
        for failure_phase, parts in [("submission", [batch, batch]), ("evidence", [batch])]:
            calls = 0

            def fake(_opener, _origin, _token, _path, _body=None, timeout=60):
                nonlocal calls
                calls += 1
                if calls == 1:
                    return 202, status
                raise RuntimeError("fixture transport error")

            with tempfile.TemporaryDirectory() as td:
                out = pathlib.Path(td) / "result.json"
                with self.assertRaises(RuntimeError):
                    benchmark.run_benchmark(None, "https://example.test", "token", [row], {"0": row},
                                             parts, 0.001, 10, out, fake)
                saved = benchmark.json.loads((out.with_name("result.json.incomplete.json")).read_text())
                self.assertEqual(saved["phase"], failure_phase)
                self.assertEqual(saved["submissions"][0]["id"], "batch")
                self.assertTrue(saved["incomplete"])
                self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
