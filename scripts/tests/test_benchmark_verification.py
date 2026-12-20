"""Check that benchmark comparisons bind independent source and evidence."""
import base64
import copy
import hashlib
import importlib.util
import io
import pathlib
import tempfile
import unittest
from unittest import mock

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
        item = {"id": "candidate", "environment": "test", "verification_id": "run", "verdict": "pass", "polarity": "proof",
                "requested_polarity": "proof", "matches_requested_claim": True}
        step = {"idx": 0, "name": "kernel:lean", "kind": "kernel", "sandbox": "job:gvisor-qed", "verdict": "ok", "counts": True,
                "started_at": row["started_at"], "finished_at": row["finished_at"],
                "wall_ms": 59000, "cpu_ms": 100, "peak_memory_bytes": 0}
        evidence = self.seal({"verification_id": "run", "attestation_sha256": "e" * 64, "attestation": {
            "attestation_sha256": "e" * 64, "environment": copy.deepcopy(manifest["environment"]),
            "subject": {"kind": "pair", "source": "verification-requests", "external_id": "candidate",
                        "inputs": copy.deepcopy(manifest["files"]), "target": "x",
                        "target_module": "Challenge", "candidates": ["y"]},
            "claim": {"result": "pass", "polarity": "proof", "theorem": "y", "target": "x"}, "steps": [step]}})
        result = benchmark.validate_evidence(row, item, evidence)
        self.assertEqual(result["verification_id"], "run")
        self.assertTrue(result["digest_verified"])
        self.assertEqual(result["step_timings"][0]["step_elapsed_seconds"], 60)
        self.assertEqual(result["step_timings"][0]["sandbox_reported_ms"], 59000)
        self.assertEqual(result["step_timings"][0]["sandbox"], "job:gvisor-qed")
        with self.assertRaises(RuntimeError):
            benchmark.validate_evidence(row, dict(item, requested_polarity=None), evidence)
        disproof = copy.deepcopy(evidence)
        disproof["attestation"]["claim"]["polarity"] = "disproof"
        self.seal(disproof)
        with self.assertRaises(RuntimeError):
            benchmark.validate_evidence(row, dict(item, polarity="disproof"), disproof)
        benchmark.validate_evidence(row, dict(item, polarity="disproof", matches_requested_claim=False), disproof)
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
                                  ("subject", "source", "other"), ("subject", "external_id", "other"),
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
                    "requested_polarity": "proof", "matches_requested_claim": True,
                    "accepted_at": row["created_at"], "started_at": row["started_at"],
                    "finished_at": row["finished_at"],
                }]}
            key = path.split("/")[1].removeprefix("batch-")
            self.assertEqual(path, f"verification-batches/batch-{key}/items/item-{key}/verification?verification_id=run-{key}")
            evidence_retries[key] = evidence_retries.get(key, 0) + 1
            if key == "1" and evidence_retries[key] == 1:
                return 429, {"retry_after": 0.0001}
            row = manifests[key]
            manifest = row["input_manifest"]
            env = dict(manifest["environment"], images={"verify": "v", "environment": "e"})
            return 200, self.seal({"verification_id": "run-" + key, "attestation_sha256": "e" * 64,
                "attestation": {"attestation_sha256": "e" * 64, "environment": env,
                    "subject": {"kind": "pair", "source": "verification-requests", "external_id": "item-" + key,
                                "inputs": manifest["files"], "target": "x",
                                "target_module": "Challenge", "candidates": ["y"]},
                    "claim": {"result": "pass", "target": "x", "polarity": "proof", "theorem": "y"}, "steps": []}})

        with tempfile.TemporaryDirectory() as td:
            out = pathlib.Path(td) / "result.json"
            result = benchmark.run_benchmark(None, "https://example.test", "token", [row0, row1],
                                             manifests, parts, 0.001, 10, out, fake)
        self.assertEqual(result["batch_ids"], ["batch-0", "batch-1"])
        summary = benchmark.console_summary(result)
        self.assertEqual(summary["comparable_count"], 2)
        self.assertEqual(summary["summary"], result["summary"])
        for private in ["server", "batch_ids", "submissions", "rows", "incompatible"]:
            self.assertNotIn(private, summary)
        self.assertEqual(result["comparable_count"], 2)
        self.assertEqual(evidence_retries, {"0": 1, "1": 2})
        for r in result["rows"]:
            self.assertEqual(r["batch_id"], "batch-" + r["key"])
            self.assertEqual(r["evidence"]["item_id"], r["item_id"])
            self.assertEqual(r["evidence"]["images"]["environment"], "e")
            self.assertGreaterEqual(r["qed_client_total_seconds"], 0)

    @staticmethod
    def account():
        return {"batch_access": True, "limits": {
            "batch_items_in_flight": {"limit": 3, "used": 2},
            "batch_items_per_hour": {"limit": 12, "used": 10},
            "batch_bytes_per_hour": {"limit": 5000, "used": 25},
        }}

    def test_limit_plan_covers_all_submissions_and_charges_each_envelope(self):
        batch, _ = benchmark.smoke_batch()
        account = self.account()
        parts, capacity = benchmark.batch_plan(batch, account)
        self.assertEqual(capacity, 1)
        self.assertEqual([len(part["items"]) for part in parts], [1, 1])
        self.assertNotEqual(parts[0]["request_id"], parts[1]["request_id"])
        self.assertEqual(benchmark.batch_plan(batch, account)[0], parts)
        with self.assertRaises(ValueError):
            benchmark.batch_plan(batch, dict(account, batch_access=False))
        for name, changes in [
            ("batch_items_per_hour", {"used": 11}), ("batch_items_per_hour", {"used": None}),
            ("batch_items_in_flight", {"used": 3}), ("batch_items_in_flight", {"used": -1}),
            ("batch_items_in_flight", {"limit": True, "used": 0}),
            ("batch_bytes_per_hour", {"limit": 25 + len(benchmark.encoded(batch))}),
        ]:
            broken = self.account()
            broken["limits"][name].update(changes)
            with self.subTest(name=name, changes=changes), self.assertRaisesRegex(ValueError, name):
                benchmark.batch_plan(batch, broken)

    def smoke_result(self, key, checks):
        manifest = checks[key]["input_manifest"]
        good = key == "good"
        item = {"id": "item-" + key, "key": key, "state": "finished", "environment": benchmark.SMOKE_ENV,
                "verification_id": "v-" + key, "verdict": "pass" if good else "fail",
                "polarity": "proof" if good else None, "matches_requested_claim": True if good else None,
                "requested_polarity": "proof"}
        step = {"kind": "analyze", "idx": 0, "name": "analyze", "counts": True,
                "verdict": "ok" if good else "rejected", "reason": "" if good else "statement mismatch: x",
                "sandbox": "job:gvisor-qed", "started_at": "2026-12-19T12:00:00Z",
                "finished_at": "2026-12-19T12:00:01Z", "wall_ms": 1000, "cpu_ms": 10, "peak_memory_bytes": 64}
        kernels = ["kernel:lean-4.33.1", "kernel:lean4lean-4.33.1"]
        steps = [step] + [dict(step, name=name, idx=i, kind="kernel", reason="", verdict="ok")
                          for i, name in enumerate(kernels, 1)]
        image = benchmark.SMOKE_IMAGE
        att = {"subject": {"kind": "pair", "source": "verification-requests", "external_id": item["id"],
                           "target": "QED.Statement.main", "target_module": "QedStatement",
                           "candidates": ["QED.solution"], "inputs": manifest["files"]},
               "environment": dict(copy.deepcopy(manifest["environment"]), images={"environment": image},
                                   library={"image": image, "basis": "given"}, verifier_sha256="b" * 64),
               "claim": {"result": item["verdict"], "polarity": item["polarity"], "target": "QED.Statement.main",
                         "conditional": False, "axioms": [], "theorem": "QED.solution" if good else None,
                         "kernels": dict.fromkeys(kernels, "ok")}, "steps": steps}
        return item, self.seal({"verification_id": item["verification_id"], "attestation": att,
                                "log_seq": 8 if good else 7, "entry_sha256": ("c" if good else "d") * 64,
                                "prev": ("d" if good else "e") * 64})

    def test_smoke_submits_only_two_private_pairs_within_the_remaining_capacity(self):
        _, checks = benchmark.smoke_batch()
        pins = checks["good"]["input_manifest"]["environment"]["packages"]
        self.assertEqual(len(pins), 10)
        self.assertEqual(pins["mathlib"], "0df444a360eaa60ab8c11dca51a86af692955474")
        calls = []

        def fake(_opener, _origin, _token, path, body=None, timeout=60):
            calls.append(path)
            if path == "account/limits":
                self.assertIsNone(body)
                return 200, self.account()
            if path == "verification-batches":
                entry, = body["items"]
                key = entry["key"]
                self.assertEqual(entry["environment"], benchmark.SMOKE_ENV)
                self.assertEqual(benchmark.pair_files(entry["input"]), checks[key]["input_manifest"]["files"])
                return 202, {"id": key, "items": [{"key": key, "id": "item-" + key, "state": "queued"}]}
            self.assertIsNone(body)
            key = path.split("/")[1]
            item, evidence = self.smoke_result(key, checks)
            if path == f"verification-batches/{key}":
                return 200, {"id": key, "items": [item]}
            self.assertEqual(path, f"verification-batches/{key}/items/item-{key}/verification?verification_id=v-{key}")
            return 200, evidence

        # Entries must be matched by sequence, independently of submission order.
        targets = []
        for name in ("wrong_statement", "good"):
            _, value = self.smoke_result(name, checks)
            targets.append({"seq": value["log_seq"], "attestation_sha256": value["attestation_sha256"],
                            "prev": value["prev"], "entry_sha256": value["entry_sha256"]})
        public_calls = []
        head = {"seq": 8, "head": "c" * 64, "key_id": "id", "signature": "sig"}
        pages = [dict(head, seq=7), head, head, {"entries": targets}]

        def public(opener, request, timeout):
            self.assertLessEqual(timeout, 15)
            self.assertTrue(any(isinstance(h, benchmark.NoRedirect) for h in opener.handlers))
            self.assertEqual(request.header_items(), [("Accept", "application/json")])
            public_calls.append(request.full_url)
            data = dict(pages.pop(0), next="https://other.invalid", public_key="not a trust root")
            stream = io.BytesIO(benchmark.encoded(data))
            stream.status = 200
            return stream

        with tempfile.TemporaryDirectory() as td:
            out = pathlib.Path(td) / "smoke.json"
            token = pathlib.Path(td) / "token"
            token.write_text("qedv_" + "1" * 64)
            key = pathlib.Path(td) / "trusted"
            key.write_bytes(base64.b64encode(b"k" * 32))
            expected = hashlib.sha256(b"k" * 32).hexdigest()
            argv = ["benchmark", "--server", "https://example.test", "--smoke", "--out", str(out),
                    "--token-file", str(token)]
            with mock.patch("sys.argv", argv), mock.patch.object(benchmark, "request", fake), \
                    mock.patch.dict(benchmark.os.environ, {"QED_GATE_LOG_PUBLIC_KEY_FILE": str(key)}), \
                    mock.patch.object(benchmark.log_proof, "VERIFIER", pathlib.Path(benchmark.sys.executable)), \
                    mock.patch("urllib.request.OpenerDirector.open", public), \
                    mock.patch("subprocess.run", return_value=mock.Mock(returncode=0, stdout=expected.encode())) as run, \
                    mock.patch.object(benchmark.time, "sleep") as sleep, \
                    mock.patch("sys.stdout", new_callable=io.StringIO) as log:
                benchmark.main()
            self.assertIn(mock.call(30), sleep.call_args_list)
            self.assertEqual(public_calls, ["https://example.test/api/v1/log/head"] * 3 +
                             ["https://example.test/api/v1/log/entries?after=6&limit=2"])
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0], [str(pathlib.Path(benchmark.sys.executable)), str(key)])
            self.assertEqual(run.call_args.kwargs["env"], {})
            self.assertEqual(run.call_args.kwargs["timeout"], 30)
            self.assertEqual(benchmark.json.loads(run.call_args.kwargs["input"]),
                             {"targets": targets, "head": head, "entries": targets})
            result = benchmark.json.loads(out.read_text())
            console = log.getvalue()
            for private in ["item-good", "item-wrong_statement", "v-good", "v-wrong_statement",
                            "Accepted batch good", "Accepted batch wrong_statement", benchmark.SMOKE_IMAGE,
                            result["results"]["good"]["evidence"]["attestation_sha256"]]:
                self.assertNotIn(private, console)
            summary = benchmark.json.loads(console[console.index("{"):])
            self.assertEqual(summary, {"elapsed_seconds": result["elapsed_seconds"],
                                       "all_evidence_observed_seconds": result["all_evidence_observed_seconds"],
                                       "log_entries_verified": 2,
                                       "verdicts": {"good": "pass", "wrong_statement": "fail"}})
            proof = result["results"]["good"]["evidence"]
            self.assertEqual(benchmark.attestation_digest(proof["attestation"]), proof["attestation_sha256"])
            self.assertEqual(result["mode"], "private_smoke")
            self.assertEqual(result["log_inclusion"], {"proof": {"head": head, "entries": targets},
                                                       "trusted_key_sha256": expected})
            self.assertEqual(proof["log_entry"], targets[-1])
            self.assertNotIn("summary", result)
            self.assertEqual(result["results"]["good"]["verdict"], "pass")
            self.assertEqual(result["results"]["wrong_statement"]["verdict"], "fail")
            self.assertNotIn(token.read_text(), out.read_text())
            self.assertEqual(out.stat().st_mode & 0o077, 0)
        self.assertEqual(calls[:5], ["account/limits", "verification-batches", "verification-batches/good",
                                     "verification-batches", "verification-batches/wrong_statement"])
        self.assertEqual(len(calls), 7)

    def test_smoke_requires_an_independent_key_before_sending_credentials(self):
        for bad in ["../log/head", "..", "//other.invalid", "a?b", "foo%2Fbar", "", None]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                benchmark.path_id(bad)
        with tempfile.TemporaryDirectory() as td:
            out = pathlib.Path(td) / "new"
            key = pathlib.Path(td) / "key"
            key.write_text("a2V5")
            argv = ["benchmark", "--smoke", "--token-file", str(out), "--out", str(out)]
            for pin in ["", str(key)]:
                with mock.patch("sys.argv", argv), mock.patch.object(benchmark, "request") as private, \
                        mock.patch.dict(benchmark.os.environ, {"QED_GATE_LOG_PUBLIC_KEY_FILE": pin}), \
                        self.assertRaises(ValueError):
                    benchmark.main()
                private.assert_not_called()

    def test_private_api_replies_are_bounded_before_parsing(self):
        opener = mock.Mock()
        response = io.BytesIO(b"{}" + b" " * (16 << 20))
        response.status = 200
        opener.open.return_value = response
        with self.assertRaisesRegex(ValueError, "size bound"):
            benchmark.request(opener, "https://example.test", "token", "account/limits")

    def test_smoke_never_accepts_a_missing_link_late_head_or_failed_verifier(self):
        batch, checks = benchmark.smoke_batch()
        items, records = zip(*(self.smoke_result(name, checks) for name in checks))
        for field, malformed in [("log_seq", True), ("log_seq", 0), ("prev", None),
                                 ("entry_sha256", "abc")]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                benchmark.smoke_target(dict(records[0], **{field: malformed}))

        evidence = {i: {"log_entry": benchmark.smoke_target(v)} for i, v in enumerate(records)}
        host, trust = "https://example.test", ("pin", "1" * 64)
        with mock.patch.object(benchmark.log_proof, "public_get", side_effect=[{"seq": 7}, {"seq": 7}]), \
                mock.patch.object(benchmark.time, "monotonic", side_effect=[9, 10]), \
                mock.patch.object(benchmark.time, "sleep") as sleep, self.assertRaises(TimeoutError):
            benchmark.smoke_inclusion(host, evidence, trust, 10)
        sleep.assert_called_once_with(1)
        with self.assertRaises(ValueError):
            benchmark.smoke_inclusion(host, {0: evidence[0], 1: evidence[0]}, trust, 10)

        def fake(_opener, _origin, _token, path, body=None, timeout=60):
            if body is not None:
                return 202, {"id": "batch", "items": items}
            return 200, records[1 if "wrong_statement" in path else 0]

        for code in (0, 1):
            with tempfile.TemporaryDirectory() as td:
                out = pathlib.Path(td) / "smoke.json"
                with mock.patch.object(benchmark.log_proof, "public_get", return_value={"seq": 8}), \
                        mock.patch.object(benchmark.log_proof, "fetch", return_value={"entries": [], "head": {}}), \
                        mock.patch("subprocess.run", return_value=mock.Mock(returncode=code, stdout=(b"1" if code else b"2") * 64)) as run, \
                        self.assertRaises(ValueError):
                    benchmark.run_benchmark(None, host, "token", None, checks, [batch], 1, 10,
                                            out, fake, trust=trust)
                self.assertGreater(run.call_args.kwargs["timeout"], 0)
                self.assertLessEqual(run.call_args.kwargs["timeout"], 10)
                self.assertFalse(out.exists())
                partial = out.with_name("smoke.json.incomplete.json")
                saved = benchmark.json.loads(partial.read_text())
                self.assertEqual(saved["phase"], "signed_log")
                self.assertEqual(len(saved["evidence"]), 2)
                self.assertEqual(partial.stat().st_mode & 0o077, 0)

    def test_smoke_refuses_changed_pins_unrelated_failures_and_unearned_passes(self):
        _, checks = benchmark.smoke_batch()
        for key, path, value in [
            ("good", ["environment", "packages", "Qq"], "d" * 40),
            ("good", ["environment", "lean_githash"], "d" * 40),
            ("good", ["environment", "library", "basis"], "replayed"),
            ("good", ["subject", "external_id"], "other"),
            ("good", ["claim", "axioms"], ["sorryAx"]),
            ("good", ["steps", 1, "counts"], False),
            ("good", ["steps", 2, "verdict"], "not_applicable"),
            ("wrong_statement", ["steps", 0, "verdict"], "fault"),
            ("wrong_statement", ["steps", 0, "reason"], "source did not compile"),
        ]:
            item, value_record = self.smoke_result(key, checks)
            changed = value_record["attestation"]
            for field in path[:-1]:
                changed = changed[field]
            changed[path[-1]] = value
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                benchmark.validate_evidence(checks[key], item, self.seal(value_record))
                benchmark.validate_smoke(item, value_record["attestation"])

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
                partial = out.with_name("result.json.incomplete.json")
                saved = benchmark.json.loads(partial.read_text())
                self.assertEqual(partial.stat().st_mode & 0o077, 0)
                self.assertEqual(saved["phase"], failure_phase)
                self.assertEqual(saved["submissions"][0]["id"], "batch")
                self.assertTrue(saved["incomplete"])
                self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
