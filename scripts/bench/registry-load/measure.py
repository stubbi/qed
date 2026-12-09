#!/usr/bin/env python3
"""Execute one explicitly authorized, bounded private QED measurement."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import datetime as dt
import hashlib
import http.client
import json
import math
import statistics
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time
from uuid import UUID

import prepare

HOST = "qedsquare.com"
KERNELS = ("lean-default", "lean-paranoid", "nanoda", "lean4lean", "con-leche", "con-ron")
MAX_ATTESTATION_RESPONSE = 4 << 20
MAX_LOG_PAGE_RESPONSE = 1 << 20
MAX_STATUS_RESPONSE = 256 << 10
MAX_SUFFIX = 4096
WAVE_SECONDS = 1200
HEAD_SECONDS = 3900
POLL_SECONDS = 5
HEAD_POLL_SECONDS = 30
# Exact code-owned standalone source project, from pipeline.rs SOURCE_LAKEFILE/MANIFEST.
SOURCE_LAKEFILE_SHA256 = hashlib.sha256(b'name = "qed_standalone"\ndefaultTargets = ["Proof"]\n\n[[lean_lib]]\nname = "Proof"\n').hexdigest()
SOURCE_MANIFEST_SHA256 = hashlib.sha256(b'{"version":"1.1.0","packagesDir":".lake/packages","packages":[],"name":"qed_standalone","lakeDir":".lake"}').hexdigest()
CLIENTS = tuple(f"client-{i:02d}" for i in range(1, 5))


class MeasurementError(RuntimeError):
    """A sanitized reason to stop issuing requests."""


def require(condition, reason):
    if not condition:
        raise MeasurementError(reason)


def canonical(value):
    # QED's canonical JSON subset: exact integer numbers and UTF-16 key order.
    if isinstance(value, dict):
        return "{" + ",".join(canonical(key) + ":" + canonical(value[key])
                              for key in sorted(value, key=lambda k: k.encode("utf-16-be"))) + "}"
    if isinstance(value, list):
        return "[" + ",".join(canonical(v) for v in value) + "]"
    if isinstance(value, int) and not isinstance(value, bool):
        require(-(1 << 63) <= value < (1 << 64), "invalid canonical integer")
    require(not isinstance(value, float), "invalid canonical number")
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def digest(value):
    return hashlib.sha256(canonical(value).encode("utf-8")).hexdigest()


def sha256(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value) is not None


def uuid(value):
    try:
        return isinstance(value, str) and str(UUID(value)) == value
    except ValueError:
        return False


def now():
    return dt.datetime.now(dt.timezone.utc).isoformat()


def stamp(value):
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
        require(parsed.tzinfo is not None, "timestamp is missing timezone")
        return parsed.timestamp()
    except (TypeError, AttributeError, ValueError):
        raise MeasurementError("invalid evidence timestamp") from None


def save(path, value):
    prepare.write_json(path, value)


def raw_file(path, cap):
    # Only trusted operator inputs are read; refuse symlinks and oversized input.
    md = path.lstat()
    require(stat.S_ISREG(md.st_mode) and md.st_size <= cap, "invalid local input file")
    with path.open("rb") as stream:
        raw = stream.read(cap + 1)
    require(len(raw) <= cap and len(raw) == md.st_size, "local input length changed")
    return raw


def expected_bytes(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode()


def exact_plan(root):
    raw = raw_file(root / "plan.json", 1 << 20)
    manifest = json.loads(raw)
    require(uuid(manifest.get("plan_id")), "invalid plan identity")
    fixed, batches = prepare.build_plan(UUID(manifest["plan_id"]))
    require(raw == expected_bytes(fixed), "plan differs from fixed workload")
    for path, batch in batches.items():
        require(raw_file(root / path, 1 << 20) == expected_bytes(batch),
                "request differs from fixed workload")
    return fixed


def read_tokens(files):
    require(len(files) == 4, "four existing authorized client token files required")
    result = {}
    for client, path in zip(CLIENTS, files):
        md = path.lstat()
        require(stat.S_ISREG(md.st_mode) and (md.st_mode & 0o077) == 0,
                "token files must be private regular files")
        token = raw_file(path, 1024).decode("ascii").strip()
        require(re.fullmatch(r"qedv_[0-9A-Fa-f]{64}", token) is not None,
                "invalid verification client credential format")
        result[client] = token
    require(len(set(result.values())) == 4, "client credentials must be distinct")
    return result


def validate_pins(pins):
    require(isinstance(pins, dict) and set(pins) == {"web", "worker", "verify"},
            "three exact image pins are required")
    for role, image in pins.items():
        require(isinstance(image, str) and re.fullmatch(
            rf"ghcr\.io/stubbi/qed-{role}(?::[A-Za-z0-9_.-]{{1,128}})?@sha256:[0-9a-f]{{64}}", image),
            "invalid exact image pin")


class Transport:
    """Fixed TLS origin, no redirect, proxy, retry or auth on public reads."""

    @staticmethod
    def call(method, path, expected, token=None, body=None):
        require(method in ("GET", "POST") and not path.startswith("/") and "://" not in path,
                "invalid fixed API path")
        headers = {"Accept": "application/json"}
        if token is not None:
            headers["Authorization"] = "Bearer " + token
        if body is not None:
            headers["Content-Type"] = "application/json"
        connection = http.client.HTTPSConnection(HOST, timeout=15)
        deadline = time.monotonic() + 30
        try:
            connection.request(method, "/api/v1/" + path, body=body, headers=headers)
            response = connection.getresponse()
            require(response.status == expected, f"unexpected HTTP status {response.status}")
            cap = (MAX_ATTESTATION_RESPONSE if "/verification?" in path
                   else MAX_LOG_PAGE_RESPONSE if path.startswith("log/entries?")
                   else MAX_STATUS_RESPONSE)
            chunks = bytearray()
            while True:
                require(time.monotonic() < deadline, "HTTP response deadline exceeded")
                chunk = response.read(min(65536, cap + 1 - len(chunks)))
                if not chunk:
                    break
                chunks.extend(chunk)
                require(len(chunks) <= cap, "HTTP response exceeded byte limit")
            result = json.loads(chunks)
            require(isinstance(result, dict), "invalid API JSON response")
            require(token is None or token not in json.dumps(result, ensure_ascii=False),
                    "refuse response containing the submitted credential")
            return result
        except (OSError, http.client.HTTPException, ValueError):
            raise MeasurementError("bounded API request failed; no retry") from None
        finally:
            connection.close()


def verify_head(head, public_key_hex, openssl):
    require(sha256(public_key_hex), "expected independently pinned raw Ed25519 key")
    raw = bytes.fromhex(public_key_hex)
    key_id = "ed25519:" + hashlib.sha256(raw).hexdigest()[:16]
    seq, value = head.get("seq"), head.get("head")
    require(type(seq) is int and seq >= 0 and sha256(value) and head.get("key_id") == key_id,
            "signed head identity differs from pinned key")
    message = f"qed-log-head/v1\n{seq}\n{value}".encode()
    require(head.get("signed_message") == message.decode(), "signed head message differs")
    try:
        signature = base64.b64decode(head["signature_base64"], validate=True)
    except (KeyError, ValueError, TypeError):
        raise MeasurementError("invalid signed head signature") from None
    require(len(signature) == 64, "invalid Ed25519 signature length")
    # RFC 8410 Ed25519 SubjectPublicKeyInfo, never fetch or trust a replacement key.
    der = bytes.fromhex("302a300506032b6570032100") + raw
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key, msg, sig = (root / f for f in ("public.der", "message", "signature"))
        key.write_bytes(der)
        msg.write_bytes(message)
        sig.write_bytes(signature)
        try:
            result = subprocess.run([str(openssl), "pkeyutl", "-verify", "-pubin", "-keyform", "DER",
                                     "-inkey", str(key), "-rawin", "-in", str(msg), "-sigfile", str(sig)],
                                    capture_output=True, timeout=10, check=False)
        except (OSError, subprocess.TimeoutExpired):
            raise MeasurementError("local Ed25519 verification failed") from None
        require(result.returncode == 0, "signed head failed independent Ed25519 verification")


def check_chain(before, head, entries, targets, checkpoints=None):
    seq, prev = before["seq"], before["head"]
    require(type(seq) is int and sha256(prev) and type(head["seq"]) is int
            and seq <= head["seq"] <= seq + MAX_SUFFIX and sha256(head["head"]),
            "invalid or overlarge signed log range")
    checkpoints = checkpoints or {}
    require(all(seq <= position <= head["seq"] and sha256(value)
                for position, value in checkpoints.items()),
            "checkpoint outside signed range")
    require(checkpoints.get(seq, prev) == prev, "signed starting checkpoint differs")
    matches = {}
    for entry in entries:
        seq += 1
        require(entry.get("seq") == seq and entry.get("prev") == prev
                and sha256(entry.get("attestation_sha256"))
                and digest({k: entry[k] for k in ("attestation_sha256", "prev", "seq")}) == entry.get("entry_sha256"),
                "signed log chain differs")
        prev = entry["entry_sha256"]
        require(checkpoints.get(seq, prev) == prev, "signed checkpoint differs from suffix")
        key = entry["attestation_sha256"]
        if key in targets:
            # The public log deliberately redacts private run identity and verdict.
            # Owner-scoped exact evidence already bound those before this check.
            require(key not in matches and "verification_id" in entry and entry["verification_id"] is None
                    and entry.get("result") == "private" and entry.get("fixture") is False,
                    "signed log target is missing its private redaction")
            matches[key] = entry
    require(seq == head["seq"] and prev == head["head"], "signed log suffix incomplete")
    return matches


def validate_status(status, group, previous=None):
    require(uuid(status.get("id")) and isinstance(status.get("items"), list), "invalid batch receipt")
    require(len(status["items"]) == len(group["cases"]), "batch item count differs")
    ids = set()
    for item, case in zip(status["items"], group["cases"]):
        require(item.get("key") == case["key"] and item.get("environment") == prepare.ENVIRONMENT
                and uuid(item.get("id")) and item["id"] not in ids, "batch identity differs")
        ids.add(item["id"])
        require(item.get("waiting_for_room_since") is None, "capacity refusal; stop measurement")
        require(item.get("state") in ("queued", "running", "finished") and type(item.get("attempts")) is int
                and 0 <= item["attempts"] <= 1, "unexpected work state or attempts")
        stamp(item.get("accepted_at"))
        if item["state"] == "finished":
            verdict = "fail" if case["expected_native"] == "reject" else "pass"
            require(item["verdict"] == verdict and uuid(item.get("verification_id"))
                    and item["attempts"] == 1, "unexpected terminal verdict or verification identity")
            require(stamp(item["accepted_at"]) <= stamp(item["started_at"]) <= stamp(item["finished_at"]),
                    "receipt timestamps differ")
            require(item["started_at"] == item["latest_started_at"], "unexpected later attempt")
    if previous:
        require(status["id"] == previous["id"] and ids == {i["id"] for i in previous["items"]}
                and [(i["key"], i["id"], i["accepted_at"]) for i in status["items"]]
                    == [(i["key"], i["id"], i["accepted_at"]) for i in previous["items"]],
                "idempotency or poll changed accepted batch identity")
        transitions = {"queued": ("queued", "running", "finished"), "running": ("running", "finished"),
                       "finished": ("finished",)}
        for old, new in zip(previous["items"], status["items"]):
            require(new["state"] in transitions[old["state"]] and new["attempts"] >= old["attempts"],
                    "work state regressed")
            if old["state"] == "finished":
                require(new == old, "terminal item changed")



def validate_attestation(evidence, status, item, pins):
    rev = item["input"]["revision"]
    att = evidence["attestation"]
    actual = evidence["attestation_sha256"]
    require(evidence["verification_id"] == status["verification_id"]
            and sha256(actual) and actual == att.get("attestation_sha256")
            and actual == digest({k: v for k, v in att.items() if k != "attestation_sha256"}),
            "attestation seal or verification identity differs")
    src, env, claim, run = (att[k] for k in ("subject", "environment", "claim", "run"))
    raw = rev["source"]["lean"].encode("utf-8")
    require(att.get("schema") == "qed.attestation/v3" and "research_dependency" not in att
            and src.get("kind") == "source" and src.get("revision_sha256") == rev["revision"]
            and src.get("toolchain") == prepare.TOOLCHAIN
            and src.get("lakefile_sha256") == SOURCE_LAKEFILE_SHA256
            and src.get("manifest_sha256") == SOURCE_MANIFEST_SHA256
            and src["input"] == {"role": "source", "module": "Proof", "path": "Proof.lean",
                                 "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}
            and env.get("id") == prepare.ENVIRONMENT and env.get("toolchain") == prepare.TOOLCHAIN
            and (env.get("lean_githash") == prepare.LEAN_COMMIT or
                 (status["verdict"] == "fail" and env.get("lean_githash") == ""))
            and env.get("packages") == {}
            and env.get("images", {}).get("verify") == pins["verify"]
            and env.get("kernel_profile") == "v4.36-six"
            and run.get("runner") == run.get("operated_by") == "qed"
            and uuid(run.get("run_id")) and run["run_id"] != evidence["verification_id"]
            and claim.get("conditional") is False and claim.get("result") == status["verdict"],
            "attestation source, verifier or policy differs")
    require(stamp(run["started_at"]) <= stamp(run["finished_at"]), "invalid attested run interval")
    steps = att["steps"]
    by_name = {s["name"]: s for s in steps}
    require(len(by_name) == len(steps), "ambiguous attested steps")
    def step(name, kind, verdict, sandbox):
        s = by_name.get(name, {})
        require(s.get("kind") == kind and s.get("counts") is True and s.get("verdict") == verdict
                and s.get("sandbox") == sandbox and s.get("image") == pins["verify"]
                and s.get("signal") is None,
                "required attested step differs")
        code = s.get("exit_code")
        require((verdict == "ok" and type(code) is int and code == 0)
                or (verdict == "rejected" and type(code) is int and code > 0)
                or (verdict == "skipped" and code is None), "required step exit differs")
    step("prepare:source", "fetch", "ok", "trusted")
    step("seal", "seal", "ok", "trusted")
    verdict = status["verdict"]
    step("build:project", "build", "ok" if verdict == "pass" else "rejected", "job:gvisor-qed")
    exports = att["evidence"]["exports"]
    declarations = att["evidence"]["declarations"]
    require(sha256(declarations.get("sha256")) and type(declarations.get("count")) is int,
            "invalid declaration inventory identity")
    if verdict == "pass":
        require(isinstance(exports, list) and len(exports) == 1 and exports[0]["role"] == "project"
                and sha256(exports[0].get("sha256")) and type(exports[0].get("bytes")) is int
                and exports[0]["bytes"] > 0 and declarations["count"] > 0,
                "accepted proof has no exact export/declarations")
        step("export:project", "export", "ok", "job:gvisor-qed")
        step("analyze", "analyze", "ok", "trusted")
        for name in KERNELS:
            step(f"kernel:{name}", "kernel", "ok", "job:gvisor-qed")
        require(claim.get("kernels") == {f"kernel:{name}": "ok" for name in KERNELS},
                "attested kernel summary differs")
        require(all(s["verdict"] == "ok" for s in steps if s["counts"]),
                "counted step not accepted")
    else:
        require(exports == [] and declarations["count"] == 0,
                "ordinary type error unexpectedly has exported declarations")
        step("export:project", "export", "skipped", "job:gvisor-qed")
        step("analyze", "analyze", "skipped", "job:gvisor-qed")
        for name in KERNELS:
            step(f"kernel:{name}", "kernel", "skipped", "job:gvisor-qed")
        require(claim.get("kernels") == {f"kernel:{name}": "skipped" for name in KERNELS},
                "ordinary type error kernel summary differs")
        # The fixed source is independently preflighted as a type error. QED's
        # trusted summary may be only Lake's final "error: build failed" line.
        # Require the exact ordinary build rejection, not a diagnostic substring.
        reason = by_name["build:project"].get("reason", "")
        require(isinstance(reason, str) and reason.startswith("the project does not build:")
                and claim.get("reason") == f"build:project: {reason}",
                "expected ordinary source build rejection")
        require(all(s["verdict"] in ("ok", "skipped", "not_applicable")
                    for s in steps if s["name"] != "build:project"),
                "ordinary type error has another unexpected result")
    return actual


def wave_metrics(records):
    # Server timestamps describe jobs, not simultaneous kernel pods. The small
    # cohort yields descriptive quantiles only. Exact duplicates and rejection
    # controls do not enter the fresh-proof rate or duration distribution.
    fresh = [r for r in records if r["case"]["treatment"] == "fresh"
             and r["item"]["verdict"] == "pass"]
    def intervals(rows, start, end):
        return sorted(stamp(r["item"][end]) - stamp(r["item"][start]) for r in rows)
    def distribution(values):
        return {"sample_size": len(values), "p50": statistics.median(values),
                "p95_descriptive": values[math.ceil(len(values) * 0.95) - 1]}
    require(len(fresh) == 6 and len(records) == 8, "unexpected fresh proof cohort")
    total = max(stamp(r["item"]["finished_at"]) for r in fresh) - min(
        stamp(r["item"]["accepted_at"]) for r in fresh)
    events = []
    for row in records:
        a, b = stamp(row["item"]["started_at"]), stamp(row["item"]["finished_at"])
        if a < b:
            events += [(a, 1), (b, -1)]
    active = peak = 0
    for _, delta in sorted(events):
        active += delta
        peak = max(peak, active)
    return {"fresh_passes": len(fresh), "duplicate_controls": 1, "ordinary_rejections": 1,
            "fresh_accepted_to_last_finished_seconds": total,
            "fresh_proofs_per_second": len(fresh) / total if total > 0 else None,
            "fresh_accepted_to_finished_seconds": distribution(intervals(fresh, "accepted_at", "finished_at")),
            "fresh_queue_seconds": distribution(intervals(fresh, "accepted_at", "started_at")),
            "fresh_job_seconds": distribution(intervals(fresh, "started_at", "finished_at")),
            "maximum_observed_job_overlap": peak}


def resume_wave_one(prior, plan, requests, bodies, pins, public_key_hex, head_check):
    """Read the one supported interrupted-prefix shape; never issue a request here."""
    require(prior.is_dir() and not prior.is_symlink()
            and {p.name for p in prior.glob("wave-*")} == {"wave-1"}
            and not (prior / "complete.json").exists(),
            "resume requires only the interrupted first wave")
    hashes = {}
    def read(relative, cap=MAX_STATUS_RESPONSE):
        raw = raw_file(prior / relative, cap)
        hashes[relative] = hashlib.sha256(raw).hexdigest()
        return json.loads(raw)
    require(read("plan.json", 1 << 20) == plan and read("pins.json") == pins
            and public_key_hex is not None
            and read("log-key.json") == {"raw_ed25519_hex": public_key_hex},
            "resume plan, image or pinned key differs")
    prefix = "wave-1/"
    wave = prior / "wave-1"
    require(wave.is_dir() and not wave.is_symlink() and not (wave / "sealed-summary.json").exists(),
            "resume is only for the interrupted first-wave evidence collection")
    group = plan["waves"][0]["batches"][0]
    name = group["client"]
    require(read(prefix + "version.json").get("images") == pins,
            "original wave image pins differ")
    anchor_record = read(prefix + "head-before.json")
    anchor = anchor_record["head"]
    head_check(anchor)
    stamp(anchor_record["observed_at"])
    checkpoint = read(prefix + "signed-checkpoint.json", MAX_LOG_PAGE_RESPONSE)
    require(checkpoint == {"head": anchor, "entries": []},
            "original initial checkpoint differs")
    receipt = read(prefix + f"{name}-receipt.json")
    idem = read(prefix + f"{name}-idempotency.json")
    require(receipt["http_status"] == 202 and idem["http_status"] == 200
            and receipt["request_id"] == group["request_id"]
            and receipt["request_sha256"] == hashlib.sha256(bodies[group["file"]]).hexdigest(),
            "original fresh or idempotent receipt differs")
    require(stamp(receipt["sent_at"]) <= stamp(receipt["received_at"]) <= stamp(idem["received_at"]),
            "original receipt chronology differs")
    validate_status(receipt["status"], group)
    validate_status(idem["status"], group, receipt["status"])
    latest = idem["status"]
    observed_at = idem["received_at"]
    polls = sorted(wave.glob(f"{name}-poll-*.json"))
    require(len(polls) <= WAVE_SECONDS // POLL_SECONDS, "original poll count exceeds bound")
    for index, path in enumerate(polls, 1):
        require(path.name == f"{name}-poll-{index:04d}.json", "original poll sequence is incomplete")
        row = read(prefix + path.name)
        require(stamp(row["observed_at"]) >= stamp(observed_at), "original poll chronology differs")
        validate_status(row["status"], group, latest)
        latest = row["status"]
        observed_at = row["observed_at"]
    require(all(row["state"] == "finished" for row in latest["items"]),
            "original first wave must be entirely terminal")
    saved = {}
    expected_names = {f"{name}-{case['key']}-attestation.json" for case in group["cases"] if case["key"] != "duplicate"}
    require({p.name for p in wave.glob("*-attestation.json")} == expected_names,
            "resume requires exactly the seven original captured attestations")
    for status, item in zip(latest["items"], requests[group["file"]]["items"]):
        if item["key"] == "duplicate":
            continue
        evidence = read(prefix + f"{name}-{item['key']}-attestation.json", MAX_ATTESTATION_RESPONSE)
        validate_attestation(evidence, status, item, pins)
        saved[item["key"]] = evidence
    return {"receipt": receipt, "idempotency": idem, "status": latest,
            "terminal_observed_at": observed_at, "head_before": anchor_record,
            "attestations": saved, "file_sha256": hashes}


def run(root, out, tokens, pins, transport, head_check, public_key_hex=None, resume_from=None):
    plan = exact_plan(root)
    validate_pins(pins)
    require(set(tokens) == set(CLIENTS) and len(set(tokens.values())) == 4,
            "distinct client credentials required")
    # Regenerate and retain exact bytes before first request. Never reread mutable request files.
    _, requests = prepare.build_plan(UUID(plan["plan_id"]))
    bodies = {name: expected_bytes(batch) for name, batch in requests.items()}
    resumed = resume_wave_one(resume_from, plan, requests, bodies, pins, public_key_hex, head_check) if resume_from is not None else None
    out.mkdir(mode=0o700)
    save(out / "plan.json", plan)
    save(out / "pins.json", pins)
    if public_key_hex is not None:
        require(sha256(public_key_hex), "independently pinned raw Ed25519 key required")
        save(out / "log-key.json", {"raw_ed25519_hex": public_key_hex})
    report = {"schema": "qed.registry-load-measurement/v1", "plan_id": plan["plan_id"],
              "total_items": 24, "resumed_terminal_items": 8 if resumed else 0,
              "newly_requested_items": 16 if resumed else 24, "waves": []}
    if resumed:
        save(out / "resume.json", {"previous_measurement": str(resume_from),
             "original_file_sha256": resumed["file_sha256"], "original_terminal_items": 8,
             "new_request_items": 16, "original_request_id": resumed["receipt"]["request_id"]})
    def call(method, path, expected, token=None, body=None):
        result = transport.call(method, path, expected, token, body)
        encoded = json.dumps(result, ensure_ascii=False)
        require(not any(value in encoded for value in tokens.values()),
                "refuse any response containing a supplied credential")
        return result
    def public(path):
        return call("GET", path, 200)
    def suffix(before, head, deadline):
        require(before["seq"] <= head["seq"] <= before["seq"] + MAX_SUFFIX,
                "signed suffix exceeded bound")
        entries, position = [], before["seq"]
        while position < head["seq"]:
            require(time.monotonic() < deadline, "signed suffix collection deadline expired")
            page = public(f"log/entries?after={position}&limit=256")
            require(isinstance(page.get("entries"), list) and len(page["entries"]) <= 256,
                    "invalid bounded log page")
            new = [e for e in page["entries"] if e["seq"] <= head["seq"]]
            require(new and new[-1]["seq"] > position, "signed log page failed to advance")
            entries.extend(new)
            require(len(entries) <= MAX_SUFFIX, "signed suffix exceeded bound")
            position = new[-1]["seq"]
        return entries
    def healthy(directory):
        version = public("version")
        save(directory / "version.json", version)
        require(version.get("images") == pins, "live image pins differ; stop measurement")
        status = public("status")
        save(directory / "before-status.json", status)
        require(status["database"] == "ok" and status["queue"]["oldest_queued"] is None
                and not any(j["state"] in ("queued", "running") and j["count"] > 0
                            for j in status["queue"]["jobs"]), "ordinary capacity is not idle")
    initial_head = resumed["head_before"]["head"] if resumed else None
    checkpoints = {initial_head["seq"]: initial_head["head"]} if initial_head is not None else {}
    if resumed:
        save(out / "resume-anchor.json", resumed["head_before"])
    first_inclusion = {}
    targets = {}
    all_run_ids, all_item_ids, all_batch_ids, all_verification_ids = set(), set(), set(), set()
    checked_head = None
    checked_entries = []

    def observe_head(directory, deadline):
        nonlocal initial_head, checked_head, checked_entries
        head = public("log/head")
        head_check(head)
        if initial_head is None:
            initial_head = head
        require(head["seq"] >= initial_head["seq"] and head["seq"] <= initial_head["seq"] + MAX_SUFFIX,
                "signed head outside the measurement range")
        require(not checkpoints or head["seq"] >= max(checkpoints), "signed head regressed")
        require(checkpoints.get(head["seq"], head["head"]) == head["head"],
                "same signed position names another digest")
        if head["seq"] not in checkpoints:
            checkpoints[head["seq"]] = head["head"]
            save(directory / f"head-{head['seq']}.json", head)
        if checked_head is None or head["seq"] != checked_head["seq"]:
            checked_entries = suffix(initial_head, head, deadline)
            checked_head = head
        matches = check_chain(initial_head, head, checked_entries, targets, checkpoints)
        observed_at = now()
        for sha, entry in matches.items():
            first_inclusion.setdefault(sha, {"entry": entry, "observed_at": observed_at, "head_seq": head["seq"]})
        return head, matches, observed_at

    for wave in plan["waves"]:
        directory = out / f"wave-{wave['clients']}"
        directory.mkdir()
        healthy(directory)
        before, _, observed_at = observe_head(directory, time.monotonic() + 60)
        resume_this_wave = resumed is not None and wave["clients"] == 1
        if resume_this_wave:
            save(directory / "head-before.json", resumed["head_before"])
            save(directory / "resume-head-readback.json", {"observed_at": observed_at, "head": before})
        else:
            save(directory / "head-before.json", {"observed_at": observed_at, "head": before})
        save(directory / "signed-checkpoint.json", {"head": before, "entries": checked_entries})
        deadline = time.monotonic() + WAVE_SECONDS
        known = {}
        first_at = now()
        if resume_this_wave:
            # Read the exact accepted batch with the replacement owner
            # credential. No POST (fresh or idempotent) for this wave.
            group = wave["batches"][0]
            name = group["client"]
            old = resumed["status"]
            status = call("GET", f"verification-batches/{old['id']}", 200, tokens[name])
            validate_status(status, group, old)
            require(status == old, "resumed terminal batch differs from original evidence")
            known[name] = status
            all_batch_ids.add(status["id"])
            save(directory / f"{name}-receipt.json", resumed["receipt"])
            save(directory / f"{name}-idempotency.json", resumed["idempotency"])
            save(directory / f"{name}-terminal-readback.json", {"observed_at": now(), "status": status})
            first_at = resumed["receipt"]["sent_at"]
            finished_at = resumed["terminal_observed_at"]
        else:
            # Only the fixed wave is issued concurrently. On any failure, join these
            # already dispatched calls and never start another wave or new request ID.
            def submit(group):
                name = group["client"]
                body = bodies[group["file"]]
                sent_at = now()
                start = time.monotonic()
                result = call("POST", "verification-batches", 202, tokens[name], body)
                receipt = {"sent_at": sent_at, "received_at": now(), "elapsed_ms": round((time.monotonic() - start) * 1000),
                           "http_status": 202, "request_id": group["request_id"],
                           "request_sha256": hashlib.sha256(body).hexdigest(), "status": result}
                save(directory / f"{name}-receipt.json", receipt)
                validate_status(result, group)
                return name, result
            with ThreadPoolExecutor(max_workers=wave["clients"]) as pool:
                for name, result in pool.map(submit, wave["batches"]):
                    known[name] = result
            for status in known.values():
                require(status["id"] not in all_batch_ids, "unexpected shared batch identity")
                all_batch_ids.add(status["id"])
            for group in wave["batches"]:
                require(time.monotonic() < deadline, "wave deadline expired before idempotency control")
                name = group["client"]
                original = known[name]
                identical = call("POST", "verification-batches", 200, tokens[name], bodies[group["file"]])
                save(directory / f"{name}-idempotency.json", {"http_status": 200, "received_at": now(), "status": identical})
                validate_status(identical, group, original)
                known[name] = identical
            observations = 0
            while not all(i["state"] == "finished" for s in known.values() for i in s["items"]):
                require(time.monotonic() < deadline and observations < WAVE_SECONDS // POLL_SECONDS,
                        "wave polling bound expired; no new requests")
                time.sleep(POLL_SECONDS)
                observations += 1
                for group in wave["batches"]:
                    require(time.monotonic() < deadline, "wave deadline expired during poll")
                    name = group["client"]
                    prior = known[name]
                    status = call("GET", f"verification-batches/{prior['id']}", 200, tokens[name])
                    save(directory / f"{name}-poll-{observations:04d}.json", {"observed_at": now(), "status": status})
                    validate_status(status, group, prior)
                    known[name] = status
            require(time.monotonic() < deadline, "wave deadline expired")
            finished_at = now()
        evidence_deadline = time.monotonic() + 8 * 30
        records = []
        for group in wave["batches"]:
            name = group["client"]
            status = known[name]
            for row, item, case in zip(status["items"], requests[group["file"]]["items"], group["cases"]):
                require(row["id"] not in all_item_ids, "unexpected shared candidate identity")
                all_item_ids.add(row["id"])
                vid = row["verification_id"]
                require(vid not in all_verification_ids, "unexpected shared verification identity")
                all_verification_ids.add(vid)
                path = f"verification-batches/{status['id']}/items/{row['id']}/verification?verification_id={vid}"
                require(time.monotonic() < evidence_deadline, "evidence collection deadline expired")
                evidence = call("GET", path, 200, tokens[name])
                observed_at = now()
                if resume_this_wave and row["key"] in resumed["attestations"]:
                    require(evidence == resumed["attestations"][row["key"]],
                            "resumed attestation differs from original exact evidence")
                save(directory / f"{name}-{row['key']}-attestation.json", evidence)
                sha = validate_attestation(evidence, row, item, pins)
                run_id = evidence["attestation"]["run"]["run_id"]
                require(run_id not in all_run_ids, "unexpected duplicate run identity")
                all_run_ids.add(run_id)
                require(sha not in targets, "unexpected duplicate attestation identity")
                targets[sha] = {"verification_id": vid, "result": row["verdict"]}
                records.append({"client": name, "case": case, "item": row, "attestation_sha256": sha,
                                "attestation_observed_at": observed_at,
                                "original_capture_previously_saved": bool(resume_this_wave and row["key"] in resumed["attestations"]),
                                "attested_run": evidence["attestation"]["run"]})
        final_version = public("version")
        save(directory / "version-after.json", final_version)
        require(final_version.get("images") == pins, "live image pins changed during measurement")
        summary = {"clients": wave["clients"], "first_request_at": first_at,
                   "all_terminal_observed_at": finished_at, "all_seals_validated_at": now(),
                   "resumed_existing_wave": resume_this_wave,
                   "items": records, "metrics": wave_metrics(records)}
        # Do not wait for the hourly signer before the next wave. Its health,
        # starting signed checkpoint and all previous seals are still checked.
        save(directory / "sealed-summary.json", summary)
        report["waves"].append(summary)

    require(len(targets) == 24, "measurement did not collect all 24 seals")
    after = time.monotonic() + HEAD_SECONDS
    matches = {}
    head_polls = 0
    while time.monotonic() < after and head_polls < HEAD_SECONDS // HEAD_POLL_SECONDS + 1:
        head_polls += 1
        head, matches, observed_at = observe_head(out, after)
        if len(matches) == len(targets):
            inclusion_at = observed_at
            save(out / "signed-inclusion.json", {"observed_at": inclusion_at, "initial_head": initial_head,
                 "head": head, "entries": checked_entries, "first_inclusion": first_inclusion})
            break
        time.sleep(HEAD_POLL_SECONDS)
    require(len(matches) == len(targets), "signed inclusion deadline expired")
    require(public("version").get("images") == pins, "live image pins changed during measurement")
    report["signed_inclusion_observed_at"] = inclusion_at
    for summary in report["waves"]:
        for row in summary["items"]:
            matched = first_inclusion[row["attestation_sha256"]]
            row["log_entry"] = matched["entry"]
            row["signed_inclusion_observed_at"] = matched["observed_at"]
            row["signed_inclusion_head_seq"] = matched["head_seq"]
        summary["signed_inclusion_observed_at"] = max(
            (row["signed_inclusion_observed_at"] for row in summary["items"]), key=stamp)
        save(out / f"wave-{summary['clients']}" / "summary.json", summary)
    save(out / "complete.json", report)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--token-file", type=Path, action="append", required=True,
                        help="Four existing distinct owner credentials, in client-01..04 order")
    parser.add_argument("--pins", type=Path, required=True, help="Exact approved web/worker/verify image map")
    parser.add_argument("--log-key-hex", required=True, help="Independently pinned raw Ed25519 public key")
    parser.add_argument("--openssl", type=Path, required=True, help="Absolute trusted local OpenSSL binary")
    parser.add_argument("--confirm-reviewed-24-private-jobs", action="store_true",
                        help="Confirm reviewed execution, distinct authorized owners and sufficient existing grants")
    parser.add_argument("--resume-from", type=Path, help="Read-only exact interrupted first-wave measurement")
    parser.add_argument("--confirm-reviewed-resume-remaining-16", action="store_true",
                        help="Confirm exact original owner readback and only the remaining 16 planned items")
    args = parser.parse_args()
    if args.resume_from is None:
        if not args.confirm_reviewed_24_private_jobs or args.confirm_reviewed_resume_remaining_16:
            parser.error("explicit reviewed execution confirmation required")
    elif args.confirm_reviewed_24_private_jobs or not args.confirm_reviewed_resume_remaining_16:
        parser.error("explicit reviewed resume confirmation required, not a new 24-item execution")
    os.umask(0o077)
    try:
        require(args.openssl.is_absolute() and args.openssl.is_file() and sha256(args.log_key_hex),
                "trusted OpenSSL and exact pinned public key required")
        pins = json.loads(raw_file(args.pins, 4096))
        tokens = read_tokens(args.token_file)
        run(args.plan, args.out, tokens, pins, Transport(),
            lambda head: verify_head(head, args.log_key_hex, args.openssl), args.log_key_hex, args.resume_from)
    except Exception as error:
        # Never reflect server bodies, malformed local input, credentials or filesystem names.
        reason = str(error) if isinstance(error, MeasurementError) else "measurement input or response failed"
        next_steps = ("; stopped. Preserve original and new results; reconcile the exact submitted IDs with "
                      "the operator. Do not restart the earlier wave or make a new plan. Revoke the temporary "
                      "credentials after stopping the runner.\n"
                      if args.resume_from is not None else
                      "; stopped, retain any partial receipts; do not rerun a new ID for a failure\n")
        parser.exit(1, reason + next_steps)
    print("Completed 24 planned private items with signed inclusion")


if __name__ == "__main__":
    main()
