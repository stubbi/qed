"""Offline tests for the bounded measurement runner. No production calls."""
import base64
import hashlib
import json
from pathlib import Path
import tempfile
import subprocess
import shutil
import unittest
from uuid import UUID, uuid5
from unittest.mock import patch, MagicMock

import prepare
import measure

PLAN = UUID("312ecf0a-a284-4ec6-a528-4b1b33f5a6bc")
PINS = {k: f"ghcr.io/stubbi/qed-{k}:main-fixture@sha256:" + v * 64
        for k, v in (("web", "a"), ("worker", "b"), ("verify", "c"))}
TIME = "2026-12-09T01:00:00Z"


class Fake:
    def __init__(self, failure=None):
        self.batches = {}
        self.entries = []
        self.evidence = {}
        self.calls = []
        self.failure = failure

    def call(self, method, path, expected, token=None, body=None):
        self.calls.append((method, path, expected))
        if path == "version":
            return {"images": PINS}
        if path == "status":
            return {"database": "ok", "queue": {"jobs": [], "oldest_queued": None}}
        if path == "log/head":
            if self.failure == "delayed-signer" and len(self.entries) < 24:
                return {"seq": 0, "head": "0" * 64}
            if self.failure == "head-conflict" and self.entries:
                return {"seq": 0, "head": "f" * 64}
            return {"seq": len(self.entries), "head": self.entries[-1]["entry_sha256"] if self.entries else "0" * 64}
        if path.startswith("log/entries?"):
            after = int(path.split("after=")[1].split("&")[0])
            return {"entries": self.entries[after:]}
        if method == "POST":
            request = json.loads(body)
            rid = request["request_id"]
            if rid not in self.batches:
                if self.failure == "submit":
                    raise measure.MeasurementError("HTTP refusal")
                self.assert_status(expected, 202)
                batch = {"id": rid, "items": []}
                for item in request["items"]:
                    key = item["key"]
                    iid = str(uuid5(UUID(rid), key))
                    vid = str(uuid5(UUID(iid), "verification"))
                    verdict = "fail" if key == "type-error" else "pass"
                    if self.failure == "fault":
                        verdict = "fault"
                    record = {"key": key, "id": iid, "environment": prepare.ENVIRONMENT,
                              "accepted_at": TIME, "started_at": TIME, "latest_started_at": TIME,
                              "finished_at": TIME, "attempts": 1, "state": "finished",
                              "verdict": verdict, "verification_id": vid, "waiting_for_room_since": None,
                              "reason": "the project does not build" if key == "type-error" else ""}
                    if self.failure == "waiting":
                        record["waiting_for_room_since"] = TIME
                    if self.failure == "poll-timeout":
                        record["state"] = "running"
                        record["verdict"] = None
                        record["verification_id"] = None
                    batch["items"].append(record)
                self.batches[rid] = (batch, request, token)
            else:
                self.assert_status(expected, 200)
                if self.failure == "idempotency":
                    raise measure.MeasurementError("idempotency mismatch")
                assert token == self.batches[rid][2]
            result = self.batches[rid][0]
            if self.failure == "cross-credential":
                return dict(result, credential="fixture-2")
            return result
        path, _, query = path.partition("?")
        parts = path.split("/")
        batch, request, owner = self.batches[parts[1]]
        assert owner == token
        if len(parts) == 2:
            if self.failure == "resume-status-changed":
                return dict(batch, items=[dict(batch["items"][0], reason="changed terminal evidence")] + batch["items"][1:])
            return batch
        record = next(r for r in batch["items"] if r["id"] == parts[3])
        if record["verification_id"] in self.evidence:
            saved = self.evidence[record["verification_id"]]
            if self.failure == "resume-evidence-changed":
                return dict(saved, attestation_sha256="f" * 64)
            return saved
        item = next(i for i in request["items"] if i["key"] == record["key"])
        rev = item["input"]["revision"]
        raw = rev["source"]["lean"].encode()
        steps = [{"name": "build:project", "kind": "build", "counts": True, "verdict": "ok",
                  "sandbox": "job:gvisor-qed"}]
        if record["verdict"] == "pass":
            steps += [{"name": "export:project", "kind": "export", "counts": True, "verdict": "ok", "sandbox": "job:gvisor-qed"},
                      {"name": "analyze", "kind": "analyze", "counts": True, "verdict": "ok", "sandbox": "trusted"}]
            steps += [{"name": f"kernel:{name}", "kind": "kernel", "counts": True, "verdict": "ok", "sandbox": "job:gvisor-qed"} for name in measure.KERNELS]
        else:
            steps[0]["verdict"] = "rejected"
            steps[0]["reason"] = "the project does not build: error: build failed"
            steps += [{"name": "export:project", "kind": "export", "counts": True, "verdict": "skipped", "sandbox": "job:gvisor-qed"},
                      {"name": "analyze", "kind": "analyze", "counts": True, "verdict": "skipped", "sandbox": "job:gvisor-qed"}]
            steps += [{"name": f"kernel:{name}", "kind": "kernel", "counts": True, "verdict": "skipped", "sandbox": "job:gvisor-qed"} for name in measure.KERNELS]
        steps += [{"name": "prepare:source", "kind": "fetch", "counts": True, "verdict": "ok", "sandbox": "trusted"},
                  {"name": "seal", "kind": "seal", "counts": True, "verdict": "ok", "sandbox": "trusted"}]
        for step in steps:
            step["image"] = PINS["verify"]
            step["exit_code"] = 0 if step["verdict"] == "ok" else 1 if step["verdict"] == "rejected" else None
            step["signal"] = None
        att = {"schema": "qed.attestation/v3", "subject": {"kind": "source",
               "revision_sha256": rev["revision"], "toolchain": prepare.TOOLCHAIN,
               "lakefile_sha256": measure.SOURCE_LAKEFILE_SHA256, "manifest_sha256": measure.SOURCE_MANIFEST_SHA256, "input": {
               "role": "source", "module": "Proof", "path": "Proof.lean", "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}},
               "environment": {"id": prepare.ENVIRONMENT, "toolchain": prepare.TOOLCHAIN,
               "lean_githash": prepare.LEAN_COMMIT if record["verdict"] == "pass" else "", "packages": {}, "images": {"verify": PINS["verify"]},
               "kernel_profile": "v4.36-six"},
               "claim": {"result": record["verdict"], "conditional": False,
                         "reason": "" if record["verdict"] == "pass" else "build:project: " + steps[0]["reason"],
                         "kernels": {s["name"]: s["verdict"] for s in steps if s["kind"] == "kernel"}},
               "run": {"runner": "qed", "operated_by": "qed", "run_id": str(uuid5(UUID(record["verification_id"]), "run")), "started_at": TIME, "finished_at": TIME},
               "evidence": {"exports": ([{"role": "project", "sha256": "a" * 64, "bytes": 1024}]
                                        if record["verdict"] == "pass" else []),
                            "declarations": {"count": 1 if record["verdict"] == "pass" else 0, "sha256": "b" * 64}},
               "steps": steps}
        if self.failure == "no-pass-githash":
            att["environment"]["lean_githash"] = ""
        if self.failure == "wrong-reject-githash" and record["verdict"] == "fail":
            att["environment"]["lean_githash"] = "0" * 40
        if self.failure == "policy":
            att["environment"]["kernel_profile"] = "unexpected"
        att["attestation_sha256"] = measure.digest(att)
        if self.failure == "seal":
            att["claim"]["conditional"] = True
        vid = record["verification_id"]
        assert query == f"verification_id={vid}"
        entry = {"seq": len(self.entries) + 1, "prev": self.entries[-1]["entry_sha256"] if self.entries else "0" * 64,
                 "attestation_sha256": att["attestation_sha256"], "verification_id": None,
                 "result": "private", "fixture": False, "logged_at": TIME}
        entry["entry_sha256"] = measure.digest({k:entry[k] for k in ("seq", "prev", "attestation_sha256")})
        if self.failure == "public-leak":
            entry["verification_id"] = vid
            entry["result"] = record["verdict"]
        if self.failure == "chain":
            entry["prev"] = "f" * 64
        self.entries.append(entry)
        result = {"attestation": att, "attestation_sha256": att["attestation_sha256"], "verification_id": vid}
        self.evidence[vid] = result
        return result

    @staticmethod
    def assert_status(actual, expected):
        assert actual == expected


class MeasurementTests(unittest.TestCase):
    def test_exact_plan_required(self):
        with tempfile.TemporaryDirectory() as temp:
            root = prepare.write_plan(Path(temp) / "plan", PLAN)
            plan = measure.exact_plan(root)
            self.assertEqual(plan["total_jobs"], 24)
            f = root / "wave-1/client-01.batch.json"
            f.write_bytes(f.read_bytes().rstrip())
            with self.assertRaises(measure.MeasurementError):
                measure.exact_plan(root)

    def run_fake(self, failure=None):
        fake = Fake(failure)
        with tempfile.TemporaryDirectory() as temp:
            root = prepare.write_plan(Path(temp) / "plan", PLAN)
            out = Path(temp) / "results"
            tokens = {f"client-{i:02d}": f"fixture-{i}" for i in range(1, 5)}
            if failure:
                with self.assertRaises(measure.MeasurementError):
                    measure.run(root, out, tokens, PINS, fake, lambda h: None)
                self.assertTrue(out.exists())
                self.assertFalse((out / "complete.json").exists())
                for path in out.rglob("*.json"):
                    self.assertFalse(any(token.encode() in path.read_bytes() for token in tokens.values()))
            else:
                report = measure.run(root, out, tokens, PINS, fake, lambda h: None)
                self.assertEqual(report["total_items"], 24)
                self.assertEqual([w["clients"] for w in report["waves"]], [1, 2, 4])
                self.assertEqual([w["metrics"]["fresh_passes"] for w in report["waves"]], [6, 6, 6])
                self.assertTrue(all(w["metrics"]["duplicate_controls"] == 1 and w["metrics"]["ordinary_rejections"] == 1 for w in report["waves"]))
                self.assertTrue((out / "complete.json").is_file())
                self.assertEqual(len(fake.entries), 24)
        return fake

    def test_all_waves_only_exact_requests_and_independent_receipts(self):
        fake = self.run_fake()
        posts = [c for c in fake.calls if c[0] == "POST"]
        self.assertEqual(sum(c[2] == 202 for c in posts), 7)
        self.assertEqual(sum(c[2] == 200 for c in posts), 7)
        self.assertEqual(len(fake.batches), 7)

    def test_stop_on_first_wave_fault_refusal_policy_seal_or_chain(self):
        for failure in ["submit", "fault", "waiting", "idempotency", "policy", "seal", "chain", "public-leak", "no-pass-githash", "wrong-reject-githash", "head-conflict", "cross-credential"]:
            with self.subTest(failure=failure):
                fake = self.run_fake(failure)
                self.assertLessEqual(sum(c[0] == "POST" for c in fake.calls), 2)
                self.assertLessEqual(len(fake.batches), 1)

    def test_all_waves_complete_before_single_final_signed_head_wait(self):
        fake = Fake("delayed-signer")
        with tempfile.TemporaryDirectory() as temp, patch.object(measure.time, "sleep", side_effect=AssertionError("waited before final head")):
            root = prepare.write_plan(Path(temp) / "plan", PLAN)
            out = Path(temp) / "results"
            tokens = {f"client-{i:02d}": f"fixture-{i}" for i in range(1, 5)}
            report = measure.run(root, out, tokens, PINS, fake, lambda h: None)
            self.assertEqual(len(fake.entries), 24)
            self.assertEqual(len(report["waves"]), 3)
            self.assertTrue((out / "signed-inclusion.json").is_file())
            self.assertTrue(all(r["signed_inclusion_observed_at"] == report["signed_inclusion_observed_at"]
                                for w in report["waves"] for r in w["items"]))

    def test_resume_reads_exact_terminal_wave_without_resubmitting_it(self):
        fake = Fake()
        tokens = {f"client-{i:02d}": f"fixture-{i}" for i in range(1, 5)}
        with tempfile.TemporaryDirectory() as temp:
            root = prepare.write_plan(Path(temp) / "plan", PLAN)
            prior = Path(temp) / "prior"
            validator = measure.validate_attestation
            def old_assertion(evidence, status, item, pins):
                if item["key"] == "type-error":
                    raise measure.MeasurementError("old diagnostic string assertion")
                return validator(evidence, status, item, pins)
            with patch.object(measure, "validate_attestation", side_effect=old_assertion):
                with self.assertRaises(measure.MeasurementError):
                    measure.run(root, prior, tokens, PINS, fake, lambda h: None, "a" * 64)
            self.assertEqual(len(list((prior / "wave-1").glob("*-attestation.json"))), 7)
            self.assertEqual(len(fake.batches), 1)
            for failure in ("resume-status-changed", "resume-evidence-changed"):
                fake.failure = failure
                before = len(fake.calls)
                with self.assertRaises(measure.MeasurementError):
                    measure.run(root, Path(temp) / failure, tokens, PINS, fake, lambda h: None,
                                "a" * 64, resume_from=prior)
                self.assertFalse(any(c[0] == "POST" for c in fake.calls[before:]))
            fake.failure = None
            before = len(fake.calls)
            out = Path(temp) / "continued"
            report = measure.run(root, out, tokens, PINS, fake, lambda h: None, "a" * 64, resume_from=prior)
            new_posts = [c for c in fake.calls[before:] if c[0] == "POST"]
            self.assertEqual(sum(c[2] == 202 for c in new_posts), 6)
            self.assertEqual(sum(c[2] == 200 for c in new_posts), 6)
            self.assertEqual(len(fake.batches), 7)
            self.assertEqual(len(fake.entries), 24)
            self.assertEqual(report["resumed_terminal_items"], 8)
            self.assertEqual(report["newly_requested_items"], 16)
            self.assertEqual(len(list((prior / "wave-1").glob("*-attestation.json"))), 7)
            self.assertFalse((prior / "complete.json").exists())
            self.assertTrue((out / "complete.json").is_file())

            # A started second wave, even without a receipt, is ambiguous.
            (prior / "wave-2").mkdir()
            before = len(fake.calls)
            with self.assertRaises(measure.MeasurementError):
                measure.run(root, Path(temp) / "refused", tokens, PINS, fake,
                            lambda h: None, "a" * 64, resume_from=prior)
            self.assertEqual(len(fake.calls), before)

    def test_poll_timeout_does_not_create_new_request_ids(self):
        with patch.object(measure, "WAVE_SECONDS", 0):
            fake = self.run_fake("poll-timeout")
        self.assertEqual(len(fake.batches), 1)

    def test_transport_never_follows_redirect_or_retries_and_omits_secret(self):
        response = MagicMock()
        response.status = 307
        connection = MagicMock()
        connection.getresponse.return_value = response
        with patch.object(measure.http.client, "HTTPSConnection", return_value=connection) as dial:
            with self.assertRaisesRegex(measure.MeasurementError, "unexpected HTTP status 307"):
                measure.Transport.call("POST", "verification-batches", 202, "fixture-secret", b"{}")
            dial.assert_called_once_with(measure.HOST, timeout=15)
            connection.request.assert_called_once()
            response.read.assert_not_called()
            connection.close.assert_called_once()
        response = MagicMock()
        response.status = 200
        response.read.side_effect = [b'{"credential":"fixture-secret"}', b""]
        connection = MagicMock()
        connection.getresponse.return_value = response
        with patch.object(measure.http.client, "HTTPSConnection", return_value=connection):
            with self.assertRaisesRegex(measure.MeasurementError, "credential"):
                measure.Transport.call("GET", "verification-batches/fixture", 200, "fixture-secret")

    @unittest.skipUnless(shutil.which("openssl"), "OpenSSL unavailable for local Ed25519 fixture")
    def test_actual_ed25519_head_verification_is_pinned(self):
        openssl = shutil.which("openssl")
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            key = root / "ephemeral.pem"
            msg = root / "message"
            sig = root / "signature"
            subprocess.run([openssl, "genpkey", "-algorithm", "ED25519", "-out", str(key)],
                           check=True, capture_output=True, timeout=10)
            pub = subprocess.check_output([openssl, "pkey", "-in", str(key), "-pubout", "-outform", "DER"], timeout=10)
            raw = pub[-32:]
            value = "a" * 64
            message = f"qed-log-head/v1\n1\n{value}"
            msg.write_text(message)
            subprocess.run([openssl, "pkeyutl", "-sign", "-inkey", str(key), "-rawin", "-in", str(msg), "-out", str(sig)],
                           check=True, capture_output=True, timeout=10)
            head = {"seq": 1, "head": value, "key_id": "ed25519:" + hashlib.sha256(raw).hexdigest()[:16],
                    "signed_message": message, "signature_base64": base64.b64encode(sig.read_bytes()).decode()}
            measure.verify_head(head, raw.hex(), openssl)
            with self.assertRaises(measure.MeasurementError):
                measure.verify_head(head, "0" * 64, openssl)
            head["signature_base64"] = base64.b64encode(b"0" * 64).decode()
            with self.assertRaises(measure.MeasurementError):
                measure.verify_head(head, raw.hex(), openssl)

    def test_prior_signed_checkpoint_is_bound_by_final_suffix(self):
        before = {"seq": 0, "head": "0" * 64}
        e = {"seq": 1, "prev": before["head"], "attestation_sha256": "e" * 64}
        e["entry_sha256"] = measure.digest(e)
        head = {"seq": 1, "head": e["entry_sha256"]}
        self.assertEqual(measure.check_chain(before, head, [e], {}, {1: e["entry_sha256"]}), {})
        with self.assertRaises(measure.MeasurementError):
            measure.check_chain(before, head, [e], {}, {1: "f" * 64})

    def test_bad_log_identity_is_rejected(self):
        with self.assertRaises(measure.MeasurementError):
            measure.check_chain({"seq": 0, "head": "0" * 64}, {"seq": 1, "head": "f" * 64},
                                [{"seq": 1, "prev": "0" * 64, "attestation_sha256": "e" * 64,
                                  "entry_sha256": "f" * 64}], {})


if __name__ == "__main__":
    unittest.main()
