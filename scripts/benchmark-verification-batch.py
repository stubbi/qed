#!/usr/bin/env python3
"""Compare a sealed private QED batch with the same 100 source workflow attempts.

The baseline and prepared requests come from an independent source observer. This tool
never publishes proofs or changes source repositories. It refuses to invent unmatched
measurements and refuses a replayed batch for a fresh benchmark.
"""
import argparse
import datetime as dt
import json
import hashlib
import math
import re
import statistics
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path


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
    if (subject["kind"] != "pair" or subject["inputs"] != manifest["files"]
            or subject["target"] != target or subject["target_module"] != comparison["module"]
            or subject["candidates"] != candidates or claim.get("target") != target
            or claim.get("polarity") != item.get("polarity")):
        raise RuntimeError("sealed subjects, ordered inputs, comparison or polarity differ")
    if item["verdict"] == "pass" and claim.get("theorem") != candidate:
        raise RuntimeError("sealed result theorem differs from the requested comparison")
    return {"verification_id": value["verification_id"], "attestation_sha256": value["attestation_sha256"],
            "environment_qualified": qualified}


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def request(opener, origin, token, path, body=None):
    headers = {"Authorization": "Bearer " + token, "Accept": "application/json"}
    data = None
    if body is not None:
        data = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(origin + "/api/v1/" + path, data=data, headers=headers)
    try:
        with opener.open(req, timeout=60) as response:
            return response.status, json.load(response)
    except urllib.error.HTTPError as error:
        if error.code == 429:
            try:
                delay = float(error.headers.get("Retry-After", 2))
            except ValueError:
                delay = 2.0
            if delay > 0 and math.isfinite(delay):
                return 429, {"retry_after": delay}
            return 429, {"retry_after": 2.0}
        raise RuntimeError(f"QED HTTP {error.code} for {path}") from None


def compare(baseline, status, evidence):
    rows = []
    for item in status["items"]:
        source = baseline[item["key"]]
        matches = item["verdict"] == source["verdict"]
        if item["verdict"] == "pass" and item.get("requested_polarity") is not None:
            matches = matches and item.get("matches_requested_claim") is True
        sealed = evidence.get(item["id"])
        comparable = (source["verdict"] in ("pass", "fail") and item["verdict"] in ("pass", "fail")
                      and matches and sealed is not None and sealed["environment_qualified"])
        rows.append({"key": item["key"], "source": source, "qed": item,
                     "evidence": sealed, "verdict_matches": matches, "comparable": comparable,
                     "github_queue_seconds": seconds(source["created_at"], source["started_at"]),
                     "github_execution_seconds": seconds(source["started_at"], source["finished_at"]),
                     "github_total_seconds": seconds(source["created_at"], source["finished_at"]),
                     "qed_queue_seconds": seconds(item["accepted_at"], item["started_at"]),
                     "qed_execution_seconds": seconds(item["started_at"], item["finished_at"]),
                     "qed_total_seconds": seconds(item["accepted_at"], item["finished_at"])})
    fields = ("github_queue_seconds", "github_execution_seconds", "github_total_seconds",
              "qed_queue_seconds", "qed_execution_seconds", "qed_total_seconds")
    return rows, {
        "all_attempts": {field: summarize([row[field] for row in rows]) for field in fields},
        "matched_mathematical_verdicts": {
            field: summarize([row[field] for row in rows if row["comparable"]]) for field in fields
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", default="https://qedsquare.com")
    parser.add_argument("--batch", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--token-file", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=7200)
    args = parser.parse_args()
    origin = args.server.rstrip("/")
    url = urllib.parse.urlsplit(origin)
    if url.scheme != "https" or url.username or url.password or url.query or url.fragment or url.path:
        parser.error("use an HTTPS server origin")
    if args.out.exists():
        parser.error("output already exists")
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    baseline = json.loads(args.baseline.read_text())
    batch = json.loads(args.batch.read_text())
    by_key = validate(baseline, batch)
    token = args.token_file.read_text().strip()
    if not token.startswith("qedv_") or len(token) != 69:
        parser.error("use a scoped verification-client credential")
    opener = urllib.request.build_opener(NoRedirect())
    began = time.monotonic()
    code, status = request(opener, origin, token, "verification-batches", batch)
    if code != 202:
        raise RuntimeError("a fresh accepted batch is required; do not measure a replayed or throttled request")
    batch_id = status["id"]
    print(f"Accepted batch {batch_id}", flush=True)
    while any(item["state"] != "finished" for item in status["items"]):
        if time.monotonic() - began >= args.timeout:
            raise TimeoutError(f"batch {batch_id} is not complete; no comparison is reported")
        time.sleep(5)
        code, response = request(opener, origin, token, "verification-batches/" + batch_id)
        if code == 429:
            time.sleep(min(response["retry_after"], args.timeout))
            continue
        status = response
    final_time = time.monotonic() - began
    if len(status["items"]) != len(by_key) or {item["key"] for item in status["items"]} != set(by_key):
        raise RuntimeError("QED returned a different set of benchmark items")
    evidence = {}
    for item in status["items"]:
        if item["verdict"] in ("pass", "fail") and not item.get("verification_id"):
            raise RuntimeError("terminal mathematical verdict lacks its evidence")
        if item.get("verification_id"):
            path = f"verification-batches/{batch_id}/items/{item['id']}/verification"
            code, value = request(opener, origin, token, path)
            if code != 200:
                raise RuntimeError("could not confirm the benchmark run's sealed evidence")
            evidence[item["id"]] = validate_evidence(by_key[item["key"]], item, value)
    rows, summary = compare(by_key, status, evidence)
    output = {"batch_id": batch_id, "server": origin, "observed_batch_seconds": final_time,
              "source_cohort_count": len(baseline), "paired_count": len(rows),
              "comparable_count": sum(r["comparable"] for r in rows),
              "qed_fault_count": sum(r["qed"]["verdict"] == "fault" for r in rows),
              "incompatible": [row for row in baseline if row["equivalence"] == "incompatible"],
              "verdict_matches": sum(r["verdict_matches"] for r in rows),
              "sealed_evidence_count": len(evidence), "summary": summary, "rows": rows}
    with args.out.open("x") as f:
        json.dump(output, f, indent=2)
        f.write("\n")
    print(json.dumps({k: v for k, v in output.items() if k not in ("rows", "incompatible")}, indent=2))


if __name__ == "__main__":
    main()
