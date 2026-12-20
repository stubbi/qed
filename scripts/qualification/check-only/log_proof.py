"""Fetch one bounded public suffix for the gate and verify it offline with qed-core."""

import json
import os
import re
import subprocess
import urllib.request
from pathlib import Path

# qed_core::log::MAX_INCLUSION_SUFFIX. One public suffix covers every recorded check.
MAX_ENTRIES = 4096
ROOT = Path(__file__).resolve().parents[3]
VERIFIER = ROOT / "target/debug/examples/check_log_inclusion"


def bounded_json(stream, limit):
    data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError("the log response exceeds its size bound")
    return json.loads(data)


def public_get(opener, base, path):
    # No account token, server-supplied link or key URL is used here.
    request = urllib.request.Request(base + path, headers={"Accept": "application/json"})
    with opener.open(request, timeout=15) as response:
        if response.status != 200:
            raise ValueError(f"public log returned HTTP {response.status}")
        return bounded_json(response, 1 << 20)


def fetch(opener, base, first, last):
    head = public_get(opener, base, "/api/v1/log/head")
    head = {k: head[k] for k in ("seq", "head", "key_id", "signature")}
    if type(head["seq"]) is not int or head["seq"] < last:
        raise ValueError("a signed head does not yet cover the last check, retry the report later")
    if head["seq"] - first + 1 > MAX_ENTRIES:
        raise ValueError(f"the required log suffix exceeds {MAX_ENTRIES} entries")
    entries = []
    after = first - 1
    while after < head["seq"]:
        count = min(1000, head["seq"] - after)
        page = public_get(opener, base, f"/api/v1/log/entries?after={after}&limit={count}")
        rows = page["entries"]
        if not isinstance(rows, list) or len(rows) != count:
            raise ValueError("missing public log entries")
        for row in rows:
            after += 1
            if type(row["seq"]) is not int or row["seq"] != after:
                raise ValueError(f"public log gap at entry {after}")
            entries.append({k: row[k] for k in ("seq", "prev", "entry_sha256", "attestation_sha256")})
    return {"head": head, "entries": entries}


def verify(proof, targets, key_file, *, timeout=30):
    # Rebuild targets from the run, including on an offline replay. Never read a verifier
    # path, trust root or set of expected digests from the proof.
    if set(proof) != {"head", "entries"}:
        raise ValueError("the proof must contain only the signed head and log entries")
    data = json.dumps({**proof, "targets": targets}, separators=(",", ":")).encode()
    if len(data) > 3 << 20:
        raise ValueError("the log proof exceeds its size bound")
    proc = subprocess.run([str(VERIFIER), str(key_file)], input=data, capture_output=True,
                          timeout=timeout, check=False, env={})
    key_sha = proc.stdout.decode().strip()
    if proc.returncode or not re.fullmatch("[0-9a-f]{64}", key_sha):
        raise ValueError("qed-core rejected the log proof against the pinned key")
    return key_sha


def check(targets, opener, base, archived, out):
    key_file = os.environ.get("QED_GATE_LOG_PUBLIC_KEY_FILE")
    if not key_file or not Path(key_file).is_file():
        raise ValueError("set QED_GATE_LOG_PUBLIC_KEY_FILE to the independently pinned public key")
    if not VERIFIER.is_file():
        raise ValueError("build the check_log_inclusion example from qed-core")
    if archived:
        with Path(archived).open("rb") as f:
            proof = bounded_json(f, 2 << 20)
    else:
        proof = fetch(opener, base, targets[0]["seq"], targets[-1]["seq"])
    key_sha = verify(proof, targets, key_file)
    if not archived:
        out.mkdir(mode=0o700, parents=True, exist_ok=True)
        (out / "log-proof.json").write_text(json.dumps(proof, separators=(",", ":")) + "\n")
    head = proof["head"]
    return {"verified": True, "checks": len(targets), "entries": len(proof["entries"]),
            "head": head["head"], "seq": head["seq"], "key_id": head["key_id"],
            "trusted_key_sha256": key_sha}
