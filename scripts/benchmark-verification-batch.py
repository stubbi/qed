#!/usr/bin/env python3
"""Compare a sealed private QED batch with the same 100 source workflow attempts.

The baseline and prepared requests come from an independent source observer. This tool
never publishes proofs or changes source repositories. It refuses to invent unmatched
measurements and refuses a replayed batch for a fresh benchmark. Alternatively, --smoke
submits just the verifier's good and wrong-statement fixtures as private checks.
"""
import argparse
import base64
import datetime as dt
import json
import hashlib
import math
import os
import re
import statistics
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "qualification" / "check-only"))
import log_proof  # noqa: E402


def timestamp(value):
    if value is None:
        return None
    parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("timestamps must have a timezone")
    return parsed.timestamp()


def seconds(start, end):
    if start is None or end is None:
        return None
    elapsed = timestamp(end) - timestamp(start)
    if elapsed < 0:
        raise ValueError("timestamps are not in chronological order")
    return elapsed


def summarize(values):
    values = sorted(v for v in values if v is not None)
    if not values:
        return {"count": 0, "p50_seconds": None, "p95_seconds": None}
    return {"count": len(values), "p50_seconds": statistics.median(values),
            "p95_seconds": values[math.ceil(0.95 * len(values)) - 1]}


def digest(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def commit(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def canonical_json(value):
    """QED's canonical JSON subset: UTF-16 key order, integer numbers only."""
    if isinstance(value, dict):
        return "{" + ",".join(canonical_json(k) + ":" + canonical_json(value[k])
                              for k in sorted(value, key=lambda k: k.encode("utf-16-be"))) + "}"
    if isinstance(value, list):
        return "[" + ",".join(canonical_json(v) for v in value) + "]"
    if isinstance(value, int) and not isinstance(value, bool) and not -(1 << 63) <= value < (1 << 64):
        raise ValueError("integer outside QED's canonical JSON range")
    if isinstance(value, float):
        raise ValueError("QED canonical JSON does not contain floating-point numbers")
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def attestation_digest(att):
    return hashlib.sha256(canonical_json({k: v for k, v in att.items()
                                         if k != "attestation_sha256"}).encode("utf-8")).hexdigest()


def attested_step_timings(att):
    """Keep the reported sandbox interval separate from the full step interval.

    The latter includes setup, staging and evidence work; timestamps have
    one-second granularity, so do not subtract them to claim exact overhead.
    """
    return [{"idx": s["idx"], "name": s["name"], "kind": s["kind"], "sandbox": s["sandbox"],
             "verdict": s["verdict"], "counts": s["counts"],
             "started_at": s["started_at"], "finished_at": s["finished_at"],
             "step_elapsed_seconds": seconds(s["started_at"], s["finished_at"]),
             "sandbox_reported_ms": s["wall_ms"], "cpu_ms": s["cpu_ms"],
             "peak_memory_bytes": s["peak_memory_bytes"]}
            for s in att["steps"]]


def pair_files(payload):
    if payload["kind"] != "pair":
        raise ValueError("the paired benchmark requires statement/solution inputs")
    files = []
    for role, file in [("challenge", f) for f in payload["challenge"]] + [("solution", payload["solution"])]:
        raw = file["text"].encode("utf-8")
        files.append({"role": role, "module": file["module"] if role == "challenge" else "QedSubmission",
                      "path": file["path"], "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)})
    return files


def validate(baseline, batch):
    if len(baseline) != 100:
        raise ValueError("the original benchmark cohort must contain 100 source attempts")
    by_key = {row["key"]: row for row in baseline}
    attempts = {(row["run_id"], row["attempt"], row["job_id"]) for row in baseline}
    if len(by_key) != 100 or len(attempts) != 100:
        raise ValueError("keys and source run attempts must be unique")
    comparable = {}
    for row in baseline:
        if row["equivalence"] == "incompatible":
            if not row.get("incompatible_reason"):
                raise ValueError("excluded source attempt requires an explicit reason")
            continue
        if row["equivalence"] != "exact":
            raise ValueError("the independent observer must qualify exact effective inputs or mark incompatible")
        if row["verdict"] not in ("pass", "fail", "fault"):
            raise ValueError("classify the source verdict from its checker result, not just a red check")
        if any(row.get(k) is None for k in ("created_at", "started_at", "finished_at")):
            raise ValueError("exact source job timestamps required for comparable attempts")
        seconds(row["created_at"], row["started_at"])
        seconds(row["started_at"], row["finished_at"])
        manifest = row["input_manifest"]
        checker = manifest["checker"]
        if not commit(checker["checkout"]) or not all(digest(checker[k]) for k in ("workflow_sha256", "checker_sha256", "dependency_manifest_sha256", "policy_sha256")):
            raise ValueError("the independently resolved source checker and policy must be pinned")
        env = manifest["environment"]
        if not env["id"] or not env["toolchain"] or not commit(env["lean_githash"]) or not all(commit(v) for v in env["packages"].values()):
            raise ValueError("exact Lean and dependency revisions required")
        comparable[row["key"]] = row
    items = batch.get("items", [])
    if not items or len(items) != len(comparable) or set(comparable) != {item["key"] for item in items}:
        raise ValueError("submitted keys must match the qualified subset of the fixed source cohort")
    for item in items:
        row = comparable[item["key"]]
        origin = item.get("origin", {})
        manifest = row["input_manifest"]
        if any(origin.get(k) != row[k] for k in ("repository", "number", "head", "path")):
            raise ValueError(f"source revision or file mismatch: {item['key']}")
        payload = item["input"]
        if (pair_files(payload) != manifest["files"] or payload["comparison"] != manifest["comparison"]
                or item["environment"] != manifest["environment"]["id"]):
            raise ValueError(f"submitted input differs from independently pinned source manifest: {item['key']}")
        comparison = payload["comparison"]
        if comparison["kind"] not in ("statement", "same_name") or (comparison["kind"] == "same_name" and len(comparison["theorems"]) != 1):
            raise ValueError("each item must bind exactly one sealed theorem comparison")
    return comparable


def validate_evidence(row, item, value):
    att = value["attestation"]
    if (value["verification_id"] != item["verification_id"]
            or att.get("attestation_sha256") != value["attestation_sha256"]
            or not digest(value["attestation_sha256"])
            or attestation_digest(att) != value["attestation_sha256"]
            or att["claim"]["result"] != item["verdict"]):
        raise RuntimeError("sealed evidence disagrees with status")
    manifest = row["input_manifest"]
    env = att["environment"]
    # An early fault can precede the export from which QED reads the Lean Git
    # hash. Preserve its measured attempt without treating it as comparable.
    qualified = True
    for k, expected in manifest["environment"].items():
        if env.get(k) == expected:
            continue
        if k == "lean_githash" and not env.get(k) and item["verdict"] == "fault":
            qualified = False
        else:
            raise RuntimeError("sealed environment differs from independent source manifest")
    if env["id"] != item["environment"]:
        raise RuntimeError("sealed environment differs from status")
    subject, claim = att["subject"], att["claim"]
    comparison = manifest["comparison"]
    same_name = comparison["kind"] == "same_name"
    target = comparison["theorems"][0] if same_name else comparison["target"]
    candidate = target if same_name else comparison["result"]
    candidates = [] if same_name else [candidate]
    if subject["source"] != "verification-requests" or subject["external_id"] != item["id"]:
        raise RuntimeError("sealed evidence identifies a different private candidate")
    if (subject["kind"] != "pair" or subject["inputs"] != manifest["files"]
            or subject["target"] != target or subject["target_module"] != comparison["module"]
            or subject["candidates"] != candidates or claim.get("target") != target
            or claim.get("polarity") != item.get("polarity")):
        raise RuntimeError("sealed subjects, ordered inputs, comparison or polarity differ")
    if item["verdict"] == "pass":
        if claim.get("theorem") != candidate:
            raise RuntimeError("sealed result theorem differs from the requested comparison")
        # A disproof can be a valid QED pass even when our observer requested a proof.
        if not same_name and (item.get("requested_polarity") != comparison["polarity"]
                              or claim.get("polarity") not in ("proof", "disproof")
                              or item.get("matches_requested_claim") is not (claim["polarity"] == comparison["polarity"])):
            raise RuntimeError("claim match disagrees with the requested polarity")
    return {"verification_id": value["verification_id"], "attestation_sha256": value["attestation_sha256"],
            "digest_verified": True, "step_timings": attested_step_timings(att),
            "environment_qualified": qualified, "images": env.get("images", {}),
            "verifier_sha256": env.get("verifier_sha256"), "kernel_profile": env.get("kernel_profile")}


MAX_BATCH_ITEMS = 100
MAX_BATCH_SOURCE_BYTES = 8 * 1024 * 1024
MAX_BATCH_BODY_BYTES = 10 * 1024 * 1024

# ADR 0058 and deploy/verify/environments/env-v4.33.1-core.json. A new image or
# counted profile requires a deliberate update of the smoke's expectations.
SMOKE_ENV = "v4.33.1-fc-9097e2f9"
SMOKE_IMAGE = "ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef"
SMOKE_KERNELS = ["kernel:lean-4.33.1", "kernel:lean4lean-4.33.1"]


def smoke_batch():
    """Two private source pairs with known results, independent of the benchmark cohort."""
    repo = Path(__file__).resolve().parents[1]
    root = repo / "crates/qed-verify/tests/fixtures"
    recipe = repo / "deploy/environments" / SMOKE_ENV
    packages = dict(line.split() for line in (recipe / "pins.tsv").read_text().splitlines())
    packages["formal_conjectures"] = "9097e2f90e66d2f6244209cb1c07f7120d17ec53"
    batch = {"schema": "qed.verification-batch/v1", "request_id": str(uuid.uuid4()), "items": []}
    checks = {}
    for key in ("good", "wrong_statement"):
        def source(name):
            path = f"{key}/{name}.lean"
            return {"path": path, "text": (root / path).read_bytes().decode("utf-8")}

        payload = {"kind": "pair", "challenge": [dict(source("Statement"), module="QedStatement")],
                   "solution": source("Proof"), "comparison": {
                       "kind": "statement", "module": "QedStatement", "target": "QED.Statement.main",
                       "result": "QED.solution", "polarity": "proof"}}
        batch["items"].append({"key": key, "environment": SMOKE_ENV, "input": payload})
        checks[key] = {"input_manifest": {
            "files": pair_files(payload), "comparison": payload["comparison"],
            "environment": {"id": SMOKE_ENV, "toolchain": "leanprover/lean4:v4.33.1",
                            "lean_githash": "819816b2e0a3bf405af45ae5c7af2491d8f5bee6", "packages": packages,
                            "kernel_profile": "v4.33-module-replay+v4.36-advisory"}}}
    return batch, checks


def validate_smoke(item, att):
    """Check the intended proof and statement rejection against the reviewed library image."""
    env, claim = att["environment"], att["claim"]
    library = env.get("library") or {}
    if (env["images"]["environment"] != SMOKE_IMAGE or library.get("image") != SMOKE_IMAGE
            or library.get("basis") != "given" or not digest(env["verifier_sha256"])):
        raise RuntimeError("smoke evidence does not bind this item and the approved library image")
    counted = [s for s in att["steps"] if s["counts"] is True]
    analysis = [s for s in counted if s["kind"] == "analyze" and s["name"] == "analyze"]
    if item["key"] == "good":
        kernels = sorted(s["name"] for s in counted if s["kind"] == "kernel")
        if (item["verdict"] != "pass" or item.get("matches_requested_claim") is not True
                or claim["polarity"] != "proof" or claim["conditional"] is not False
                or not set(claim["axioms"]) <= {"propext", "Classical.choice", "Quot.sound"}
                or len(analysis) != 1 or analysis[0]["verdict"] != "ok"
                or kernels != SMOKE_KERNELS or any(claim["kernels"].get(k) != "ok" for k in kernels)
                or any(s["verdict"] != "ok" for s in counted if s["kind"] == "kernel")):
            raise RuntimeError("good fixture needs a matching pass from both counted kernels")
    elif (item["key"] != "wrong_statement" or item["verdict"] != "fail" or len(analysis) != 1
          or analysis[0]["verdict"] != "rejected" or not analysis[0]["reason"].startswith("statement mismatch:")):
        raise RuntimeError("wrong_statement fixture must fail for a statement mismatch")


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def partition_batch(batch, max_items=MAX_BATCH_ITEMS, max_source=MAX_BATCH_SOURCE_BYTES,
                    max_body=MAX_BATCH_BODY_BYTES):
    """Keep each HTTP request within the server's bounded admission contract."""
    if not batch.get("items"):
        raise ValueError("benchmark contains no qualified items")
    request_id = uuid.UUID(batch["request_id"])
    empty = {"schema": batch["schema"], "request_id": str(request_id), "items": []}
    overhead = len(encoded(empty))
    parts, items, source_bytes, body_bytes = [], [], 0, overhead
    for item in batch["items"]:
        item_bytes = sum(f["bytes"] for f in pair_files(item["input"]))
        item_body = len(encoded(item))
        if item_bytes > max_source or overhead + item_body > max_body:
            raise ValueError(f"item exceeds the bounded request budget: {item['key']}")
        if items and (len(items) >= max_items or source_bytes + item_bytes > max_source
                      or body_bytes + item_body + 1 > max_body):
            parts.append({**empty, "items": items})
            items, source_bytes, body_bytes = [], 0, overhead
        body_bytes += item_body + bool(items)
        source_bytes += item_bytes
        items.append(item)
    parts.append({**empty, "items": items})
    if len(parts) > 1:
        for i, part in enumerate(parts):
            part["request_id"] = str(uuid.uuid5(request_id, f"part-{i}"))
    return parts


def batch_plan(batch, account):
    """Check the entire hourly budget before spending any of it. Reserve no server capacity."""
    if account.get("batch_access") is not True:
        raise ValueError("this account lacks verification batch access")

    def available(name):
        entry = account.get("limits", {}).get(name, {})
        limit, used = entry.get("limit"), entry.get("used")
        if type(limit) is not int or type(used) is not int or not 0 <= used < limit:
            raise ValueError(f"{name} is unavailable or exhausted")
        return limit - used

    capacity = available("batch_items_in_flight")
    if len(batch["items"]) > available("batch_items_per_hour"):
        raise ValueError("insufficient remaining batch_items_per_hour for the entire run")
    parts = partition_batch(batch, max_items=min(MAX_BATCH_ITEMS, capacity))
    if sum(len(encoded(part)) for part in parts) > available("batch_bytes_per_hour"):
        raise ValueError("insufficient remaining batch_bytes_per_hour for the entire run")
    return parts, capacity


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def path_id(value):
    """Server-supplied identifiers are single path segments, never links."""
    if not isinstance(value, str) or not re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", value):
        raise ValueError("invalid QED response identifier")
    return value


def smoke_trust():
    """Require the independent key and offline verifier before submitting any work."""
    key = Path(os.environ.get("QED_GATE_LOG_PUBLIC_KEY_FILE", ""))
    if not key.is_file():
        raise ValueError("set QED_GATE_LOG_PUBLIC_KEY_FILE to the independently pinned public key")
    with key.open("rb") as f:
        data = f.read(65)
    raw = base64.b64decode(data.strip(), validate=True)
    if len(data) > 64 or len(raw) != 32:
        raise ValueError("expected the base64 Ed25519 public key")
    if not log_proof.VERIFIER.is_file() or not os.access(log_proof.VERIFIER, os.X_OK):
        raise ValueError("build the check_log_inclusion example from qed-core")
    return key, hashlib.sha256(raw).hexdigest()


class PublicLog:
    """An anonymous connection to the public log, subject to the same overall deadline."""
    def __init__(self, deadline):
        self.opener = urllib.request.build_opener(NoRedirect())
        self.deadline = deadline

    def remaining(self):
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("deadline reached waiting for signed log inclusion")
        return left

    def open(self, request, timeout):
        return self.opener.open(request, timeout=min(timeout, self.remaining()))


def smoke_inclusion(origin, evidence, trust, deadline):
    key, expected = trust
    targets = sorted((e["log_entry"] for e in evidence.values()), key=lambda e: e["seq"])
    first, last = (t["seq"] for t in targets)
    if first == last:
        raise ValueError("repeated private log entry")
    log = PublicLog(deadline)
    while True:
        seq = log_proof.public_get(log, origin, "/api/v1/log/head")["seq"]
        if type(seq) is not int or seq < 0:
            raise ValueError("invalid signed head sequence")
        if seq >= last:
            break
        time.sleep(min(30, log.remaining()))
    proof = log_proof.fetch(log, origin, first, last)
    if log_proof.verify(proof, targets, key, timeout=min(30, log.remaining())) != expected:
        raise ValueError("the pinned log key changed during the smoke")
    log.remaining()
    return {"proof": proof, "trusted_key_sha256": expected}


def smoke_target(value):
    seq = value.get("log_seq")
    if (type(seq) is not int or seq <= 0 or not digest(value.get("prev"))
            or not digest(value.get("entry_sha256"))):
        raise ValueError("missing or invalid private log entry")
    return {"seq": seq, "prev": value["prev"], "entry_sha256": value["entry_sha256"],
            "attestation_sha256": value["attestation_sha256"]}


def request(opener, origin, token, path, body=None, timeout=60):
    headers = {"Authorization": "Bearer " + token, "Accept": "application/json"}
    data = None
    if body is not None:
        data = encoded(body)
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(origin + "/api/v1/" + path, data=data, headers=headers)
    try:
        with opener.open(req, timeout=timeout) as response:
            return response.status, log_proof.bounded_json(response, 16 << 20)
    except urllib.error.HTTPError as error:
        if error.code == 429:
            try:
                delay = float(error.headers.get("Retry-After", 2))
            except ValueError:
                delay = 2.0
            if delay > 0 and math.isfinite(delay):
                return 429, {"retry_after": delay}
            return 429, {"retry_after": 2.0}
        raise RuntimeError(f"QED HTTP {error.code} for {path.partition('/')[0]}") from None


def retry_request(opener, origin, token, path, deadline, body=None, request_fn=request):
    """All phases honor Retry-After and the global monotonic deadline."""
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"benchmark deadline reached during {path.partition('/')[0]}")
        code, value = request_fn(opener, origin, token, path, body, timeout=min(60, remaining))
        if code != 429:
            return code, value
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"benchmark deadline reached during {path.partition('/')[0]}")
        time.sleep(min(value["retry_after"], remaining))


def observe_finished(status, observed, elapsed):
    for item in status["items"]:
        if item["state"] == "finished":
            observed.setdefault(item["id"], elapsed)


def compare(baseline, status, evidence, observed=None, submitted=None):
    rows = []
    observed = observed or {}
    submitted = submitted or {}
    for item in status["items"]:
        source = baseline[item["key"]]
        matches = item["verdict"] == source["verdict"]
        if item["verdict"] == "pass" and item.get("requested_polarity") is not None:
            matches = matches and item.get("matches_requested_claim") is True
        sealed = evidence.get(item["id"])
        comparable = (source["verdict"] in ("pass", "fail") and item["verdict"] in ("pass", "fail")
                      and matches and sealed is not None and sealed["environment_qualified"])
        rows.append({"key": item["key"], "batch_id": item.get("batch_id"), "item_id": item["id"],
                     "source": source, "qed": item,
                     "evidence": sealed, "verdict_matches": matches, "comparable": comparable,
                     "github_queue_seconds": seconds(source["created_at"], source["started_at"]),
                     "github_execution_seconds": seconds(source["started_at"], source["finished_at"]),
                     "github_total_seconds": seconds(source["created_at"], source["finished_at"]),
                     # The source Actions workflow's API update timestamp is
                     # a workflow-end proxy; the Job finish above is separate.
                     "github_workflow_seconds": seconds(source["created_at"], source.get("workflow_updated_at")),
                     "qed_queue_seconds": seconds(item["accepted_at"], item["started_at"]),
                     "qed_execution_seconds": seconds(item["started_at"], item["finished_at"]),
                     "qed_total_seconds": seconds(item["accepted_at"], item["finished_at"]),
                     "qed_client_total_seconds": (observed[item["id"]] - submitted.get(item["id"], 0.0)
                                                  if item["id"] in observed else None),
                     "qed_burst_observed_seconds": observed.get(item["id"])})
    fields = ("github_queue_seconds", "github_execution_seconds", "github_total_seconds", "github_workflow_seconds",
              "qed_queue_seconds", "qed_execution_seconds", "qed_total_seconds", "qed_client_total_seconds", "qed_burst_observed_seconds")
    return rows, {
        "all_attempts": {field: summarize([row[field] for row in rows]) for field in fields},
        "matched_mathematical_verdicts": {
            field: summarize([row[field] for row in rows if row["comparable"]]) for field in fields
        },
    }


def private_report(path):
    """Both finished and partial reports carry private batch and verification identifiers."""
    return open(path, "x", encoding="utf-8", opener=lambda name, flags: os.open(name, flags, 0o600))


def run_benchmark(opener, origin, token, baseline, by_key, parts, poll_interval, timeout,
                  out_path, request_fn=request, capacity=MAX_BATCH_ITEMS, trust=None):
    if baseline is None and trust is None:
        raise ValueError("the private smoke requires independent log verification")
    began = time.monotonic()
    deadline = began + timeout
    statuses, identities, observed, submitted, submissions = {}, {}, {}, {}, []
    evidence, terminal = {}, []
    stage = "submission"
    try:
        def submit(part):
            part_start = time.monotonic() - began
            code, status = retry_request(opener, origin, token, "verification-batches",
                                         deadline, part, request_fn)
            submit_end = time.monotonic() - began
            if code != 202:
                raise RuntimeError("a fresh accepted batch is required; do not measure a replayed request")
            batch_id = path_id(status["id"])
            if batch_id in statuses:
                raise RuntimeError("duplicate accepted batch identity")
            statuses[batch_id] = status
            ids = {item["key"]: path_id(item["id"]) for item in status["items"]}
            if (len(status["items"]) != len(part["items"]) or len(ids) != len(part["items"])
                    or set(ids) != {item["key"] for item in part["items"]}):
                raise RuntimeError("QED accepted a different set of benchmark items")
            identities[batch_id] = ids
            for item_id in ids.values():
                if item_id in submitted:
                    raise RuntimeError("duplicate item identity across batches")
                submitted[item_id] = part_start
            observe_finished(status, observed, submit_end)
            submissions.append({"id": batch_id, "items": len(ids), "submit_started_seconds": part_start,
                                "submit_roundtrip_seconds": submit_end - part_start})
            print(f"Accepted {len(ids)} item{'s' if len(ids) != 1 else ''} after {submit_end - part_start:.3f} s", flush=True)

        while len(statuses) < len(parts) or len(observed) < len(by_key):
            # Keep polling work in flight rather than using a stream of 429s as a scheduler.
            if len(statuses) < len(parts):
                part = parts[len(statuses)]
                if len(part["items"]) > capacity:
                    raise ValueError("a batch exceeds the available in-flight capacity")
                if len(submitted) - len(observed) + len(part["items"]) <= capacity:
                    stage = "submission"
                    submit(part)
                    submission_burst_seconds = time.monotonic() - began
                    continue
            stage = "polling"
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("batch burst is not complete")
            time.sleep(min(poll_interval, remaining))
            for batch_id, status in list(statuses.items()):
                if all(item["state"] == "finished" for item in status["items"]):
                    continue
                code, response = retry_request(opener, origin, token,
                                               "verification-batches/" + batch_id, deadline,
                                               request_fn=request_fn)
                if code != 200 or response["id"] != batch_id or (
                        len(response["items"]) != len(identities[batch_id]) or
                        {item["key"]: item["id"] for item in response["items"]} != identities[batch_id]):
                    raise RuntimeError("QED status changed the accepted item identities")
                statuses[batch_id] = response
                prior = len(observed)
                observe_finished(response, observed, time.monotonic() - began)
                if len(observed) != prior:
                    print(f"Finished {len(observed)}/{len(by_key)} items after {time.monotonic() - began:.1f} s", flush=True)
        final_time = time.monotonic() - began
        stage = "evidence"
        for batch_id, status in statuses.items():
            for item in status["items"]:
                terminal.append({**item, "batch_id": batch_id})
                if item["verdict"] in ("pass", "fail") and not item.get("verification_id"):
                    raise RuntimeError("terminal mathematical verdict lacks its evidence")
                if item.get("verification_id"):
                    query = urllib.parse.urlencode({"verification_id": item["verification_id"]})
                    path = f"verification-batches/{batch_id}/items/{item['id']}/verification?{query}"
                    code, value = retry_request(opener, origin, token, path, deadline, request_fn=request_fn)
                    if code != 200:
                        raise RuntimeError("could not confirm the benchmark run's sealed evidence")
                    evidence[item["id"]] = dict(validate_evidence(by_key[item["key"]], item, value),
                                                batch_id=batch_id, item_id=item["id"], attestation=value["attestation"])
                    if baseline is None:
                        validate_smoke(item, value["attestation"])
                        evidence[item["id"]]["log_entry"] = smoke_target(value)
        if len(terminal) != len(by_key) or {item["key"] for item in terminal} != set(by_key):
            raise RuntimeError("QED returned a different set of benchmark items")
        evidence_time = time.monotonic() - began
        if baseline is None:
            if len(evidence) != 2 or set(by_key) != {"good", "wrong_statement"}:
                raise RuntimeError("private smoke requires both sealed fixture results")
            stage = "signed_log"
            print("Checking signed log inclusion. The next signed head can take an hour.", flush=True)
            inclusion = smoke_inclusion(origin, evidence, trust, deadline)
            return {"mode": "private_smoke", "server": origin, "batch_ids": list(statuses),
                    "environment": SMOKE_ENV, "elapsed_seconds": time.monotonic() - began,
                    "all_evidence_observed_seconds": evidence_time, "log_inclusion": inclusion,
                    "results": {item["key"]: {"verdict": item["verdict"],
                                              "evidence": evidence[item["id"]]} for item in terminal}}
        rows, summary = compare(by_key, {"items": terminal}, evidence, observed, submitted)
        return {"batch_ids": list(statuses), "server": origin, "observed_batch_seconds": final_time,
                "submissions": submissions, "submission_burst_seconds": submission_burst_seconds,
                "evidence_collection_seconds": evidence_time - final_time,
                "all_evidence_observed_seconds": evidence_time,
                "poll_interval_seconds": poll_interval,
                "source_cohort_count": len(baseline), "paired_count": len(rows),
                "comparable_count": sum(r["comparable"] for r in rows),
                "qed_fault_count": sum(r["qed"]["verdict"] == "fault" for r in rows),
                "incompatible": [row for row in baseline if row["equivalence"] == "incompatible"],
                "verdict_matches": sum(r["verdict_matches"] for r in rows),
                "sealed_evidence_count": len(evidence), "summary": summary, "rows": rows}
    except Exception as error:
        partial = out_path.with_name(out_path.name + ".incomplete.json")
        try:
            with private_report(partial) as f:
                json.dump({"incomplete": True, "phase": stage, "error_type": type(error).__name__,
                           "elapsed_seconds": time.monotonic() - began, "submissions": submissions,
                           "observed": observed, "submitted": submitted, "statuses": statuses,
                           "evidence": evidence}, f, indent=2)
            print(f"Retained incomplete benchmark state in {partial}", file=sys.stderr)
        except OSError:
            print(f"Could not preserve incomplete benchmark state in {partial}", file=sys.stderr)
        raise


def console_summary(report):
    """Progress and CI logs must never include private batch or evidence identifiers."""
    if report.get("mode") == "private_smoke":
        return {"elapsed_seconds": report["elapsed_seconds"],
                "all_evidence_observed_seconds": report["all_evidence_observed_seconds"],
                "log_entries_verified": len(report["results"]),
                "verdicts": {name: result["verdict"] for name, result in report["results"].items()}}
    return {key: report[key] for key in (
        "observed_batch_seconds", "submission_burst_seconds", "evidence_collection_seconds",
        "all_evidence_observed_seconds", "poll_interval_seconds", "source_cohort_count", "paired_count",
        "comparable_count", "qed_fault_count", "verdict_matches", "sealed_evidence_count", "summary",
    )}


def main():
    parser = argparse.ArgumentParser(description=__doc__, epilog=(
        "Use --smoke or both --batch and --baseline. Both modes require --token-file and a new "
        "--out file. The current account limits must cover the whole run's hourly usage."))
    parser.add_argument("--server", default="https://qedsquare.com")
    parser.add_argument("--smoke", action="store_true", help=f"check two private source pairs on {SMOKE_ENV} with QED_GATE_LOG_PUBLIC_KEY_FILE")
    parser.add_argument("--batch", type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--token-file", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=7200)
    parser.add_argument("--poll-interval-seconds", type=float, default=1.0)
    args = parser.parse_args()
    origin = args.server.rstrip("/")
    url = urllib.parse.urlsplit(origin)
    if (not url.hostname or url.scheme != "https" or url.username is not None or url.password is not None
            or url.query or url.fragment or url.path or url.geturl() != origin):
        parser.error("use an HTTPS server origin")
    if args.out.exists() or args.out.with_name(args.out.name + ".incomplete.json").exists():
        parser.error("output or incomplete state already exists")
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    if not 0.25 <= args.poll_interval_seconds <= 5.0:
        parser.error("poll interval must be between 0.25 and 5 seconds")
    trust = None
    if args.smoke:
        if args.batch or args.baseline:
            parser.error("--smoke uses only the built-in fixtures")
        trust = smoke_trust()
        baseline = None
        batch, by_key = smoke_batch()
    else:
        if not args.batch or not args.baseline:
            parser.error("benchmarking requires both --batch and --baseline")
        baseline = json.loads(args.baseline.read_text())
        batch = json.loads(args.batch.read_text())
        by_key = validate(baseline, batch)
    token = args.token_file.read_text().strip()
    if not re.fullmatch(r"qedv_[0-9a-fA-F]{64}", token):
        parser.error("use a scoped verification-client credential")
    opener = urllib.request.build_opener(NoRedirect())
    deadline = time.monotonic() + args.timeout
    code, account = retry_request(opener, origin, token, "account/limits", deadline, request_fn=request)
    if code != 200:
        raise RuntimeError("could not read current QED account limits")
    parts, capacity = batch_plan(batch, account)
    output = run_benchmark(opener, origin, token, baseline, by_key, parts,
                           args.poll_interval_seconds, deadline - time.monotonic(), args.out,
                           request_fn=request, capacity=capacity, trust=trust)
    with private_report(args.out) as f:
        json.dump(output, f, indent=2)
        f.write("\n")
    print(json.dumps(console_summary(output), indent=2))


if __name__ == "__main__":
    main()
