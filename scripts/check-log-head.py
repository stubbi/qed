"""Verify the public status checkpoint and its final entry, using the key in this checkout."""

import base64
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def verify(site, head):
    seq, digest = head["seq"], head["head"]
    # The running service had already signed 4420 when this check was introduced.
    if type(seq) is not int or not 4420 <= seq < 2**63 or not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("invalid or obsolete checkpoint")
    key = base64.b64decode(Path(__file__).with_name("production-log-key.pub").read_bytes().strip(), validate=True)
    if len(key) != 32 or head["key_id"] != "ed25519:" + hashlib.sha256(key).hexdigest()[:16]:
        raise ValueError("unknown signing key")
    signature = base64.b64decode(head["signature"], validate=True)
    if len(signature) != 64 or base64.b64encode(signature).decode("ascii") != head["signature"]:
        raise ValueError("invalid signature encoding")
    # Ed25519 SubjectPublicKeyInfo (RFC 8410). The API's key URL and validity flag are untrusted.
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        (root / "key").write_bytes(bytes.fromhex("302a300506032b6570032100") + key)
        (root / "signature").write_bytes(signature)
        (root / "message").write_bytes(f"qed-log-head/v1\n{seq}\n{digest}".encode())
        subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-rawin", "-keyform", "DER",
                        "-inkey", "key", "-sigfile", "signature", "-in", "message"],
                       cwd=work, timeout=10, capture_output=True, check=True)
    # No redirects or credentials. Read the exact entry even when a newer head is already signed.
    reply = subprocess.run(["curl", "-qfsS", "--max-time", "10", "--retry", "1",
                            "--max-filesize", "65536", f"{site}/api/v1/log/entries/{seq}"],
                           timeout=25, capture_output=True, check=True)
    entry = json.loads(reply.stdout)
    if type(entry["seq"]) is not int or entry["seq"] != seq or entry["entry_sha256"] != digest:
        raise ValueError("entry does not match the signed checkpoint")
    fields = {k: entry[k] for k in ("attestation_sha256", "prev", "seq")}
    if any(not re.fullmatch("[0-9a-f]{64}", fields[k]) for k in ("attestation_sha256", "prev")):
        raise ValueError("invalid digest")
    encoded = json.dumps(fields, sort_keys=True, separators=(",", ":")).encode()
    if hashlib.sha256(encoded).hexdigest() != digest:
        raise ValueError("entry does not hash to its signed digest")
    return seq


if __name__ == "__main__":
    try:
        print(verify(sys.argv[1], json.load(sys.stdin)["log_head"]))
    except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
        sys.exit(1)
